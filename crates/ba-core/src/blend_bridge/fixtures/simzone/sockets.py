import bpy,json,math
p=fixture_dir
samples=[(2,0),(1,0),(1,0.25),(1,0.5),(1,0.75)]

def read():
    o=bpy.data.objects['State Sockets'];s=bpy.context.scene
    values={}
    for frame,sub in samples:
        s.frame_set(frame,subframe=sub)
        m=o.evaluated_get(bpy.context.evaluated_depsgraph_get()).data
        values[str(frame+sub)]=dict(positions=[list(v.co) for v in m.vertices],
            check_rgba=[list(v.color) for v in m.attributes['check_rgba'].data],
            check_int=[v.value for v in m.attributes['check_int'].data],
            check_bool=[int(v.value) for v in m.attributes['check_bool'].data])
    return values

def author():
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s=bpy.context.scene;s.frame_end=2
    m=bpy.data.meshes.new('State Sockets');m.from_pydata([(0,0,0),(1,0,0)],[(0,1)],[])
    o=bpy.data.objects.new('State Sockets',m);s.collection.objects.link(o)
    o.select_set(True);bpy.context.view_layer.objects.active=o
    t=bpy.data.node_groups.new('State Sockets','GeometryNodeTree')
    for io in ('INPUT','OUTPUT'): t.interface.new_socket(name='Geometry',in_out=io,socket_type='NodeSocketGeometry')
    n=t.nodes.new
    def wire(a,i,b,j): t.links.new(a.outputs[i],b.inputs[j])
    def xyz(x=0,y=0,z=0):
        a=n('ShaderNodeCombineXYZ')
        for k,v in zip('XYZ',(x,y,z)): a.inputs[k].default_value=v
        return a
    def offset(a,x,v,y):
        b=n('GeometryNodeSetPosition');wire(a,x,b,'Geometry');wire(v,y,b,'Offset');return b
    def store(a,key,typ,value,i):
        b=n('GeometryNodeStoreNamedAttribute');b.data_type=typ;b.inputs['Name'].default_value=key
        wire(a,'Geometry',b,'Geometry');wire(value,i,b,'Value');return b
    gi=n('NodeGroupInput');go=n('NodeGroupOutput');cl=n('GeometryNodeInputSceneTime')
    bake=n('GeometryNodeBake')
    for k,nam in [('GEOMETRY','Geometry'),('FLOAT','Amount'),('INT','Count'),('BOOLEAN','Flag'),('VECTOR','Move'),('ROTATION','Spin'),('MATRIX','Matrix'),('RGBA','Tint'),('STRING','Label'),('BUNDLE','Packed')]:
        bake.bake_items.new(k,nam)
    wire(gi,'Geometry',bake,'Geometry');wire(cl,'Frame',bake,'Amount');wire(cl,'Frame',bake,'Count')
    flag=n('ShaderNodeMath');flag.operation='GREATER_THAN';flag.inputs[1].default_value=1.5
    wire(cl,'Frame',flag,0);wire(flag,0,bake,'Flag')
    v=xyz(y=2);wire(cl,'Frame',v,'X');wire(v,0,bake,'Move')
    angle=n('ShaderNodeMath');angle.operation='MULTIPLY';angle.inputs[1].default_value=math.pi/2;wire(cl,'Frame',angle,0)
    axes=xyz();wire(angle,0,axes,'Z');spin=n('FunctionNodeEulerToRotation');wire(axes,0,spin,0);wire(spin,0,bake,'Spin')
    v=xyz();wire(cl,'Frame',v,'Y');matrix=n('FunctionNodeCombineTransform');wire(v,0,matrix,'Translation');wire(matrix,'Transform',bake,'Matrix')
    bake.inputs['Tint'].default_value=(0.125,0.25,0.875,0.375)
    bake.inputs['Label'].default_value='눈A!'
    inner=n('NodeCombineBundle');inner.bundle_items.new('FLOAT','Clock');wire(cl,'Frame',inner,'Clock')
    bundle=n('NodeCombineBundle');bundle.bundle_items.new('BUNDLE','Inner');wire(inner,'Bundle',bundle,'Inner');wire(bundle,'Bundle',bake,'Packed')
    out=n('NodeSeparateBundle');out.bundle_items.new('BUNDLE','Inner');wire(bake,'Packed',out,'Bundle')
    sub=n('NodeSeparateBundle');sub.bundle_items.new('FLOAT','Clock');wire(out,'Inner',sub,'Bundle')
    label=n('FunctionNodeStringLength');wire(bake,'Label',label,0)
    v=xyz();wire(bake,'Amount',v,'X');wire(sub,'Clock',v,'Y');wire(label,0,v,'Z')
    a=offset(bake,'Geometry',v,0);a=offset(a,'Geometry',bake,'Move')
    rotate=n('FunctionNodeRotateVector');rotate.inputs['Vector'].default_value=(1,0,0);wire(bake,'Spin',rotate,'Rotation');a=offset(a,'Geometry',rotate,0)
    dec=n('FunctionNodeSeparateTransform');wire(bake,'Matrix',dec,'Transform');a=offset(a,'Geometry',dec,'Translation')
    a=store(a,'check_rgba','FLOAT_COLOR',bake,'Tint');a=store(a,'check_int','INT',bake,'Count');a=store(a,'check_bool','BOOLEAN',bake,'Flag')
    wire(a,'Geometry',go,'Geometry')
    mod=o.modifiers.new('GN','NODES');mod.node_group=t;mod.bake_target='PACKED'
    s.frame_set(1);row=mod.bakes[0];row.bake_mode='ANIMATION'
    bpy.ops.wm.save_as_mainfile(filepath=str(p/'sockets-live.blend'),compress=False)
    assert 'FINISHED' in bpy.ops.object.geometry_node_bake_single(session_uid=o.session_uid,modifier_name=mod.name,bake_id=row.bake_id)
    bpy.ops.wm.save_as_mainfile(filepath=str(p/'sockets-blender.blend'),compress=False)
    measured=read()
    assert measured['1.5']['check_int']==[2,2] and measured['1.5']['check_bool']==[1,1],measured
    assert abs(measured['1.5']['positions'][0][1]-(5+math.sqrt(0.5)))<1e-5,measured
    (p/'sockets-reference.json').write_text(json.dumps(measured))

author()
