import bpy
p=fixture_dir
bpy.ops.wm.read_factory_settings(use_empty=True)
s=bpy.context.scene
s.frame_end=6
m=bpy.data.meshes.new('Still'); m.from_pydata([(0,0,0),(1,0,0)],[],[])
o=bpy.data.objects.new('Still',m); s.collection.objects.link(o)
t=bpy.data.node_groups.new('Still','GeometryNodeTree')
for io in ('INPUT','OUTPUT'):t.interface.new_socket(name='Geometry',in_out=io,socket_type='NodeSocketGeometry')
gi=t.nodes.new('NodeGroupInput'); go=t.nodes.new('NodeGroupOutput')
clock=t.nodes.new('GeometryNodeInputSceneTime'); xyz=t.nodes.new('ShaderNodeCombineXYZ')
pack=t.nodes.new('NodeCombineBundle'); unpack=t.nodes.new('NodeSeparateBundle')
for n in (pack,unpack):n.bundle_items.new('GEOMETRY','Source')
combine=t.nodes.new('FunctionNodeCombineTransform')
separate=t.nodes.new('FunctionNodeSeparateTransform')
bake=t.nodes.new('GeometryNodeBake')
for typ,name in [('BUNDLE','Bundle'),('MATRIX','Matrix'),('RGBA','Tint'),('STRING','Label')]:bake.bake_items.new(typ,name)
bake.inputs['Tint'].default_value=(0.125,0.25,0.875,0.375)
bake.inputs['Label'].default_value='still bake'
transform=t.nodes.new('GeometryNodeSetPosition')
for a,x,b,y in [(gi,'Geometry',pack,'Source'),(pack,'Bundle',bake,'Bundle'),(clock,'Frame',xyz,'Z'),(xyz,'Vector',combine,'Translation'),(combine,'Transform',bake,'Matrix'),(bake,'Bundle',unpack,'Bundle'),(bake,'Matrix',separate,'Transform'),(unpack,'Source',transform,'Geometry'),(separate,'Translation',transform,'Offset'),(transform,'Geometry',go,'Geometry')]:t.links.new(a.outputs[x],b.inputs[y])
mod=o.modifiers.new('GN','NODES'); mod.node_group=t
s.frame_set(3)
assert mod.bakes[0].bake_mode == 'STILL'
bpy.ops.wm.save_as_mainfile(filepath=str(p/'still.blend'),compress=False)
