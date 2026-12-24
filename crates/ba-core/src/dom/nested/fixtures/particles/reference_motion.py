import bpy, json, pathlib
root=pathlib.Path(__file__).parent
bpy.ops.wm.read_factory_settings(use_empty=True)
s=bpy.context.scene

def plane(name,location,size):
    bpy.ops.mesh.primitive_plane_add(size=size,location=location)
    ob=bpy.context.object
    ob.name=name
    return ob

def keyframe(id,prop,first,last):
    setattr(id,prop,first)
    id.keyframe_insert(prop,frame=1)
    setattr(id,prop,last)
    id.keyframe_insert(prop,frame=60)

def moving_shape(ob,height):
    ob.shape_key_add(name='Basis', from_mix=False)
    shape=ob.shape_key_add(name='Lift',from_mix=False)
    for pt in shape.data:
        pt.co.z += height
    keyframe(shape,'value',0.,1.)

out={}
for case in ('moving_emitter','deforming_emitter','moving_floor','deforming_floor'):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s=bpy.context.scene
    ob=plane('Emitter',(0,0,1.5),2)
    p=ob.modifiers.new('Particles','PARTICLE_SYSTEM').particle_system.settings
    p.count=24
    p.frame_end=20
    p.lifetime=100
    p.subframes=1
    p.normal_factor=0.1
    floor=plane('Floor',(0,0,0),20)
    floor.modifiers.new('Collision','COLLISION')
    floor.collision.damping_factor=0.2
    if case=='moving_emitter': keyframe(ob,'location',(0,0,1.5),(1,0,2.))
    if case=='deforming_emitter': moving_shape(ob,1.)
    if case=='moving_floor': keyframe(floor,'location',(0,0,0),(0,0,0.4))
    if case=='deforming_floor': moving_shape(floor,0.4)
    s.frame_set(1)
    bpy.ops.wm.save_as_mainfile(filepath=str(root/(case+'.blend')))
    out[case]={}
    for frame in range(1,61):
        s.frame_set(frame)
        if frame in (10,30,60):
            ps=ob.evaluated_get(bpy.context.evaluated_depsgraph_get()).particle_systems[0]
            out[case][frame]=[[list(p.location),p.alive_state] for p in ps.particles]
(root/'stock-motion.json').write_text(json.dumps(out))
