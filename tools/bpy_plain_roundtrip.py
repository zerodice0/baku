"""Stock Blender: -P bpy_plain_roundtrip.py -- prepare WORKDIR or verify WORKDIR.

Prepare saves stock input fixtures and a daemon program. Run the program with
`ba script WORKDIR/rna-roundtrip.js --root WORKDIR`. Verify reopens the resulting
Baku .blend in stock Blender. Unavailable sample types are counted separately.
"""

import collections
import json
import math
import pathlib
import random
import sys

import bpy
import mathutils

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from bpy_parity import ROOTS, fixture


RNA_ERRORS = (AttributeError, IndexError, KeyError, RuntimeError, TypeError, ValueError,
              ReferenceError, OverflowError)


def resolve(path):
    return eval(path, {'__builtins__': {}, 'D': bpy.data, 'C': bpy.context})


def value_of(obj, name):
    val = getattr(obj, name)
    if val is None or isinstance(val, (str, int, float, bool)):
        return val
    if isinstance(val, bpy.types.ID):
        return val.name
    if isinstance(val, set):
        return sorted(val)
    if isinstance(val, mathutils.Matrix):
        return [list(row) for row in val]
    return list(val)


def extend_fixture():
    """Expose saved types beyond the 37 inventory roots."""
    D, C = bpy.data, bpy.context
    col = D.collections['ParityCollection']
    ob = D.objects['ParityMesh']
    for collection, variants in {
        'lights': [('SUN',), ('SPOT',), ('AREA',)],
        'lightprobes': [('SPHERE',), ('PLANE',), ('VOLUME',)],
        'textures': [(kind,) for kind in ('BLEND', 'CLOUDS', 'DISTORTED_NOISE', 'MAGIC', 'MARBLE',
                                           'MUSGRAVE', 'NOISE', 'STUCCI', 'VORONOI', 'WOOD')],
        'curves': [('FONT',), ('SURFACE',)], 'lattices': [()], 'metaballs': [()],
        'speakers': [()], 'worlds': [()], 'palettes': [()], 'brushes': [()], 'masks': [()],
        'linestyles': [()], 'pointclouds': [()], 'volumes': [()], 'grease_pencils': [()],
        'particles': [()], 'node_groups': [('GeometryNodeTree',), ('CompositorNodeTree',)],
        'images': [(8, 8), (8, 8)], 'materials': [()],
    }.items():
        for n, args in enumerate(variants):
            datablock = getattr(D, collection).new(f'Probe-{collection}-{n}', *args)
            datablock.use_fake_user = True
            if collection in {'lights', 'lightprobes', 'curves', 'lattices', 'metaballs',
                              'speakers', 'pointclouds', 'volumes', 'grease_pencils'}:
                col.objects.link(D.objects.new(datablock.name, datablock))
    D.palettes['Probe-palettes-0'].colors.new()
    D.metaballs['Probe-metaballs-0'].elements.new()
    D.materials.create_gpencil_data(D.materials['Probe-materials-0'])
    D.cameras['ParityCamera'].background_images.new()
    D.curves['Probe-curves-1'].splines.new('NURBS').points.add(3)
    D.curves['ParityCurve'].splines.new('BEZIER').bezier_points.add(3)
    D.curves['ParityCurve'].splines.new('NURBS').points.add(3)
    D.masks['Probe-masks-0'].layers.new(name='Probe')
    D.grease_pencils['Probe-grease_pencils-0'].layers.new('Probe').frames.new(1)
    image = D.images['Probe-images-0']
    image.source = 'TILED'
    image.tiles.new(1002)
    sc = C.scene
    sc.view_layers.new('Probe Layer')
    sc.view_layers[0].aovs.add()
    sc.timeline_markers.new('Probe')
    sc.keying_sets.new(idname='Probe')
    sc.render.views.new('Probe View')
    sc.sequence_editor_create().strips.new_effect('Probe Color', 'COLOR', 1, 1, length=12)
    tree = D.node_groups['ParityTree']
    panel = tree.interface.new_panel('Probe')
    tree.interface.new_socket(name='Probe Float', in_out='INPUT', socket_type='NodeSocketFloat', parent=panel)
    for group, node_types in [
        (tree, ('ShaderNodeTexImage', 'ShaderNodeTexNoise', 'ShaderNodeTexWhiteNoise',
                'ShaderNodeValToRGB', 'ShaderNodeRGBCurve', 'ShaderNodeFloatCurve')),
        (D.node_groups['Probe-node_groups-0'], ('GeometryNodeSimulationInput',
            'GeometryNodeSimulationOutput', 'GeometryNodeRepeatInput', 'GeometryNodeRepeatOutput')),
        (D.node_groups['Probe-node_groups-1'], ('CompositorNodeImage', 'CompositorNodeColorBalance',
            'CompositorNodeGlare', 'CompositorNodeLensdist', 'CompositorNodeCryptomatteV2')),
    ]:
        for node_type in node_types:
            group.nodes.new(node_type)
    fc = resolve(ROOTS['FCurve'][0])
    for kind in ('GENERATOR', 'FNGENERATOR', 'ENVELOPE', 'CYCLES', 'NOISE', 'LIMITS', 'STEPPED', 'SMOOTH'):
        if kind not in fc.modifiers.bl_rna.functions['new'].parameters['type'].enum_items:
            continue
        mod = fc.modifiers.new(kind)
        if kind == 'ENVELOPE':
            mod.control_points.add(2)
    for field in ('modifiers', 'constraints'):
        items = getattr(ob, field)
        params = items.bl_rna.functions['new'].parameters['type']
        for kind in params.enum_items.keys():
            if not kind or kind in {'PARTICLE_SYSTEM', 'NODES'}:
                continue
            try:
                if field == 'modifiers':
                    items.new(kind, kind)
                else:
                    items.new(kind)
            except (RuntimeError, ValueError):
                # Some types cannot be attached to a mesh object.
                pass
    C.view_layer.update()


def sample_objects(stock_props):
    queue = collections.deque((path, resolve(path)) for path, _ in ROOTS.values())
    targets = []
    for prop in bpy.data.bl_rna.properties:
        if prop.type != 'COLLECTION' or prop.identifier in {'screens', 'window_managers', 'workspaces', 'libraries'}:
            continue
        for item in getattr(bpy.data, prop.identifier):
            if isinstance(item, bpy.types.ID):
                path = f'D.{prop.identifier}[{json.dumps(item.name)}]'
                targets.append((prop.identifier, item))
                queue.append((path, item))
    samples, visited = {}, set()
    while queue:
        path, sample = queue.popleft()
        try:
            rna = sample.bl_rna
        except (AttributeError, ReferenceError):
            continue
        if rna.identifier in {'Context', 'WindowManager', 'Screen', 'WorkSpace'}:
            continue
        base = rna
        while base is not None:
            if base.identifier in stock_props:
                samples.setdefault(base.identifier, path)
            base = base.base
        identity = (rna.identifier, sample.as_pointer())
        if identity in visited or len(path) > 190:
            continue
        visited.add(identity)
        for prop in rna.properties:
            if prop.type not in ('POINTER', 'COLLECTION') or prop.identifier in ('rna_type', 'original', 'screens', 'window_managers', 'workspaces', 'libraries'):
                continue
            name = f'{path}.{prop.identifier}'
            try:
                child = getattr(sample, prop.identifier)
                if prop.type == 'POINTER':
                    queue.append((name, child))
                elif len(child):
                    for i, item in enumerate(child):
                        queue.append((f'{name}[{i}]', item))
            except RNA_ERRORS:
                pass
    return samples, targets


def random_value(rng, spec, old):
    if spec['k'] == 'e':
        existing = old if isinstance(old, list) else [old]
        options = [name for name, _ in spec['e'] if name not in existing]
        if not options:
            return [] if spec.get('a') else old
        return [rng.choice(options)] if spec.get('a') else rng.choice(options)
    if spec['k'] == 's':
        return 'RNA-stock-53' if old != 'RNA-stock-53' else 'RNA-stock-53-2'
    def scalar(v):
        if spec['k'] == 'b':
            return not v
        low, high = spec['l'], spec['h']
        if spec['k'] == 'i':
            choices = [n for n in range(max(int(low), int(v) - 3), min(int(high), int(v) + 3) + 1) if n != v]
            return rng.choice(choices) if choices else v
        return rng.uniform(max(low, v - .3), min(high, v + .3))
    return [scalar(v) for v in old] if spec.get('n') else scalar(old)


def read_stock(row, path, key, field):
    try:
        row[field] = value_of(resolve(path), key)
    except RNA_ERRORS as error:
        row[field + '_error'] = f'{type(error).__name__}: {error}'


def writable(spec):
    return not spec.get('r') and spec['k'] in 'bifesp'


def prepare(work):
    stock_props = json.loads((work / 'rna-coverage.json').read_text())
    fixture(bpy)
    extend_fixture()
    bpy.ops.wm.save_as_mainfile(filepath=str(work / 'rna-base.blend'), compress=False)
    samples, targets = sample_objects(stock_props)
    observations, excluded, renamed = [], {}, {}
    rng = random.Random(0x53)
    trials = [(name, path, key, spec)
              for name, path in sorted(samples.items())
              for key, spec in stock_props[name].items() if writable(spec)]
    # Change pointer targets and RNA selectors after the fields they may hide.
    trials.sort(key=lambda row: (row[2] == 'name', row[3]['k'] == 'p', row[2] == 'type'))
    for name, path, key, spec in trials:
        label = f'{name}.{key}'
        if label == 'MeshPolygon.loop_start':
            excluded[label] = 'an isolated loop boundary write invalidates mesh topology'
            continue
        if key == 'use_fake_user':
            excluded[label] = 'clearing the only user removes the saved fixture datablock'
            continue
        try:
            sample = resolve(path)
            if sample is None or not isinstance(sample, getattr(bpy.types, name)):
                excluded[label] = 'an earlier stock write changed the fixture path or RNA type'
                continue
            old = value_of(sample, key)
            pointer = None
            if spec['k'] == 'p':
                prop = sample.bl_rna.properties[key]
                cls = getattr(bpy.types, prop.fixed_type.identifier)
                current = getattr(sample, key)
                choices = [(collection, target) for collection, target in targets
                           if isinstance(target, cls) and target != sample and target != current]
                if choices:
                    collection, value = rng.choice(choices)
                    new = value.name
                    pointer = [collection, new]
                elif old is not None:
                    value = new = None
                    pointer = []
                else:
                    excluded[label] = 'no saved datablock satisfying the RNA pointer type'
                    continue
            else:
                if isinstance(old, list) and old and isinstance(old[0], list):
                    width = len(old[0])
                    flat = random_value(rng, spec, [item for row in old for item in row])
                    new = [flat[i:i + width] for i in range(0, len(flat), width)]
                else:
                    new = random_value(rng, spec, old)
                value = set(new) if spec.get('a') else new
            if new == old:
                excluded[label] = 'sample has no different value inside the randomized range'
                continue
            setattr(sample, key, value)
            expected = value_of(sample, key)
            if key == 'name' and isinstance(sample, bpy.types.ID) and path.endswith(']'):
                head, bracket = path.rsplit('[', 1)
                if bracket.startswith('"'):
                    renamed[path] = f'{head}[{json.dumps(expected)}]'
        except RNA_ERRORS as error:
            excluded[label] = f'{type(error).__name__}: {error}'
            continue
        observations.append(dict(label=label, path=path, key=key, old=old, new=new,
                                 expected=expected, pointer=pointer))
    for row in observations:
        p = row['path']
        root = next((r for r in renamed if p == r or p.startswith(r + '.')), None)
        row['stock_path'] = renamed[root] + p[len(root):] if root else p
        read_stock(row, row['stock_path'], row['key'], 'stock_final')
    bpy.ops.wm.save_as_mainfile(filepath=str(work / 'rna-stock.blend'), compress=False)
    bpy.ops.wm.open_mainfile(filepath=str(work / 'rna-stock.blend'), load_ui=False)
    for row in observations:
        read_stock(row, row['stock_path'], row['key'], 'stock_reopened')
    unavailable = {name: sorted(key for key, spec in stock_props[name].items() if writable(spec))
                   for name in sorted(set(stock_props) - samples.keys())}
    inventory = {'observations': observations, 'unavailable': unavailable, 'excluded': excluded}
    (work / 'rna-roundtrip.json').write_text(json.dumps(inventory, indent=2))
    cases = [{k: row[k] for k in ('label', 'key', 'new', 'pointer')} for row in observations]
    closures = ',\n'.join(f'() => ({row["path"]})' for row in observations)
    stock_paths = ',\n'.join(f'() => ({row["stock_path"]})' for row in observations)
    program = (f'const cases = {json.dumps(cases)};\nconst sample = [{closures}];\nconst stock = [{stock_paths}];\n'
               f'await ba.session.open({{path: {json.dumps(str(work / "rna-stock.blend"))}}});\n'
               '''const read = (obj, key) => {
  const value = obj[key];
  if (value === undefined) throw new Error('missing RNA property');
  if (value && typeof value === 'object' && value.__h !== undefined) return value.name;
  return typeof value?.toArray === 'function' ? value.toArray() : value;
};
const status = [];
for (let i = 0; i < cases.length; i++) {
  const row = cases[i], out = {label: row.label};
  try { out.fromStock = read(stock[i](), row.key); } catch (e) { out.readError = String(e.message); }
  status.push(out);
}
'''
               f'await ba.session.open({{path: {json.dumps(str(work / "rna-base.blend"))}}});\n'
               '''for (let i = 0; i < cases.length; i++) {
  const row = cases[i], out = status[i];
  try {
    const obj = sample[i]();
    read(obj, row.key);
    const ptr = row.pointer;
    obj[row.key] = ptr === null ? row.new : ptr.length === 0 ? null : D[ptr[0]][ptr[1]];
    out.authored = read(obj, row.key);
  } catch (e) { out.writeError = String(e.message); }
}
'''
               f'await ba.session.save({{path: {json.dumps(str(work / "rna-baku.blend"))}}});\nreturn status;\n')
    (work / 'rna-roundtrip.js').write_text(program)
    print(f'{len(observations)} stock writes, {len(excluded)} skipped writable properties, '
          f'{sum(map(len, unavailable.values()))} properties of {len(unavailable)} unavailable types.')


def matches(got, want):
    if isinstance(want, list):
        return isinstance(got, list) and len(got) == len(want) and all(matches(g, w) for g, w in zip(got, want))
    if type(want) is float:
        return type(got) in (int, float) and math.isclose(want, got, abs_tol=2e-6, rel_tol=2e-6)
    return got == want


def verify(work):
    bpy.ops.wm.open_mainfile(filepath=str(work / 'rna-baku.blend'), load_ui=False)
    cases = json.loads((work / 'rna-roundtrip.json').read_text())['observations']
    daemon = json.loads((work / 'rna-roundtrip-daemon.json').read_text())
    daemon = daemon.get('result', daemon) if isinstance(daemon, dict) else daemon
    result = {}
    for row, reported in zip(cases, daemon, strict=True):
        label = row['label']
        assert reported['label'] == label, reported
        entry = dict(reported, expected=row['expected'])
        entry['stock_to_baku'] = ('fromStock' in reported and 'stock_reopened' in row
                                  and matches(reported['fromStock'], row['stock_reopened']))
        entry['stock_clamp_or_update'] = not matches(row['new'], row['expected'])
        entry['stock_dependent_update'] = 'stock_final' in row and not matches(row['stock_final'], row['expected'])
        entry['stock_versioning'] = ('stock_reopened' in row and 'stock_final' in row
                                     and not matches(row['stock_reopened'], row['stock_final']))
        if 'writeError' not in reported:
            read_stock(entry, row['stock_path'], row['key'], 'fromBaku')
            entry['baku_to_stock'] = ('fromBaku' in entry and 'stock_reopened' in row
                                      and matches(entry['fromBaku'], row['stock_reopened']))
        result[label] = entry
    (work / 'rna-roundtrip-comparison.json').write_text(json.dumps(result, indent=2))
    for field in ('stock_to_baku', 'baku_to_stock'):
        print(field, sum(r.get(field) is True for r in result.values()), '/', len(result))


if __name__ == '__main__':
    action, workdir = sys.argv[sys.argv.index('--') + 1:]
    {'prepare': prepare, 'verify': verify}[action](pathlib.Path(workdir).resolve())
