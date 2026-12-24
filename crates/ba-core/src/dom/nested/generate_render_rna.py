"""Stock declaration helpers with a caller-supplied StructRNA handle."""
import re
import json
from pathlib import Path


HELPERS = {
    'rna_def_light_shadow': ('srna', 'sun'),
    'rna_def_material_display': ('srna',),
    'rna_def_texpaint_slots': ('brna', 'srna'),
    'rna_def_filter_common': ('srna',),
    'rna_def_view_layer_common': ('brna', 'srna', 'scene'),
    'rna_def_property_subdivision_common': ('srna',),
    'rna_def_modifier_generic_map_info': ('srna',),
    'rna_def_modifier_weightvg_mask': (
        'brna', 'srna', 'mask_flags', 'invert_vgroup_mask_flag', 'mask_vgroup_setter', 'mask_uvlayer_setter',
    ),
    'rna_def_modifier_grease_pencil_layer_filter': ('srna',),
    'rna_def_modifier_grease_pencil_material_filter': ('srna', 'material_set_fn'),
    'rna_def_modifier_grease_pencil_vertex_group': ('srna', 'vertex_group_name_set_fn'),
    'rna_def_modifier_grease_pencil_custom_curve': ('srna',),
}


def expand_helpers(sources, split_call):
    bodies = {}
    for source in sources.values():
        for name in HELPERS:
            match = re.search(rf'^\w[^\n]*\b{name}\([^{{;]+\)\s*\{{(.*?)^}}', source, re.M | re.S)
            if match:
                bodies[name] = match[1]
    result = {}
    for path, source in sources.items():
        # Only inline call statements. The original helper definitions are not
        # part of the declaration stream (they have no local StructRNA handle).
        for name, body in bodies.items():
            source = re.sub(rf'^\w[^\n]*\b{name}\([^{{;]+\)\s*\{{.*?^}}', '', source, flags=re.M | re.S)
            def replace(match):
                args = split_call(source, match.start(1) - 1)
                if len(args) != len(HELPERS[name]):
                    return match[0]
                values = dict(zip(HELPERS[name], args))
                if values.get('scene') == 'false':
                    return match[0]
                expanded = body
                if values.get('sun') in {'true', 'false'}:
                    pattern = r'if \(sun\) \{(.*?)\n  }\n  else \{(.*?)\n  }'
                    expanded = re.sub(pattern, lambda m: m[1 if values['sun'] == 'true' else 2], expanded, flags=re.S)
                return re.sub(r'\b\w+\b', lambda m: values.get(m[0], m[0]), expanded)
            source = re.sub(rf'^[ \t]*{name}\(([^;]*?)\);', replace, source, flags=re.M)
        result[path] = source
    return result


def write_node_metadata(bpy, output):
    stock = json.loads(Path(__file__).with_name('node_rna53.json').read_text())
    nodes, trees, sockets = {}, {}, {}
    for kind, definitions in stock.items():
        tree = bpy.data.node_groups.new('RNA metadata', kind)
        trees[kind] = [tree.bl_label, tree.bl_description, tree.bl_icon, tree.bl_use_group_interface]
        for idname in definitions:
            node = tree.nodes.new(idname)
            node.height = -3.4028234663852886e38
            low = node.height
            node.height = 3.4028234663852886e38
            nodes[idname] = [node.color_tag, low, node.height]
            for socket in (*node.inputs, *node.outputs):
                sockets[socket.bl_idname] = socket.bl_subtype_label
            tree.nodes.remove(node)
        bpy.data.node_groups.remove(tree)
    output.write_text(json.dumps([trees, nodes, sockets], separators=(',', ':'), ensure_ascii=False) + '\n')


def write_grease_modifier_defaults(bpy, work, output):
    from generate_node_rna import storage_fields
    from generate_geometry import Blend

    drawing = bpy.data.grease_pencils.new('Modifier defaults')
    obj = bpy.data.objects.new('Modifier defaults', drawing)
    bpy.context.scene.collection.objects.link(obj)
    token_by_id = {}
    for token in bpy.types.Modifier.bl_rna.properties['type'].enum_items:
        if token.identifier.startswith('GREASE_PENCIL_'):
            obj.modifiers.new(token.identifier, type=token.identifier)
            token_by_id[token.value] = token.identifier
    fixture = work / 'rna-grease-modifiers.blend'
    bpy.ops.wm.save_as_mainfile(filepath=str(fixture), copy=True, compress=False)
    blend = Blend(fixture)
    rows = {}
    for local in blend.owners:
        blend.local = local
        for addr in local:
            ty, count, record = blend.block(addr)
            if count != 1 or not ty.startswith('GreasePencil') or not ty.endswith('ModifierData'):
                continue
            kind = blend.integer('ModifierData', blend.field(ty, record, 'modifier'), 'type')
            if kind not in token_by_id:
                continue
            fields = storage_fields(blend, ty, record)
            keep_base = {'modifier.mode', 'modifier.ui_expand_flag', 'modifier.layout_panel_open_flag'}
            fields = {key: value for key, value in fields.items() if not key.startswith('modifier.') or key in keep_base}
            rows[token_by_id[kind]] = [kind, ty, fields]
    if set(rows) != set(token_by_id.values()):
        raise ValueError('missing grease pencil modifier templates: ' + str(sorted(set(token_by_id.values()) - rows.keys())))
    output.write_text(json.dumps(rows, separators=(',', ':'), sort_keys=True) + '\n')
