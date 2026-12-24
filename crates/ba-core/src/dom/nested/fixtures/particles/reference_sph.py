import bpy, json, pathlib
root=pathlib.Path(__file__).parent
out={}
for case in ('DDR','CLASSICAL','SPRINGS'):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s=bpy.context.scene
    s.use_gravity=False
    bpy.ops.mesh.primitive_plane_add(size=0.8)
    ob=bpy.context.object
    ob.name='Emitter'
    p=ob.modifiers.new('Particles','PARTICLE_SYSTEM').particle_system.settings
    p.count=16
    p.frame_end=6
    p.lifetime=100
    p.physics_type='FLUID'
    p.normal_factor=0.08
    p.particle_size=0.08
    f=p.fluid
    f.solver='CLASSICAL' if case=='CLASSICAL' else 'DDR'
    f.fluid_radius=0.4
    f.use_factor_radius=False
    f.use_factor_density=False
    f.rest_density=1.0 if case!='CLASSICAL' else 50.0
    f.stiffness=0.5
    if case=='SPRINGS':
        f.use_viscoelastic_springs=True
        f.use_initial_rest_length=True
        f.spring_force=0.5
        f.spring_frames=10
    s.frame_set(1)
    bpy.ops.wm.save_as_mainfile(filepath=str(root/('sph-'+case+'.blend')))
    out[case]={}
    for frame in range(1,61):
        s.frame_set(frame)
        if frame in (10,30,60):
            ps=ob.evaluated_get(bpy.context.evaluated_depsgraph_get()).particle_systems[0]
            out[case][frame]=[list(p.location) for p in ps.particles]
(root/'stock-sph.json').write_text(json.dumps(out))
