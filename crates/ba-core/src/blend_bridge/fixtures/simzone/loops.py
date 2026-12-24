import bpy,json
p=fixture_dir
bpy.ops.wm.read_factory_settings(use_empty=True)
s=bpy.context.scene
s.frame_end=5

def setup(name):
    m=bpy.data.meshes.new(name)
    m.from_pydata([(0,0,0),(1,0,0)],[],[])
    obj=bpy.data.objects.new(name,m)
    s.collection.objects.link(obj)
    tree=bpy.data.node_groups.new(name,'GeometryNodeTree')
    for io in ('INPUT','OUTPUT'): tree.interface.new_socket(name='Geometry',in_out=io,socket_type='NodeSocketGeometry')
    mod=obj.modifiers.new(name,'NODES')
    mod.node_group=tree
    return obj,tree,tree.nodes.new('NodeGroupInput'),tree.nodes.new('NodeGroupOutput')

def connect(tree,a,output,b,input):tree.links.new(a.outputs[output],b.inputs[input])
def pair(tree,id):
    a=tree.nodes.new('GeometryNode'+id+'Input')
    b=tree.nodes.new('GeometryNode'+id+'Output')
    a.pair_with_output(b)
    return a,b

obj,t,gi,go=setup('Loops')
a,b=pair(t,'Simulation')
ri,ro=pair(t,'Repeat')
ro.repeat_items.new('GEOMETRY','Geometry') if not ro.repeat_items else None
fi,fo=pair(t,'ForeachGeometryElement')
ri.inputs['Iterations'].default_value=2
move=t.nodes.new('GeometryNodeSetPosition')
move.inputs['Offset'].default_value=(0,0,.25)
connect(t,gi,'Geometry',a,'Geometry')
connect(t,a,'Geometry',ri,'Geometry')
connect(t,ri,'Geometry',fi,'Geometry')
connect(t,fi,'Element',move,'Geometry')
generated=fo.generation_items[0].name
connect(t,move,'Geometry',fo.inputs[-2].node,fo.inputs[-2].name)
connect(t,fo,fo.outputs[-2].identifier if False else len(fo.outputs)-2,ro,'Geometry')
connect(t,ro,'Geometry',b,'Geometry')
connect(t,b,'Geometry',go,'Geometry')

obj2,t,gi,go=setup('Mixed')
line=t.nodes.new('GeometryNodeCurvePrimitiveLine')
line.inputs['End'].default_value=(0,1,0)
cloud=t.nodes.new('GeometryNodeMeshToPoints')
cube=t.nodes.new('GeometryNodeMeshCube')
cube.inputs['Size'].default_value=(0.5,0.5,0.5)
join=t.nodes.new('GeometryNodeJoinGeometry')
inst=t.nodes.new('GeometryNodeGeometryToInstance')
a,b=pair(t,'Simulation')
real=t.nodes.new('GeometryNodeRealizeInstances')
sep=t.nodes.new('GeometryNodeSeparateComponents')
cp=t.nodes.new('GeometryNodeCurveToPoints')
cp.mode='EVALUATED'
verts=t.nodes.new('GeometryNodePointsToVertices')
cloud_verts=t.nodes.new('GeometryNodePointsToVertices')
out=t.nodes.new('GeometryNodeJoinGeometry')
connect(t,gi,'Geometry',cloud,'Mesh')
connect(t,cloud,'Points',join,'Geometry')
connect(t,line,'Curve',join,'Geometry')
connect(t,cube,'Mesh',join,'Geometry')
connect(t,join,'Geometry',inst,'Geometry')
connect(t,inst,'Instances',a,'Geometry')
connect(t,a,'Geometry',b,'Geometry')
connect(t,b,'Geometry',real,'Geometry')
connect(t,real,'Geometry',sep,'Geometry')
connect(t,sep,'Curve',cp,'Curve')
connect(t,cp,'Points',verts,'Points')
connect(t,sep,'Point Cloud',cloud_verts,'Points')
connect(t,cloud_verts,'Mesh',out,'Geometry')
connect(t,verts,'Mesh',out,'Geometry')
connect(t,sep,'Mesh',out,'Geometry')
connect(t,out,'Geometry',go,'Geometry')

animated,t,gi,go=setup('Animated')
target=bpy.data.objects.new('Animated Target',None)
s.collection.objects.link(target)
for frame in range(1,6):
    target.location.z=frame
    target.keyframe_insert(data_path='location',index=2,frame=frame)
parent=bpy.data.objects.new('Driver Parent',None)
s.collection.objects.link(parent)
parent.driver_add('location',2).driver.expression='frame * 2'
child=bpy.data.objects.new('Driver Child',None)
s.collection.objects.link(child)
child.parent=parent
child.driver_add('delta_location',2).driver.expression='frame + 1'
prefix=bpy.data.node_groups.new('Animated Prefix','GeometryNodeTree')
for io in ('INPUT','OUTPUT'):prefix.interface.new_socket(name='Geometry',in_out=io,socket_type='NodeSocketGeometry')
pi=prefix.nodes.new('NodeGroupInput')
po=prefix.nodes.new('NodeGroupOutput')
clock=prefix.nodes.new('GeometryNodeInputSceneTime')
xyz=prefix.nodes.new('ShaderNodeCombineXYZ')
offset=prefix.nodes.new('GeometryNodeSetPosition')
for a,socket,b,input in [(pi,'Geometry',offset,'Geometry'),(clock,'Frame',xyz,'Z'),(xyz,'Vector',offset,'Offset'),(offset,'Geometry',po,'Geometry')]:
    connect(prefix,a,socket,b,input)
pre=animated.modifiers.new('Animated Prefix','NODES')
pre.node_group=prefix
bpy.context.view_layer.objects.active=animated
bpy.ops.object.modifier_move_up(modifier=pre.name)
a,b=pair(t,'Simulation')
info=t.nodes.new('GeometryNodeObjectInfo')
info.inputs['Object'].default_value=target
offset=t.nodes.new('GeometryNodeSetPosition')
for src,socket,dst,input in [(gi,'Geometry',a,'Geometry'),(a,'Geometry',offset,'Geometry'),(info,'Location',offset,'Offset'),(offset,'Geometry',b,'Geometry'),(b,'Geometry',go,'Geometry')]:
    connect(t,src,socket,dst,input)

driven,dt,dgi,dgo=setup('Driven')
da,db=pair(dt,'Simulation')
di=dt.nodes.new('GeometryNodeObjectInfo')
di.inputs['Object'].default_value=child
dm=dt.nodes.new('GeometryNodeSetPosition')
for src,socket,dst,input in [(dgi,'Geometry',da,'Geometry'),(da,'Geometry',dm,'Geometry'),(di,'Location',dm,'Offset'),(dm,'Geometry',db,'Geometry'),(db,'Geometry',dgo,'Geometry')]:
    connect(dt,src,socket,dst,input)

s.frame_set(1)
bpy.ops.wm.save_as_mainfile(filepath=str(p/'loops.blend'),compress=False)
expected={}
for f in range(1,6):
    s.frame_set(f)
    if f in (1,5):
        dg=bpy.context.evaluated_depsgraph_get()
        expected[f]={o.name:[list(v.co) for v in o.evaluated_get(dg).data.vertices] for o in (obj,obj2,animated,driven)}
(p/'loops-reference.json').write_text(json.dumps(expected))
