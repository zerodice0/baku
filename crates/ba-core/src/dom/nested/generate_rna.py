"""With Blender 5.3: blender -b --factory-startup -P generate_rna.py -- SOURCE WORKDIR.

Emit rna53.json next to this script. Keep an exclusion inventory in WORKDIR.
MakesRNA declarations select storage; stock RNA provides resolved enum values,
arrays, access, ranges, and defaults; a saved file verifies the actual SDNA.
"""

import ast
import collections
import json
import math
import pathlib
import re
import sys

import bpy

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from generate_geometry import Blend
from generate_render_rna import expand_helpers, write_grease_modifier_defaults, write_node_metadata


COMMENT = re.compile(r'"(?:\\.|[^"\\])*"|/\*.*?\*/|//[^\n]*', re.S)
CALL = re.compile(r'\b(?:(\w+)\s*=\s*)?(RNA_def_\w+|rna_def_modifier_panel_open_prop)\s*(?=\()', re.M)
TOKEN = re.compile(r'"(?:\\.|[^"\\])*"|[(),{}\[\]]')
MASK_DECL = re.compile(r'\b([A-Za-z_]\w*)\s*=\s*([^,;\n{}]+)')
ENUM = re.compile(r'\benum(?:\s+class)?(?:\s+(\w+))?\s*(?::\s*[^{}]+)?\s*\{([^}]+)\}')
INTEGER = re.compile(r'(?:u?int(?:8|16|32|64)_t|u?char|u?short|u?int|u?long|bool|int64|uint64)$')
SDNA = {
    'boolean_sdna': 'b', 'boolean_negative_sdna': 'b', 'boolean_bitset_array_sdna': 'b',
    'int_sdna': 'i', 'float_sdna': 'f', 'string_sdna': 's', 'enum_sdna': 'e',
    'enum_bitflag_sdna': 'e', 'pointer_sdna': 'p',
}
TYPE_OP = {'BOOLEAN': 'b', 'INT': 'i', 'FLOAT': 'f', 'STRING': 's', 'ENUM': 'e', 'POINTER': 'p'}
UPDATE_MARKERS = ('render', 'depsgraph', 'physics', 'geometry', 'object', 'mesh', 'curve',
                  'shading', 'curve', 'modifier', 'pose', 'camera', 'world', 'image', 'texture', 'node')
SCREEN_TYPES = {
    'Screen', 'Area', 'Region', 'View2D', 'View3DOverlay', 'View3DShading',
    'RegionView3D', 'Histogram', 'Scopes', 'MovieClipScopes', 'NodeTreePath',
    'FileSelectParams', 'FileAssetSelectParams', 'ConsoleLine', 'FileBrowserFSMenuEntry',
    'SequencerPreviewOverlay', 'SequencerTimelineOverlay', 'SequencerCacheOverlay',
}
SCREEN_DNA = {'bScreen', 'ScrArea', 'ARegion', 'View3D', 'bNodeTreePath', 'FileSelectParams',
              'FileAssetSelectParams', 'ConsoleLine', 'FileBrowserFSMenuEntry',
              'View2D', 'View3DOverlay', 'View3DShading', 'RegionView3D', 'Histogram',
              'Scopes', 'MovieClipScopes'}

def screen_type(name):
    return name in SCREEN_TYPES or name.startswith(('Space', 'Spreadsheet', 'ViewerPath'))

def write_table(output, rows):
    output.write_text('{\n' + ',\n'.join(json.dumps(name) + ':' + json.dumps(props, separators=(',', ':'),
                                                         allow_nan=False)
                      for name, props in sorted(rows.items()) if props) + '\n}\n')


def uncomment(source):
    return COMMENT.sub(lambda m: m[0] if m[0].startswith('"') else ' ' + '\n' * m[0].count('\n'), source)


def split_call(text, start):
    args, level = [], 0
    begin = start + 1
    for token in TOKEN.finditer(text, start):
        ch = token[0]
        if ch.startswith('"'):
            continue
        if ch in '({[':
            level += 1
        elif ch in ')}]':
            level -= 1
            if level == 0:
                return args + [text[begin:token.start()].strip()]
        elif level == 1:
            args.append(text[begin:token.start()].strip())
            begin = token.end()
    return []


def literal(arg):
    if re.fullmatch(r'"(?:\\.|[^"\\])*"', arg):
        return json.loads(arg)
    return None


def integer(expr, resolve, c_casts=False):
    expr = re.sub(r'\b(static_cast<[^>]+>)', '', expr)
    if c_casts:
        expr = re.sub(r'\b(?:u?int(?:8|16|32|64)?(?:_t)?|unsigned|short)(?=\s*\()', '', expr)
    expr = re.sub(r'(?<=\d)[uUlL]+\b', '', expr)
    expr = re.sub(r'(?<=[a-fA-F0-9])[uUlL]+\b', '', expr) if expr.startswith('0x') else expr
    scoped = re.sub(r'(?<=\w)::(?=\w)', '__', expr.strip())
    binops = {ast.Add: int.__add__, ast.Sub: int.__sub__, ast.Mult: int.__mul__,
              ast.LShift: int.__lshift__, ast.RShift: int.__rshift__, ast.BitOr: int.__or__,
              ast.BitAnd: int.__and__, ast.BitXor: int.__xor__}

    def calc(node):
        if isinstance(node, ast.Constant) and type(node.value) is int:
            return node.value
        if isinstance(node, ast.Name):
            return resolve(node.id)
        if isinstance(node, ast.BinOp) and type(node.op) in binops:
            left, right = calc(node.left), calc(node.right)
            if isinstance(node.op, (ast.LShift, ast.RShift)) and not 0 <= right <= 63:
                raise ValueError('bit width')
            return binops[type(node.op)](left, right)
        if isinstance(node, ast.UnaryOp):
            fn = {ast.UAdd: int.__pos__, ast.USub: int.__neg__, ast.Invert: int.__invert__}.get(type(node.op))
            if fn:
                return fn(calc(node.operand))
        raise ValueError('not a constant')

    return calc(ast.parse(scoped, mode='eval').body)


def symbols(files):
    values = collections.defaultdict(set)
    for path in files:
        text = uncomment(path.read_text())
        for match in ENUM.finditer(text):
            scope, body = match.groups()
            previous = None
            for entry in body.split(','):
                field, _, value = entry.partition('=')
                field = field.strip()
                if not re.fullmatch(r'\w+', field):
                    continue
                value = value.strip() or (f'{previous} + 1' if previous else '0')
                key = f'{scope}__{field}' if scope else field
                values[key].add(value)
                previous = key
                if scope:
                    values[field].add(value)
        for name, value in re.findall(r'^\s*#\s*define[ \t]+(\w+)[ \t]+([^\n]+)', text, re.M):
            values[name].add(value.strip())
        for name, value in MASK_DECL.findall(text):
            if re.fullmatch(r'[A-Z]\w+', name):
                values[name].add(value.strip())
    return values


def declarations(sources, extended=False):
    structs, props = {}, {}
    if extended:
        sources = expand_helpers(sources, split_call)
    for path, source in sources.items():
        current, handles = {}, {}
        helpers = {
            'rna_armature.cc': {'rna_def_bone_common': 'Bone'},
            'rna_curve.cc': {'rna_def_path': 'Curve', 'rna_def_font': 'TextCurve'},
        }
        for helper, owner in helpers.get(path.name, {}).items():
            # These helpers receive an existing StructRNA rather than defining one.
            start = source.index('static void ' + helper + '(')
            end = source.index('\n}', start)
            source = (f'srna = RNA_def_struct(brna, "{owner}", nullptr);\n'
                      + source[start:end] + '\n' + source)
        for match in CALL.finditer(source):
            variable, func = match.groups()
            args = split_call(source, match.end())
            if not args:
                continue
            func = func.removeprefix('RNA_def_')
            if func == 'rna_def_modifier_panel_open_prop':
                if not extended:
                    continue
                owner, name = current.get(args[0]), literal(args[1])
                if owner and name:
                    props[owner, name] = {'op': 'b', 'field': 'modifier.layout_panel_open_flag',
                                          'mask': f'1 << ({args[2]})', 'silent': True}
                continue
            if func == 'struct' and variable:
                name = literal(args[1])
                current[variable] = name
                if name:
                    structs.setdefault(name, name)
                continue
            if func in ('struct_sdna', 'struct_sdna_from') and current.get(args[0]):
                structs[current[args[0]]] = literal(args[1]) or structs[current[args[0]]]
                continue
            if (func == 'property' or func == 'boolean' and variable
                    or extended and func in ('boolean', 'int', 'float', 'string')) and len(args) >= 4:
                owner, name = current.get(args[0]), literal(args[1])
                handles.pop(variable, None)
                if owner and name:
                    op = TYPE_OP.get(args[2].removeprefix('PROP_')) if func == 'property' else func[0]
                    spec = {'op': op, 'field': name}
                    props[owner, name] = handles[variable] = spec
                continue
            spec = handles.get(args[0])
            if spec is None:
                continue
            what = func.removeprefix('property_')
            if what in SDNA and len(args) >= 3:
                spec.update(op=SDNA[what], dna=literal(args[1]), field=literal(args[2]))
                if what.startswith('boolean') and len(args) >= 4:
                    spec['mask'] = args[3]
                    spec['inverse'] = 'negative' in what
                    spec['bitset'] = 'bitset_array' in what
                if what == 'enum_bitflag_sdna':
                    spec['mask_enum'] = True
            elif what.endswith('_funcs') or what in ('update_runtime', 'editable_func', 'editable_array_func'):
                funcs = [arg for arg in args[1:] if arg not in ('nullptr', 'NULL', '0')]
                # This callback unconditionally returns PROP_EDITABLE in Blender 5.3.
                if funcs == ['"rna_PoseChannel_proxy_editable"']:
                    continue
                if funcs:
                    if extended:
                        spec.setdefault('custom', []).extend(funcs)
                    else:
                        spec['custom'] = funcs
            elif what in ('flag', 'clear_flag') and len(args) >= 2:
                flags = set(re.findall(r'\bPROP_\w+\b', args[1]))
                if flags & {'PROP_IDPROPERTY', 'PROP_PTR_NO_OWNERSHIP'}:
                    spec['special_storage'] = what == 'flag'
                if 'PROP_ID_REFCOUNT' in flags:
                    spec['refcount'] = what == 'flag'
                if 'PROP_ID_SELF_CHECK' in flags:
                    spec['self_check'] = what == 'flag'
            elif what == 'update' and len(args) >= 3:
                spec['update'] = literal(args[2]) or ''
                spec['notifiers'] = args[1]
            elif what == 'enum_items':
                spec['static_items'] = True
    return structs, props


def physical_field(fields, name, path):
    for i, part in enumerate(path.split('.')):
        if name not in fields or part not in fields[name]:
            return None
        info = fields[name][part]
        _, _, name, ptr, _ = info
        if ptr and i + 1 < len(path.split('.')):
            return None
    return info


def table(source, work):
    base = source / 'source/blender'
    files = sorted((base / 'makesrna/intern').glob('rna_*.cc'))
    if not files:
        raise ValueError('expected Blender source root')
    types = sorted((base / 'makesdna').glob('DNA_*_types.h'))
    enums = sorted((base / 'makesdna').glob('DNA_*_enums.h'))
    basic_masks = symbols([*types, *files])
    extended_masks = symbols([*types, *enums, *files])
    memo, pending = {}, set()

    def resolve(name, extended):
        key = (name, extended)
        if key in memo:
            return memo[key]
        if key in pending:
            raise ValueError('recursive symbol')
        pending.add(key)
        try:
            found = set()
            for masks in ((extended_masks,) if extended else (basic_masks, extended_masks)):
                for expr in masks[name]:
                    try:
                        found.add(integer(expr, lambda symbol: resolve(symbol, extended), extended))
                    except (ValueError, SyntaxError, ArithmeticError):
                        pass
                if len(found) == 1:
                    break
                found.clear()
            if len(found) != 1:
                raise ValueError('ambiguous constant')
            memo[key] = value = found.pop()
            return value
        finally:
            pending.remove(key)

    sources = {path: uncomment(path.read_text()) for path in files}
    structs, decls = declarations(sources)
    extra_structs, extra_decls = declarations(sources, extended=True)
    schema_file = work / 'rna-schema.blend'
    bpy.ops.wm.save_as_mainfile(filepath=str(schema_file), compress=False)
    dna = Blend(schema_file).fields
    rename = (base / 'makesdna/intern/dna_rename_defs.h').read_text()
    old_types = {new: old for old, new in re.findall(r'DNA_STRUCT_RENAME\((\w+), (\w+)\)', rename)}
    old_fields = {(owner, new): old for owner, old, new in
                  re.findall(r'DNA_STRUCT_RENAME_MEMBER\((\w+), (\w+), (\w+)\)', rename)}
    runtime = {v.bl_rna.identifier: v.bl_rna for n in dir(bpy.types)
               if hasattr(v := getattr(bpy.types, n), 'bl_rna')}
    def extended_family(owner):
        while (rna := runtime.get(owner)) is not None:
            if screen_type(owner) or owner in {'Light', 'Texture', 'Modifier', 'ParticleSettings', 'Particle',
                         'ParticleSystem', 'ParticleDupliWeight', 'ParticleTarget', 'ChildParticle',
                         'Material', 'World', 'Collection', 'NodeTree', 'Node', 'NodeSocket',
                         'RenderSettings', 'Scene', 'ViewLayer', 'SceneRenderView', 'Image', 'Text',
                         'BlendData'}:
                return True
            if rna.base is None:
                break
            owner = rna.base.identifier
        return False

    for key, spec in extra_decls.items():
        if extended_family(key[0]):
            decls[key] = spec
            structs[key[0]] = extra_structs[key[0]]
    rows, excluded, ambiguous = collections.defaultdict(dict), {}, set()
    authored = {}
    # These RNA getters only retype the owner; they do not compute or locate data.
    views = {
        ('World', 'light_settings'): ('WorldLighting', 'rna_World_lighting_get'),
        ('World', 'mist_settings'): ('WorldMistSettings', 'rna_World_mist_get'),
        ('Object', 'display'): ('ObjectDisplay', 'rna_Object_display_get'),
        ('AnimViz', 'motion_path'): ('AnimVizMotionPaths', 'rna_AnimViz_motion_paths_get'),
        ('SpaceView3D', 'overlay'): ('View3DOverlay', 'rna_SpaceView3D_overlay_get'),
        ('SpaceImageEditor', 'overlay'): ('SpaceImageOverlay', 'rna_SpaceImage_overlay_get'),
        ('SpaceSequenceEditor', 'preview_overlay'): ('SequencerPreviewOverlay', 'rna_SpaceSequenceEditor_preview_overlay_get'),
        ('SpaceSequenceEditor', 'timeline_overlay'): ('SequencerTimelineOverlay', 'rna_SpaceSequenceEditor_timeline_overlay_get'),
        ('SpaceSequenceEditor', 'cache_overlay'): ('SequencerCacheOverlay', 'rna_SpaceSequenceEditor_cache_overlay_get'),
        ('SpaceDopeSheetEditor', 'overlay'): ('SpaceDopeSheetOverlay', 'rna_SpaceDopeSheet_overlay_get'),
        ('SpaceNodeEditor', 'overlay'): ('SpaceNodeOverlay', 'rna_SpaceNode_overlay_get'),
        ('SpaceClipEditor', 'overlay'): ('SpaceClipOverlay', 'rna_SpaceClip_overlay_get'),
        ('SpaceImageEditor', 'uv_editor'): ('SpaceUVEditor', 'rna_SpaceImageEditor_uvedit_get'),
    }
    view_types = {kind for kind, _ in views.values()}
    # These setters live in the native physics authoring path; here we bind
    # the corresponding plain SDNA getters and the stock identifiers.
    native_setters = {
        ('Collection', 'hide_select'): 'rna_Collection_hide_select_set',
        ('Scene', 'use_preview_range'): 'rna_Scene_use_preview_range_set',
        ('RenderSettings', 'threads'): 'rna_RenderSettings_threads_get',
        ('RenderSettings', 'threads_mode'): 'rna_RenderSettings_threads_mode_get',
        ('SceneRenderView', 'name'): 'rna_SceneRenderView_name_set',
        ('FluidDomainSettings', 'domain_type'): 'rna_Fluid_domaintype_set',
        ('FluidFlowSettings', 'flow_type'): 'rna_Fluid_flowtype_set',
        # Stock only copies the string, without reading or writing cache files.
        ('FluidDomainSettings', 'cache_directory'): 'rna_Fluid_cache_directory_set',
        # Blender's other update is a transient absolute-path cache; our
        # library path consumers resolve it from the stored form when used.
        ('Library', 'filepath'): 'rna_Library_filepath_set',
        ('KinematicConstraint', 'ik_type'): 'rna_Constraint_ik_type_set',
        # `set_ik_solver` keeps the parameter block in step with the solver.
        ('Pose', 'ik_solver'): 'rna_Pose_ik_solver_set',
        ('Pose', 'ik_param'): 'rna_Pose_ikparam_typef',
        ('Camera', 'custom_mode'): 'rna_Camera_custom_mode_set',
        ('Curve', 'bevel_mode'): 'rna_Curve_bevel_mode_set',
        # These callbacks update the transient audio-engine speaker; the saved
        # value is simply the clamped RNA value.
        **{('Speaker', name): 'rna_Speaker_' + name + '_set' for name in (
            'volume_max', 'volume_min', 'attenuation', 'cone_angle_outer',
            'cone_angle_inner', 'cone_volume_outer',
        )},
    }
    allocated_strings = {
        ('NodeTree', 'description'),
        ('Curves', 'surface_uv_map'),
        ('GeometryAttributeConstraint', 'attribute_name'),
        ('Camera', 'custom_bytecode'),
    }
    native_callbacks = {
        ('Camera', 'custom_bytecode'): [
            'rna_Camera_custom_bytecode_get', 'rna_Camera_custom_bytecode_length',
            'rna_Camera_custom_bytecode_set',
        ],
        ('PoseBone', 'custom_shape'): [
            'rna_Pose_custom_shape_set', 'rna_Pose_custom_shape_object_poll',
        ],
        ('FollowTrackConstraint', 'camera'): [
            'rna_Constraint_followTrack_camera_set', 'rna_Constraint_cameraObject_poll',
        ],
        ('FollowTrackConstraint', 'depth_object'): [
            'rna_Constraint_followTrack_depthObject_set', 'rna_Constraint_followTrack_depthObject_poll',
        ],
        ('ObjectSolverConstraint', 'camera'): [
            'rna_Constraint_objectSolver_camera_set', 'rna_Constraint_cameraObject_poll',
        ],
    }
    # Several IDs have an RNA subtype selected by a saved DNA discriminator.
    # Do not expose the union of subtype-only fields on every instance.
    subtype_codes = {
        'Lamp': {
            'PointLight': 'LA_LOCAL', 'SpotLight': 'LA_SPOT',
            'SunLight': 'LA_SUN', 'AreaLight': 'LA_AREA',
        },
        'Tex': {
            'CloudsTexture': 'TEX_CLOUDS', 'WoodTexture': 'TEX_WOOD',
            'MarbleTexture': 'TEX_MARBLE', 'MagicTexture': 'TEX_MAGIC',
            'BlendTexture': 'TEX_BLEND', 'StucciTexture': 'TEX_STUCCI',
            'NoiseTexture': 'TEX_NOISE', 'ImageTexture': 'TEX_IMAGE',
            'MusgraveTexture': 'TEX_MUSGRAVE', 'VoronoiTexture': 'TEX_VORONOI',
            'DistortedNoiseTexture': 'TEX_DISTNOISE',
        },
        'LightProbe': {
            'LightProbePlane': 'LIGHTPROBE_TYPE_PLANE',
            'LightProbeSphere': 'LIGHTPROBE_TYPE_SPHERE',
            'LightProbeVolume': 'LIGHTPROBE_TYPE_VOLUME',
        },
        'bNodeTree': {'CompositorNodeTree': 'NTREE_COMPOSIT'},
        'Curve': {'TextCurve': 'OB_FONT'},
    }

    def describe(owner, name, decl):
        rna = runtime[owner].properties.get(name)
        field, op = decl['field'], decl['op']
        if rna is None or not field or op is None or rna.is_runtime:
            return 'not a stored scalar or pointer'
        if (view := views.get((owner, name))) is not None and decl.get('custom') == [json.dumps(view[1])]:
            target, _ = view
            if rna.is_readonly and rna.fixed_type.identifier == target and structs[owner] == structs[target]:
                return structs[owner], {'f': '', 'k': 'n', 'r': 1, 't': target}
        callbacks = decl.get('custom', [])
        handled_callbacks = native_callbacks.get((owner, name), [native_setters.get((owner, name))])
        plain_callbacks = {('Collection', 'color_tag'), ('NodeTree', 'color_tag'), ('Modifier', 'show_expanded'),
                           ('Modifier', 'is_active'), ('Modifier', 'use_pin_to_last'),
                           ('Material', 'use_transparent_shadow'),
                           ('ParticleSettings', 'line_length_head'), ('ParticleSettings', 'line_length_tail'),
                           ('ArrayModifier', 'curve'), ('MaskModifier', 'armature'),
                           ('ShrinkwrapModifier', 'auxiliary_target'), ('GreasePencilShrinkwrapModifier', 'auxiliary_target')}
        plain_modifier_name = owner.endswith(('Modifier', 'ModifierData')) and (
            name in {'vertex_group_name', 'target_vertex_group', 'rim_vertex_group', 'shell_vertex_group',
                     'mask_tex_uv_layer', 'mask_vertex_group'}
            or name == 'vertex_group' and owner != 'ExplodeModifier'
            or name == 'uv_layer' and callbacks == ['"rna_MappingInfoModifier_uvlayer_name_set"'])
        gp_filter = owner.startswith('GreasePencil') and name == 'material_filter'
        shrinkwrap_cull = owner in ('ShrinkwrapModifier', 'GreasePencilShrinkwrapModifier') and name == 'cull_face'
        if callbacks and (owner, name) not in plain_callbacks and not (
            plain_modifier_name or gp_filter or shrinkwrap_cull
        ) and callbacks != list(map(json.dumps, handled_callbacks)):
            return 'custom callbacks: ' + ', '.join(callbacks)
        if decl.get('special_storage'):
            return 'special storage or pointer ownership'
        if TYPE_OP.get(rna.type) != op:
            return 'declaration type does not match runtime'
        source_type = decl.get('dna') or structs[owner]
        extended = extended_family(owner)
        owner_type = old_types.get(source_type, source_type) if extended else source_type
        if (owner, name) == ('Modifier', 'show_expanded'):
            decl = {**decl, 'mask': '1'}
        if shrinkwrap_cull:
            field = 'shrink_opts' if owner.startswith('GreasePencil') else 'shrinkOpts'
            decl = {**decl, 'mask_enum': True}
        if (owner, name) in {('ParticleSettings', 'line_length_head'), ('ParticleSettings', 'line_length_tail')}:
            field = f"draw_line[{int(name == 'line_length_head')}]"
        component = re.fullmatch(r'(.+)\[(\d+)\]', field)
        if component:
            field = component[1]
        field = old_fields.get((source_type, field), field)
        allocated = (owner, name) in allocated_strings
        info = physical_field(dna, owner_type, field)
        if info is None:
            return 'not present in saved SDNA'
        _, size, dna_type, ptr, storage_count = info
        arity = getattr(rna, 'array_length', 0)
        row = {'f': field, 'k': op}
        if component:
            row.update(partial=True, start=int(component[2]))
        if decl.get('silent'):
            row['silent'] = True
        if allocated:
            row['allocated'] = True
        if code := subtype_codes.get(owner_type, {}).get(owner):
            row['g'] = [resolve(code, extended)]
        if rna.is_readonly:
            row['r'] = 1
        if arity:
            row['n'] = arity
        if op == 'p':
            if storage_count != 1 or dna_type not in dna:
                return 'pointer to unsupported storage'
            row['t'] = dna_type
            if not ptr:
                row['k'] = 'n'
            elif not rna.is_readonly:
                base_type = rna.fixed_type
                default_count = False
                while base_type:
                    if base_type.identifier in ('Object', 'Collection', 'Scene', 'Text', 'WindowManager'):
                        break
                    if base_type.identifier == 'ID':
                        default_count = True
                        break
                    base_type = base_type.base
                if decl.get('refcount', default_count):
                    row['c'] = 1
                if decl.get('self_check'):
                    row['x'] = 1
            if rna.is_never_none:
                row['q'] = 1
            row['d'] = None
        elif op == 's':
            if dna_type != 'char' or (storage_count == 1 and not ptr):
                return 'not a character array'
            if ptr and not rna.is_readonly and not allocated:
                return 'mutable allocated string'
            row['d'] = rna.default
        else:
            if ptr or (op == 'f' and dna_type != 'float') or (op != 'f' and not INTEGER.fullmatch(dna_type)):
                return 'nontrivial storage conversion'
            if component:
                if int(component[2]) + (arity or 1) > storage_count:
                    return 'array component does not match storage'
            elif not decl.get('bitset') and (arity or 1) != storage_count:
                return 'array dimensions do not match storage'
            if op == 'b':
                if decl.get('bitset'):
                    row['b'] = 1
                if decl.get('inverse'):
                    row['v'] = 1
                try:
                    mask = integer(decl.get('mask', '0'), lambda symbol: resolve(symbol, extended), extended)
                    if not -(1 << 63) <= mask < 1 << 63:
                        raise ValueError('mask width')
                    if mask:
                        row['m'] = mask
                except (ValueError, SyntaxError, ArithmeticError):
                    return 'unresolved boolean mask: ' + decl['mask']
            if op == 'e':
                items = [[item.identifier, item.value] for item in rna.enum_items_static if item.identifier]
                if not items or not decl.get('static_items'):
                    return 'no resolved static enum choices'
                row['e'] = items
                if rna.is_enum_flag:
                    row['a'] = 1
                if decl.get('mask_enum'):
                    mask = 0
                    for _, value in items:
                        mask |= value
                    row['m'] = mask
            if op in 'if':
                row['l'], row['h'] = rna.hard_min, rna.hard_max
            default = list(rna.default_array) if arity else (sorted(rna.default_flag) if op == 'e' and rna.is_enum_flag else rna.default)
            if not isinstance(default, float) or math.isfinite(default):
                row['d'] = default
        if not rna.is_readonly and row['k'] != 'n':
            update = decl.get('update')
            notifier = decl.get('notifiers', '')
            if update:
                row['u'] = update
            elif notifier and 'ND_DRAW' in notifier and 'ND_RENDER_OPTIONS' not in notifier:
                row['silent'] = True
            elif any(word in notifier.lower() for word in UPDATE_MARKERS):
                row['u'] = notifier
        return owner_type, row

    # The shared animviz declarations are passed an existing StructRNA handle.
    for owner in ('Object', 'Pose'):
        decls[owner, 'animation_visualization'] = {'field': 'avs', 'op': 'p'}
    decls['ViewLayer', 'eevee'] = {'field': 'eevee', 'op': 'p'}
    # RNA drives these pointers through the relevant native handlers.
    decls['Scene', 'background_set'].pop('custom', None)
    decls['ParticleSettings', 'instance_object'].pop('custom', None)
    for (owner, name), decl in sorted(decls.items()):
        if owner not in runtime:
            continue
        data = describe(owner, name, decl)
        label = f'{owner}.{name}'
        if isinstance(data, str):
            excluded[label] = data
            continue
        struct, row = data
        if owner in view_types:
            struct = owner
        authored[owner, name] = (struct, row)
        existing = rows[struct].get(name)
        if existing is None:
            rows[struct][name] = row.copy()
        elif {k: v for k, v in existing.items() if k != 'g'} == {k: v for k, v in row.items() if k != 'g'}:
            if 'g' in existing and 'g' in row:
                existing['g'] = sorted(set(existing['g'] + row['g']))
            else:
                existing.pop('g', None)
        else:
            ambiguous.add((struct, name))
    for struct, name in sorted(ambiguous):
        rows[struct].pop(name, None)
        variants = [(kind, row) for (kind, prop), (dna, row) in authored.items()
                    if struct == dna and prop == name]
        if len(variants) > 1 and all(len(row.get('g', [])) == 1 for _, row in variants):
            for _, row in variants:
                rows[f"{struct}/{row['g'][0]}"][name] = {k: v for k, v in row.items() if k != 'g'}
        else:
            excluded[f'{struct}.{name}'] = 'ambiguous RNA definitions share a DNA type'
    coverage = collections.defaultdict(dict)
    for (owner, name), (struct, row) in authored.items():
        if (struct, name) not in ambiguous or f'{struct}.{name}' not in excluded:
            coverage[owner][name] = row
    return rows, excluded, coverage


if __name__ == '__main__':
    if bpy.app.version[:2] != (5, 3):
        raise RuntimeError('Blender 5.3 is required')
    args = sys.argv[sys.argv.index('--') + 1:]
    source, work = map(pathlib.Path, args[:2])
    rows, excluded, coverage = table(source.resolve(), work.resolve())
    output = pathlib.Path(__file__).with_name('rna53.json')
    # Rows the declarations cannot give (computed or callback storage, and Python-defined
    # properties) are written by hand in the supplement; a null drops a generated row.
    supplement = json.loads(output.with_name('rna53_supplement.json').read_text())
    for struct, properties in supplement.items():
        target = rows.setdefault(struct, {})
        for name, row in properties.items():
            if row is None:
                target.pop(name, None)
            else:
                target[name] = row
        if not target:
            del rows[struct]
    if args[2:] == ['--screen']:
        authored = json.loads(output.read_text())
        for name, props in rows.items():
            if name in SCREEN_DNA or screen_type(name):
                authored.setdefault(name, {}).update(props)
        write_table(output, authored)
        (work / 'screen-exclusions.json').write_text(json.dumps({
            key: value for key, value in excluded.items() if screen_type(key.partition('.')[0])
        }, indent=2) + '\n')
        sys.exit(0)
    if args[2:]:
        raise RuntimeError('expected SOURCE WORKDIR [--screen]')
    write_table(output, rows)
    write_node_metadata(bpy, output.with_name('node_metadata53.json'))
    write_grease_modifier_defaults(bpy, work, output.with_name('grease_modifiers53.json'))
    (work / 'rna-exclusions.json').write_text(json.dumps(excluded, indent=2) + '\n')
    (work / 'rna-coverage.json').write_text(json.dumps(coverage, separators=(',', ':')) + '\n')
    print(f'Generated {sum(map(len, rows.values()))} properties in {len(rows)} DNA types; {len(excluded)} exclusions')
