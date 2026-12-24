import bpy, json, pathlib
root=pathlib.Path(__file__).parent
out={}
for case in ('path','simple','guide','boid_goal'):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s=bpy.context.scene
    s.frame_end=60
    s.use_gravity=False
    bpy.ops.mesh.primitive_plane_add(size=1,location=(0,0,1))
    ob=bpy.context.object
    ob.name='Emitter'
    ps=ob.modifiers.new('Particles','PARTICLE_SYSTEM').particle_system
    p=ps.settings
    p.count=8
    p.frame_end=6
    p.lifetime=100
    if case=='path':
        p.render_type='PATH'
        p.display_step=3
        p.render_step=3
        p.path_end=.8
        ps.point_cache.frame_end=60
        with bpy.context.temp_override(point_cache=ps.point_cache):
            assert 'FINISHED' in bpy.ops.ptcache.bake(bake=True)
    if case=='simple':
        bpy.ops.mesh.primitive_cube_add(size=.2,location=(0,0,-8))
        cube=bpy.context.object
        cube.name='Proto'
        p.render_type='OBJECT'
        p.instance_object=cube
        p.child_type='SIMPLE'
        p.child_percent=p.rendered_child_count=2
        p.child_radius=.3
        p.child_roundness=.7
        p.child_size=.5
    if case=='guide':
        curve=bpy.data.curves.new('Guide path','CURVE')
        curve.dimensions='3D'
        curve.use_path=True
        sp=curve.splines.new('POLY')
        sp.points.add(1)
        sp.points[0].co=(0,0,1,1)
        sp.points[1].co=(2,0,1,1)
        guide=bpy.data.objects.new('Guide',curve)
        s.collection.objects.link(guide)
        bpy.context.view_layer.objects.active=guide
        with bpy.context.temp_override(object=guide):
            bpy.ops.object.forcefield_toggle()
        guide.field.type='GUIDE'
    if case=='boid_goal':
        p.physics_type='BOIDS'
        st=p.boids.states[0]
        with bpy.context.temp_override(object=ob, particle_system=ps, particle_settings=p):
            bpy.ops.boid.rule_add(type='GOAL')
            i=next(i for i,r in enumerate(st.rules) if r.type=='GOAL')
            for k in range(i,0,-1):
                st.active_boid_rule_index=k
                bpy.ops.boid.rule_move_up()
        goal=next(r for r in st.rules if r.type=='GOAL')
        goal.use_predict=False
        bpy.ops.object.effector_add(type='BOID',location=(3,1,1))
        bpy.context.object.field.strength=-1
    s.frame_set(1)
    bpy.ops.wm.save_as_mainfile(filepath=str(root/('paths-'+case+'.blend')))
    out[case]={}
    for frame in range(1,61):
        s.frame_set(frame)
        if frame not in (10,30,60): continue
        dg=bpy.context.evaluated_depsgraph_get()
        eo=ob.evaluated_get(dg)
        eps=eo.particle_systems[0]
        if case=='path':
            out[case][frame]=[[list(eps.co_hair(eo,particle_no=i,step=k)) for k in range(9)] for i in range(len(eps.particles))]
        elif case=='simple':
            out[case][frame]=[[i.persistent_id[0],list(i.matrix_world.translation)] for i in dg.object_instances if i.is_instance and i.parent and i.parent.original==ob]
        else:
            out[case][frame]=[list(pa.location) for pa in eps.particles]
(root/'stock-paths.json').write_text(json.dumps(out))
