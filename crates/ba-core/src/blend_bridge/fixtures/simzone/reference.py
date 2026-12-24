import bpy, json
from mathutils import Vector

out = fixture_dir
bpy.ops.wm.read_factory_settings(use_empty=True)
s = bpy.context.scene
s.frame_end = 60

def group(name):
    t = bpy.data.node_groups.new(name, 'GeometryNodeTree')
    for io in ('INPUT', 'OUTPUT'):
        t.interface.new_socket(name='Geometry', in_out=io, socket_type='NodeSocketGeometry')
    return t, t.nodes.new('NodeGroupInput'), t.nodes.new('NodeGroupOutput')

def zone(tree):
    a = tree.nodes.new('GeometryNodeSimulationInput')
    b = tree.nodes.new('GeometryNodeSimulationOutput')
    a.pair_with_output(b)
    return a, b

def link(t, a, out, b, inp):
    t.links.new(a.outputs[out], b.inputs[inp])

def mesh(name, vertices, tree):
    m = bpy.data.meshes.new(name)
    m.from_pydata(vertices, [], [])
    o = bpy.data.objects.new(name, m)
    s.collection.objects.link(o)
    mod = o.modifiers.new('Simulation', 'NODES')
    mod.node_group = tree
    return o

def grow(t, g, result, dz):
    a, b = zone(t)
    move = t.nodes.new('GeometryNodeSetPosition')
    move.inputs['Offset'].default_value = (0, 0, dz)
    link(t, g, 'Geometry', a, 'Geometry')
    link(t, a, 'Geometry', move, 'Geometry')
    link(t, move, 'Geometry', b, 'Geometry')
    link(t, b, 'Geometry', result, 'Geometry')

tr, gi, go = group('Audit')
grow(tr, gi, go, .25)
audit = mesh('Audit', [(0, 0, 0)], tr)
tr, gi, go = group('Nested')
inner, ii, io = group('Nested Inner')
grow(inner, ii, io, .125)
gn = tr.nodes.new('GeometryNodeGroup')
gn.node_tree = inner
link(tr, gi, 'Geometry', gn, 'Geometry')
link(tr, gn, 'Geometry', go, 'Geometry')
nested = mesh('Nested', [(0, 0, 0), (1, 0, .25)], tr)

tr, gi, go = group('Growing Curves')
a, b = zone(tr)
line = tr.nodes.new('GeometryNodeCurvePrimitiveLine')
line.inputs['End'].default_value = (1, 0, 0)
move = tr.nodes.new('GeometryNodeSetPosition')
move.inputs['Offset'].default_value = (0, 0, .125)
join = tr.nodes.new('GeometryNodeJoinGeometry')
link(tr, a, 'Geometry', move, 'Geometry')
link(tr, line, 'Curve', join, 'Geometry')
link(tr, move, 'Geometry', join, 'Geometry')
link(tr, join, 'Geometry', b, 'Geometry')
verts = tr.nodes.new('GeometryNodeCurveToPoints')
verts.mode = 'EVALUATED'
back = tr.nodes.new('GeometryNodePointsToVertices')
link(tr, b, 'Geometry', verts, 'Curve')
link(tr, verts, 'Points', back, 'Points')
link(tr, back, 'Mesh', go, 'Geometry')
curves = mesh('Growing Curves', [], tr)

tr, gi, go = group('Particles')
a, b = zone(tr)
cloud = tr.nodes.new('GeometryNodeMeshToPoints')
link(tr, gi, 'Geometry', cloud, 'Mesh')
store = tr.nodes.new('GeometryNodeStoreNamedAttribute')
store.data_type = 'FLOAT_VECTOR'
store.inputs['Name'].default_value = 'velocity'
store.inputs['Value'].default_value = (0, 0, -1.5)
link(tr, cloud, 'Points', store, 'Geometry')
link(tr, store, 'Geometry', a, 'Geometry')
read = tr.nodes.new('GeometryNodeInputNamedAttribute')
read.data_type = 'FLOAT_VECTOR'
read.inputs['Name'].default_value = 'velocity'
scale = tr.nodes.new('ShaderNodeVectorMath')
scale.operation = 'SCALE'
link(tr, read, 'Attribute', scale, 0)
link(tr, a, 'Delta Time', scale, 'Scale')
length = tr.nodes.new('ShaderNodeVectorMath')
length.operation = 'LENGTH'
link(tr, scale, 'Vector', length, 0)
ray = tr.nodes.new('GeometryNodeRaycast')
grid = tr.nodes.new('GeometryNodeMeshGrid')
link(tr, grid, 'Mesh', ray, 'Target Geometry')
link(tr, read, 'Attribute', ray, 'Ray Direction')
link(tr, length, 'Value', ray, 'Ray Length')
switch = tr.nodes.new('GeometryNodeSwitch')
switch.input_type = 'VECTOR'
link(tr, ray, 'Is Hit', switch, 'Switch')
link(tr, scale, 'Vector', switch, 'False')
move = tr.nodes.new('GeometryNodeSetPosition')
link(tr, a, 'Geometry', move, 'Geometry')
link(tr, switch, 'Output', move, 'Offset')
link(tr, move, 'Geometry', b, 'Geometry')
back = tr.nodes.new('GeometryNodePointsToVertices')
link(tr, b, 'Geometry', back, 'Points')
link(tr, back, 'Mesh', go, 'Geometry')
particles = mesh('Particles', [(0, 0, .2), (.25, .25, .72), (.5, .5, 2.)], tr)
objects = [audit, nested, curves, particles]
check = {1, 2, 3, 5, 30, 60}

def positions(objects, frame):
    dg = bpy.context.evaluated_depsgraph_get()
    return {o.name: [list(p.co) for p in o.evaluated_get(dg).data.vertices] for o in objects}

s.frame_set(1)
bpy.ops.wm.save_as_mainfile(filepath=str(out / 'live.blend'), compress=False)
expected = {}
for f in range(1, 61):
    s.frame_set(f)
    if f in check:
        expected[f] = positions(objects, f)
(out / 'reference.json').write_text(json.dumps(expected))
for o in objects:
    o.select_set(True)
bpy.context.view_layer.objects.active = audit
s.frame_set(1)
assert 'FINISHED' in bpy.ops.object.simulation_nodes_cache_bake(selected=True)
bpy.ops.wm.save_as_mainfile(filepath=str(out / 'blender-packed.blend'), compress=False)
for f in (60, 5, 30):
    s.frame_set(f)
    assert positions(objects, f) == expected[f], (f, 'stock packed playback differs from live')
