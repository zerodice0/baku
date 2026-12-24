import bpy, json, pathlib, math
root=pathlib.Path(__file__).parent
field_cases=('wind_noise','turbulence','falloff','surface','points','texture','self')
out={}
for case in field_cases:
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s=bpy.context.scene
    s.use_gravity=False
    bpy.ops.mesh.primitive_plane_add(size=2,location=(0,0,1))
    ob=bpy.context.object
    ob.name='Emitter'
    p=ob.modifiers.new('Particles','PARTICLE_SYSTEM').particle_system.settings
    p.count=16
    p.frame_end=7
    p.lifetime=100
    p.normal_factor=0.1
    if case=='self':
        p.use_self_effect=True
        p.force_field_1.type='FORCE'
        p.force_field_1.strength=.032
        p.effector_amount=5
    elif case in ('surface','points'):
        bpy.ops.mesh.primitive_plane_add(size=3,location=(0,0,0.3))
        bpy.ops.object.forcefield_toggle()
        field=bpy.context.object.field
        field.type='FORCE'
        field.shape='SURFACE' if case=='surface' else 'POINTS'
        field.strength=0.13
    else:
        mode={'wind_noise':'WIND','turbulence':'TURBULENCE','falloff':'FORCE','texture':'TEXTURE'}[case]
        bpy.ops.object.effector_add(type=mode,location=(0.2,0.1,0.3),rotation=(0,math.pi/3,0))
        field=bpy.context.object.field
        field.strength=0.4
        if case=='wind_noise':
            field.seed=55
            field.noise=0.5
            field.flow=0.3
        elif case=='turbulence':
            field.size=1.2
            field.flow=0.1
            p.effector_weights.turbulence=0.6
        elif case=='falloff':
            field.shape='LINE'
            field.falloff_type='TUBE'
            field.falloff_power=1.4
            field.distance_min=0.2
            field.use_min_distance=True
            field.radial_falloff=0.8
        elif case=='texture':
            field.texture=bpy.data.textures.new('Ramp',type='BLEND')
            field.texture_mode='GRADIENT'
    s.frame_set(1)
    bpy.ops.wm.save_as_mainfile(filepath=str(root/('field-'+case+'.blend')))
    out[case]={}
    for frame in range(1,61):
        s.frame_set(frame)
        if frame in (10,30,60):
            ps=ob.evaluated_get(bpy.context.evaluated_depsgraph_get()).particle_systems[0]
            out[case][frame]=[list(p.location) for p in ps.particles]
(root/'stock-fields.json').write_text(json.dumps(out))
