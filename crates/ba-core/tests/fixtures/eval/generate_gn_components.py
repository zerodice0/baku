import bpy
import json
import math
import sys

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
scene.frame_set(1)


def object_with_group(name, data=None):
    if data is None:
        data = bpy.data.meshes.new(name)
    obj = bpy.data.objects.new(name, data)
    scene.collection.objects.link(obj)
    group = bpy.data.node_groups.new(name, 'GeometryNodeTree')
    for direction in ('INPUT', 'OUTPUT'):
        group.interface.new_socket('Geometry', in_out=direction, socket_type='NodeSocketGeometry')
    obj.modifiers.new('Geometry', 'NODES').node_group = group
    return obj, group.nodes.new('NodeGroupInput'), group.nodes.new('NodeGroupOutput'), group


def link(a, source, b, target):
    a.id_data.links.new(a.outputs[source], b.inputs[target])


for name, mode, rule, separate in (
    ('fill_hole', 'Triangles', 'Even-Odd', False),
    ('fill_hole_ngons', 'N-gons', 'Even-Odd', False),
    ('fill_union', 'Triangles', 'Non-Zero', False),
    ('fill_groups', 'Triangles', 'Even-Odd', True),
):
    _, _, out, group = object_with_group(name)
    contours = []
    for radius in (2, 1):
        circle = group.nodes.new('GeometryNodeCurvePrimitiveCircle')
        circle.inputs['Radius'].default_value = radius
        circle.inputs['Resolution'].default_value = 4
        contours.append(circle)
    join = group.nodes.new('GeometryNodeJoinGeometry')
    for circle in contours:
        link(circle, 0, join, 0)
    fill = group.nodes.new('GeometryNodeFillCurve')
    fill.inputs['Mode'].default_value = mode
    fill.inputs['Fill Rule'].default_value = rule
    if separate:
        link(group.nodes.new('GeometryNodeInputIndex'), 0, fill, 'Group ID')
    link(join, 0, fill, 'Curve')
    link(fill, 0, out, 0)

surface = bpy.data.meshes.new('Surface')
surface.from_pydata([(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)], [], [(0, 1, 2, 3)])
uv = surface.uv_layers.new(name='BaseUV')
for item, value in zip(uv.uv, [(0, 0), (1, 0), (1, 1), (0, 1)]):
    item.vector = value
surf, inp, out, group = object_with_group('surface_split', surface)
surf.add_rest_position_attribute = True
tr = group.nodes.new('GeometryNodeTriangulate')
move = group.nodes.new('GeometryNodeTransform')
move.inputs['Rotation'].default_value = (math.pi/2, 0, 0)
move.inputs['Translation'].default_value = (0, 0, 2)
link(inp, 0, tr, 'Mesh')
link(tr, 0, move, 'Geometry')
link(move, 0, out, 0)

hair = bpy.data.hair_curves.new('NativeControls')
hair.add_curves([2, 2])
hair.surface = surf
hair.surface_uv_map = 'BaseUV'
for item, p in zip(hair.attributes['position'].data,
                   [(0.2, 0.3, 0), (0.2, 0.3, 1), (0.8, 0.3, 0), (0.8, 0.3, 0.5)]):
    item.vector = p
attach = hair.attributes.new('surface_uv_coordinate', 'FLOAT2', 'CURVE')
attach.data[0].vector = (0.2, 0.3)
attach.data[1].vector = (0.8, 0.3)
for name, domain, values in [('test_point', 'POINT', [1, 2, 3, 4]), ('test_curve', 'CURVE', [5, 6])]:
    attr = hair.attributes.new(name, 'FLOAT', domain)
    for item, value in zip(attr.data, values):
        item.value = value
mat = bpy.data.materials.new('StrandAttributes')
mat.use_nodes = True
nodes = mat.node_tree.nodes
shader = nodes.get('Principled BSDF')
for attribute, socket in [('test_point', 'Roughness'), ('test_curve', 'Metallic')]:
    attr = nodes.new('ShaderNodeAttribute')
    attr.attribute_name = attribute
    mat.node_tree.links.new(attr.outputs['Fac'], shader.inputs[socket])
tex = nodes.new('ShaderNodeTexCoord')
checker = nodes.new('ShaderNodeTexChecker')
mat.node_tree.links.new(tex.outputs['UV'], checker.inputs['Vector'])
mat.node_tree.links.new(checker.outputs['Color'], shader.inputs['Base Color'])
hair.materials.append(mat)
obj, inp, out, group = object_with_group('deformed_native', hair)
deform = group.nodes.new('GeometryNodeDeformCurvesOnSurface')
radius = group.nodes.new('GeometryNodeSetCurveRadius')
radius.inputs['Radius'].default_value = 0.15
link(inp, 0, deform, 'Curves')
link(deform, 0, radius, 'Curve')
link(radius, 0, out, 0)

for name in ['strand_instances', 'volume_instances']:
    _, _, out, group = object_with_group(name)
    pts = group.nodes.new('GeometryNodeMeshLine')
    pts.inputs['Count'].default_value = 2
    pts.inputs['Offset'].default_value = (3, 0, 0)
    if name == 'strand_instances':
        item = group.nodes.new('GeometryNodeObjectInfo')
        item.inputs['Object'].default_value = obj
        output = 'Geometry'
    else:
        item = group.nodes.new('GeometryNodeVolumeCube')
        item.inputs['Density'].default_value = 0.8
        output = 0
    instances = group.nodes.new('GeometryNodeInstanceOnPoints')
    link(pts, 0, instances, 'Points')
    link(item, output, instances, 'Instance')
    link(instances, 0, out, 0)

for name in ['volume_only', 'volume_with_mesh']:
    _, _, out, group = object_with_group(name)
    volume = group.nodes.new('GeometryNodeVolumeCube')
    volume.inputs['Density'].default_value = 0.6
    for axis in 'XYZ':
        volume.inputs['Resolution ' + axis].default_value = 4
    if name == 'volume_only':
        link(volume, 0, out, 0)
    else:
        cube = group.nodes.new('GeometryNodeMeshCube')
        join = group.nodes.new('GeometryNodeJoinGeometry')
        link(volume, 0, join, 0)
        link(cube, 'Mesh', join, 0)
        link(join, 0, out, 0)

blend_path, oracle_path, vdb_path = sys.argv[sys.argv.index('--')+1:]
archive = bpy.data.volumes.new('Archive')
archive.filepath = vdb_path
archive_mat = bpy.data.materials.new('ArchiveVolume')
archive_mat.use_nodes = True
archive_nodes = archive_mat.node_tree.nodes
vol_shader = archive_nodes.new('ShaderNodeVolumePrincipled')
vol_shader.inputs['Emission Strength'].default_value = 0.4
archive_mat.node_tree.links.new(vol_shader.outputs['Volume'], archive_nodes.get('Material Output').inputs['Volume'])
archive.materials.append(archive_mat)
archive_obj = bpy.data.objects.new('imported_openvdb', archive)
scene.collection.objects.link(archive_obj)
archive_obj.location = (4, 2, 0)
only = bpy.data.objects['volume_only']
only.location = (-2.2, 2, 0)
only_tree = only.modifiers[0].node_group
material = only_tree.nodes.new('GeometryNodeSetMaterial')
material.inputs['Material'].default_value = archive_mat
cube = next(n for n in only_tree.nodes if n.bl_idname == 'GeometryNodeVolumeCube')
output = next(n for n in only_tree.nodes if n.bl_idname == 'NodeGroupOutput')
link(cube, 0, material, 'Geometry')
link(material, 0, output, 0)
_, _, out, group = object_with_group('archive_grid_probe')
obj_info = group.nodes.new('GeometryNodeObjectInfo')
obj_info.inputs['Object'].default_value = archive_obj
get_grid = group.nodes.new('GeometryNodeGetNamedGrid')
get_grid.inputs['Name'].default_value = 'density'
get_grid.name = 'Read archived density'
to_mesh = group.nodes.new('GeometryNodeGridToMesh')
link(obj_info, 'Geometry', get_grid, 'Volume')
link(get_grid, 'Grid', to_mesh, 'Grid')
link(to_mesh, 'Mesh', out, 0)

camera = bpy.data.objects.new('Camera', bpy.data.cameras.new('Camera'))
scene.collection.objects.link(camera)
camera.location = (1.5, 0.0, 9.0)
camera.data.type = 'ORTHO'
camera.data.ortho_scale = 9
scene.camera = camera
scene.render.engine = 'CYCLES'
scene.cycles.samples = 8
scene.cycles.use_denoising = False
scene.render.film_transparent = True
scene.render.image_settings.color_mode = 'RGBA'
scene.render.resolution_x = scene.render.resolution_y = 96
scene.render.resolution_percentage = 100
bpy.ops.file.pack_all()
bpy.ops.wm.save_as_mainfile(filepath=blend_path, compress=True)
deps = bpy.context.evaluated_depsgraph_get()
oracle = {'version': bpy.app.version_string, 'build': bpy.app.build_hash.decode()}
for item in scene.objects:
    evaluated = item.evaluated_get(deps)
    if item.type == 'VOLUME' or item.type == 'CAMERA':
        continue
    if item.type == 'CURVES':
        attrs = evaluated.data.attributes
        oracle[item.name] = {'position': [list(p.vector) for p in attrs['position'].data],
                             'radius': [p.value for p in attrs['radius'].data]}
        continue
    mesh = evaluated.to_mesh()
    if mesh is None:
        continue
    oracle[item.name] = {'verts': len(mesh.vertices), 'faces': len(mesh.polygons),
                         'area': sum(p.area for p in mesh.polygons),
                         'positions': [list(v.co) for v in mesh.vertices]}
    evaluated.to_mesh_clear()
with open(oracle_path, 'w') as f:
    json.dump(oracle, f, indent=2)
