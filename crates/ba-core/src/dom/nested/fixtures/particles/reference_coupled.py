import bpy, json, math, pathlib
root=pathlib.Path(__file__).parent
out={}

def emitter(name, at, size=.8, rotation=(0,0,0), count=8):
    bpy.ops.mesh.primitive_plane_add(size=size,location=at,rotation=rotation)
    ob=bpy.context.object
    ob.name=name
    ps=ob.modifiers.new('Particles','PARTICLE_SYSTEM').particle_system
    p=ps.settings
    p.count=count
    p.frame_end=6
    p.lifetime=100
    ps.point_cache.frame_end=60
    return ob,ps,p

def target(ob,ps,other,mode='NEUTRAL'):
    with bpy.context.temp_override(object=ob,particle_system=ps):
        assert 'FINISHED' in bpy.ops.particle.new_target()
    t=ps.targets[-1]
    t.object=other
    t.system=1
    t.alliance=mode

def rule(ob,ps,p,type):
    with bpy.context.temp_override(object=ob,particle_system=ps,particle_settings=p):
        st=p.boids.states[0]
        assert 'FINISHED' in bpy.ops.boid.rule_add(type=type)
        i=next(i for i,r in enumerate(st.rules) if r.type==type)
        for k in range(i,0,-1):
            st.active_boid_rule_index=k
            assert 'FINISHED' in bpy.ops.boid.rule_move_up()
        return st.rules[0]

def collision(z):
    bpy.ops.mesh.primitive_plane_add(size=20,location=(0,0,z))
    ob=bpy.context.object
    ob.name='Floor'
    ob.modifiers.new('Collision','COLLISION')
    return ob

cases=('field_peers','DDR_peers','CLASSICAL_peers','CLASSICAL_directional','hair_contact','landing','climbing','fight','SIMPLE_paths','INTERPOLATED_paths')
for case in cases:
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s=bpy.context.scene
    s.frame_end=60
    s.use_gravity=case in ('hair_contact','landing')
    surface=case=='climbing'
    horizontal=case in ('hair_contact','fight','climbing')
    z=1 if case!='landing' else 1.5
    ob,ps,p=emitter('Emitter',(0.4 if surface else 0,0,z),.2 if horizontal else .8,(0,-math.pi/2 if surface else math.pi/2 if horizontal else 0,0),4 if case=='hair_contact' else 1 if case=='fight' else 8)
    objects=[ob]
    if case in ('field_peers','DDR_peers','CLASSICAL_peers','CLASSICAL_directional','fight'):
        b,bs,bp=emitter('Peer',(0.3 if case!='fight' else .5,0,z),.3 if case!='fight' else .2,(0,-math.pi/2 if case=='fight' else 0,0),1 if case=='fight' else 8)
        objects.append(b)
        bs.seed=17
    if case=='field_peers':
        for settings,sign in ((p,1),(bp,-1)):
            settings.force_field_1.type='FORCE'
            settings.force_field_1.strength=sign*.2
            settings.normal_factor=.04
            settings.force_field_1.use_max_distance=True
            settings.force_field_1.distance_max=2
    if case.startswith(('DDR','CLASSICAL')):
        for a,ap,x,other in ((ob,ps,p,b),(b,bs,bp,ob)):
            x.physics_type='FLUID'
            x.normal_factor=.08
            x.mass=.9 if a==ob else 1.2
            f=x.fluid
            f.solver=case.split('_')[0]
            f.fluid_radius=.4
            f.use_factor_radius=f.use_factor_density=False
            f.rest_density=2.0 if f.solver=='DDR' else 50.
            f.stiffness=.45
            if case=='CLASSICAL_directional':
                f.linear_viscosity=.1
                if a==ob:
                    target(a,ap,other)
            else:
                target(a,ap,other)
    if case=='hair_contact':
        collision(.84)
        p.type='HAIR'
        p.hair_length=.7
        p.hair_step=p.display_step=p.render_step=3
        ps.use_hair_dynamics=True
    if case in ('landing','climbing','fight'):
        p.physics_type='BOIDS'
        p.boids.use_land=case=='landing'
        p.boids.use_flight=case!='landing'
        p.boids.use_climb=surface
        if case=='landing':
            collision(.25)
        if surface:
            bpy.ops.mesh.primitive_plane_add(size=10,location=(0,0,1),rotation=(0,math.pi/2,0))
            wall=bpy.context.object
            wall.name='Climb Wall'
            bpy.ops.object.forcefield_toggle()
            wall.field.type='BOID'
            wall.field.shape='SURFACE'
            wall.field.strength=-1
            g=rule(ob,ps,p,'GOAL')
            g.object=wall
            g.use_predict=False
        if case=='fight':
            bp.physics_type='BOIDS'
            for a,ap,x,other in ((ob,ps,p,b),(b,bs,bp,ob)):
                x.boids.use_flight=True
                x.boids.use_land=False
                x.boids.health=1
                x.boids.strength=1.7 if a==ob else .25
                x.boids.aggression=5
                x.boids.accuracy=1
                x.boids.range=2
                target(a,ap,other,'ENEMY')
                rule(a,ap,x,'FIGHT').distance=10
    if case.endswith('_paths'):
        p.render_type='PATH'
        p.display_step=p.render_step=3
        p.child_type=case.split('_')[0]
        p.child_percent=p.rendered_child_count=2
        p.child_radius=.3
        p.child_roundness=.7
        p.clump_factor=.2
        p.path_end=.8
    s.frame_set(1)
    if case=='hair_contact' or case.endswith('_paths'):
        with bpy.context.temp_override(object=ob,point_cache=ps.point_cache,particle_system=ps):
            assert 'FINISHED' in bpy.ops.ptcache.bake(bake=True)
        assert ps.point_cache.is_baked
    bpy.ops.wm.save_as_mainfile(filepath=str(root/f'final-{case}.blend'))
    out[case]={}
    for frame in range(1,61):
        s.frame_set(frame)
        if frame not in (10,30,60): continue
        dg=bpy.context.evaluated_depsgraph_get()
        sample={}
        for o in objects:
            eo=o.evaluated_get(dg)
            eps=eo.particle_systems[0]
            if case=='hair_contact' or case.endswith('_paths'):
                sample[o.name]=[[list(eps.co_hair(eo,particle_no=i,step=k)) for k in range(9)] for i in range(len(eps.particles)+len(eps.child_particles))]
            else:
                sample[o.name]=[[list(pa.location), pa.alive_state, pa.die_time] for pa in eps.particles]
        out[case][frame]=sample
    print('STOCK_FINAL',case,[(f,len(v['Emitter'])) for f,v in out[case].items()],flush=True)
(root/'stock-final.json').write_text(json.dumps(out))
