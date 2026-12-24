import bpy, json
p=fixture_dir
bpy.ops.wm.read_factory_settings(use_empty=True)
s=bpy.context.scene
s.frame_start=1;s.frame_end=3
D=bpy.data

def setup(name, points=((0,0,0),(1,0,0)), edges=()):
    m=D.meshes.new(name);m.from_pydata(points,edges,[])
    o=D.objects.new(name,m);s.collection.objects.link(o)
    t=D.node_groups.new(name,'GeometryNodeTree')
    for io in ('INPUT','OUTPUT'):t.interface.new_socket(name='Geometry',in_out=io,socket_type='NodeSocketGeometry')
    mod=o.modifiers.new('Geometry','NODES');mod.node_group=t
    return o, t, t.nodes.new('NodeGroupInput'), t.nodes.new('NodeGroupOutput')

def node(t, name):return t.nodes.new(name)
def wire(t,a,x,b,y): t.links.new(a.outputs[x],b.inputs[y])
def join(t,*items):
    j=node(t,'GeometryNodeJoinGeometry')
    for a,x in items:wire(t,a,x,j,'Geometry')
    return j,'Geometry'
def bake(t,a,x):
    b=node(t,'GeometryNodeBake')
    if not b.bake_items:b.bake_items.new('GEOMETRY','Geometry')
    wire(t,a,x,b,'Geometry');return b,'Geometry'
def attr(t,a,x,name,typ='FLOAT',domain='POINT',value=None):
    n=node(t,'GeometryNodeStoreNamedAttribute'); n.data_type=typ;n.domain=domain;n.inputs['Name'].default_value=name
    if value is not None:n.inputs['Value'].default_value=value
    wire(t,a,x,n,'Geometry');return n,'Geometry'
def math(t,op,a,x,b):
    n=node(t,'ShaderNodeMath');n.operation=op;n.inputs[1].default_value=b;wire(t,a,x,n,0);return n,0
def moved(t,a,x,amount):
    n=node(t,'GeometryNodeSetPosition');wire(t,a,x,n,'Geometry')
    if isinstance(amount,tuple):n.inputs['Offset'].default_value=amount
    else:wire(t,amount,'Vector',n,'Offset')
    return n,'Geometry'
def time_z(t):
    n=node(t,'GeometryNodeInputSceneTime');v=node(t,'ShaderNodeCombineXYZ');wire(t,n,'Frame',v,'Z');return v

def meshify(t,a,x):
    cp=node(t,'GeometryNodeCurveToPoints');cp.mode='EVALUATED'
    wire(t,a,x,cp,'Curve');verts=node(t,'GeometryNodePointsToVertices');wire(t,cp,'Points',verts,'Points')
    return verts,'Mesh'
def foreach(t,a,x,domain):
    fi=node(t,'GeometryNodeForeachGeometryElementInput');fo=node(t,'GeometryNodeForeachGeometryElementOutput')
    fi.pair_with_output(fo);fo.domain=domain;wire(t,a,x,fi,'Geometry')
    fo.main_items.new('FLOAT','ElementIndex'); wire(t,fi,'Index',fo,'ElementIndex')
    generation=fo.generation_items[0].name
    wire(t,fi,'Element',fo,generation)
    item=fo.generation_items.new('FLOAT','GeneratedIndex');item.domain=domain
    value,vx=math(t,'ADD',fi,'Index',5);wire(t,value,vx,fo,'GeneratedIndex')
    return fi,fo,generation

def realize(t,a,x,all=True):
    r=node(t,'GeometryNodeRealizeInstances');r.inputs['Realize All'].default_value=all;wire(t,a,x,r,'Geometry');return r,'Geometry'

color,t,gi,go=setup('RGBA')
clock=node(t,'GeometryNodeInputSceneTime');idx=node(t,'GeometryNodeInputIndex')
a,ax=math(t,'MULTIPLY',clock,'Frame',.2);b,bx=math(t,'MULTIPLY',idx,'Index',.25)
c,cx=math(t,'ADD',a,ax,0);wire(t,b,bx,c,1)
ramp=node(t,'ShaderNodeValToRGB');wire(t,c,cx,ramp,'Fac')
ramp.color_ramp.elements[0].color=(1,.1,0,.125);ramp.color_ramp.elements[1].color=(0,.3,.8,.875)
cb,cx=bake(t,gi,'Geometry');cb.bake_items.new('RGBA','Color');wire(t,ramp,'Color',cb,'Color')
st,sx=attr(t,cb,cx,'check_rgba','FLOAT_COLOR');wire(t,cb,'Color',st,'Value');wire(t,st,sx,go,'Geometry')

splines,t,gi,go=setup('Splines',[(0,0,0),(1,2,0),(2,-1,0),(3,0,0)],[(0,1),(1,2),(2,3)])
bez=node(t,'GeometryNodeCurvePrimitiveBezierSegment');bez.inputs['Resolution'].default_value=5
bez.inputs['Start'].default_value=(0,0,0);bez.inputs['Start Handle'].default_value=(.4,1,0)
bez.inputs['End'].default_value=(2,0,0);bez.inputs['End Handle'].default_value=(1.5,1,0)
mtc=node(t,'GeometryNodeMeshToCurve');wire(t,gi,'Geometry',mtc,'Mesh')
cat=node(t,'GeometryNodeCurveSplineType');cat.spline_type='CATMULL_ROM';wire(t,mtc,'Curve',cat,'Curve')
nurbs=node(t,'GeometryNodeCurveSplineType');nurbs.spline_type='NURBS';wire(t,mtc,'Curve',nurbs,'Curve')
cat,catx=moved(t,cat,'Curve',(0,3,0));nurbs,nurbsx=moved(t,nurbs,'Curve',(0,7,0))
j,jx=join(t,(bez,'Curve'),(cat,catx),(nurbs,nurbsx));offset,ox=moved(t,j,jx,time_z(t));sb,sx=bake(t,offset,ox)
a,x=meshify(t,sb,sx);wire(t,a,x,go,'Geometry')

curves,t,gi,go=setup('For Each Curve')
first=node(t,'GeometryNodeCurvePrimitiveLine');first.inputs['End'].default_value=(1,0,0)
second=node(t,'GeometryNodeCurvePrimitiveLine');second.inputs['Start'].default_value=(0,2,0);second.inputs['End'].default_value=(2,2,0)
j,jx=join(t,(first,'Curve'),(second,'Curve'))
fi,fo,g=foreach(t,j,jx,'CURVE')
main,mx=meshify(t,fo,'Geometry');check,cx=attr(t,main,mx,'main_index');wire(t,fo,'ElementIndex',check,'Value')
generated,gx=meshify(t,fo,g);generated,gx=moved(t,generated,gx,(0,0,3))
generated,gx=attr(t,generated,gx,'generation');wire(t,fo,'GeneratedIndex',generated,'Value')
j,jx=join(t,(check,cx),(generated,gx));wire(t,j,jx,go,'Geometry')

instances,t,gi,go=setup('For Each Instance')
a,ax=moved(t,gi,'Geometry',(0,6,0));inst=node(t,'GeometryNodeGeometryToInstance');wire(t,gi,'Geometry',inst,'Geometry');wire(t,a,ax,inst,'Geometry')
fi,fo,g=foreach(t,inst,'Instances','INSTANCE')
primary,px=realize(t,fo,'Geometry');check,cx=attr(t,primary,px,'main_index');wire(t,fo,'ElementIndex',check,'Value')
second,sx=realize(t,fo,g);second,sx=moved(t,second,sx,(0,0,5))
second,sx=attr(t,second,sx,'generation');wire(t,fo,'GeneratedIndex',second,'Value')
j,jx=join(t,(check,cx),(second,sx));wire(t,j,jx,go,'Geometry')

nested,t,gi,go=setup('Nested Select')
leaf,lx=attr(t,gi,'Geometry','id','INT',value=99)
leaf,lx=attr(t,leaf,lx,'own',value=7)
inner=node(t,'GeometryNodeGeometryToInstance');wire(t,leaf,lx,inner,'Geometry')
inner,ix=attr(t,inner,'Instances','level',domain='INSTANCE',value=11)
inner,ix=attr(t,inner,ix,'id','INT',domain='INSTANCE',value=31)
second,sx=moved(t,gi,'Geometry',(0,2,0))
j,jx=join(t,(inner,ix),(second,sx))
outer=node(t,'GeometryNodeGeometryToInstance');wire(t,j,jx,outer,'Geometry');m,mx=moved(t,j,jx,(0,0,9));wire(t,m,mx,outer,'Geometry')
outer,ox=attr(t,outer,'Instances','level',domain='INSTANCE',value=20)
outer,ox=attr(t,outer,ox,'outer',domain='INSTANCE',value=13)
outer,ox=attr(t,outer,ox,'id','INT',domain='INSTANCE',value=42)
idx=node(t,'GeometryNodeInputIndex');sel,ss=math(t,'LESS_THAN',idx,'Index',.5)
plus,ps=math(t,'ADD',idx,'Index',1)
r,rx=realize(t,outer,ox,False);wire(t,sel,ss,r,'Selection');wire(t,plus,ps,r,'Depth')
separate=node(t,'GeometryNodeSeparateComponents');wire(t,r,rx,separate,'Geometry')
res,rs=realize(t,separate,'Instances');res,rs=moved(t,res,rs,(0,10,0))
j,jx=join(t,(separate,'Mesh'),(res,rs));wire(t,j,jx,go,'Geometry')

layers,t,gi,go=setup('For Each Layer')
ink=D.grease_pencils.new('Layers');ink_ob=D.objects.new('Layer source',ink);s.collection.objects.link(ink_ob)
for i in range(2):
    layer=ink.layers.new(f'Layer {i}',set_active=True);layer.translation=(0,i*4.,0);layer.opacity=.4+i*.3
    drawing=layer.frames.new(1).drawing;drawing.add_strokes([2]);stroke=drawing.strokes[0]
    for j,point in enumerate(stroke.points):point.position=(j,0,0);point.radius=.12
inf=node(t,'GeometryNodeObjectInfo');inf.inputs['Object'].default_value=ink_ob
fi,fo,g=foreach(t,inf,'Geometry','LAYER')
stored,sx=attr(t,fo,'Geometry','main_index',domain='LAYER');wire(t,fo,'ElementIndex',stored,'Value')
ch,cx=bake(t,stored,sx)
a=node(t,'GeometryNodeGreasePencilToCurves');a.inputs['Layers as Instances'].default_value=False;wire(t,ch,cx,a,'Grease Pencil');a,ax=meshify(t,a,'Curves')
b=node(t,'GeometryNodeGreasePencilToCurves');b.inputs['Layers as Instances'].default_value=False;wire(t,fo,g,b,'Grease Pencil');b,bx=meshify(t,b,'Curves');b,bx=moved(t,b,bx,(0,0,2))
b,bx=attr(t,b,bx,'generation');wire(t,fo,'GeneratedIndex',b,'Value')
j,jx=join(t,(a,ax),(b,bx));wire(t,j,jx,go,'Geometry')

volume,t,gi,go=setup('VDB')
vol=D.volumes.new('Input VDB');vol_ob=D.objects.new('VDB source',vol);s.collection.objects.link(vol_ob)
vol.filepath='//cube.vdb'
inf=node(t,'GeometryNodeObjectInfo');inf.inputs['Object'].default_value=vol_ob
j,jx=join(t,(gi,'Geometry'),(inf,'Geometry')); vb,vx=bake(t,j,jx)
sep=node(t,'GeometryNodeSeparateComponents');wire(t,vb,vx,sep,'Geometry');wire(t,sep,'Mesh',go,'Geometry')

objects=[color,splines,curves,instances,nested,layers,volume]

def record(o):
    dg=bpy.context.evaluated_depsgraph_get(); mesh=o.evaluated_get(dg).data
    positions=[list(v.co) for v in mesh.vertices]
    out={'positions':positions}
    for name in ('check_rgba','main_index','generation','id','own','level','outer','opacity'):
        if (a:=mesh.attributes.get(name)) is not None:
            out[name]=[list(v.color) if name=='check_rgba' else v.value for v in a.data]
    return out

s.frame_set(1)
bpy.ops.wm.save_as_mainfile(filepath=str(p/'extended-live.blend'),compress=False,relative_remap=False)
for o in (color,splines,layers,volume):
    bpy.context.view_layer.objects.active=o;o.select_set(True)
    m=o.modifiers[0]; m.bake_target='PACKED'; row=m.bakes[0];row.bake_mode='STILL'
    assert 'FINISHED' in bpy.ops.object.geometry_node_bake_single(session_uid=o.session_uid,modifier_name=m.name,bake_id=row.bake_id),(o.name,m.name,row.bake_id)
bpy.ops.wm.save_as_mainfile(filepath=str(p/'extended-blender.blend'),compress=False)
expected={}
for f in [3,1,2]:
    s.frame_set(f);expected[f]={o.name:record(o) for o in objects}
(p/'extended-reference.json').write_text(json.dumps(expected))
