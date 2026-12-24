import bpy, json, pathlib
root=pathlib.Path(__file__).parent
out={}
for case in ('hairdynamics','texture','density'):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s=bpy.context.scene
    s.frame_end=60
    if case=='density':
        mesh=bpy.data.meshes.new('Two faces')
        mesh.from_pydata([(-4,-1,0),(-2,-1,0),(-2,1,0),(-4,1,0),(2,-1,0),(4,-1,0),(4,1,0),(2,1,0)],[],[(0,1,2,3),(4,5,6,7)])
        ob=bpy.data.objects.new('Emitter',mesh)
        s.collection.objects.link(ob)
        bpy.context.view_layer.objects.active=ob
        ob.select_set(True)
    else:
        bpy.ops.mesh.primitive_plane_add(size=2,location=(0,0,1))
        ob=bpy.context.object
        ob.name='Emitter'
    ps=ob.modifiers.new('Particles','PARTICLE_SYSTEM').particle_system
    p=ps.settings
    p.count=12
    p.frame_end=12
    p.lifetime=100
    if case=='hairdynamics':
        p.type='HAIR'
        p.count=4
        p.hair_length=0.7
        p.hair_step=3
        p.display_step=3
        p.render_step=3
        ob.rotation_euler[1]=1.57079632679
        ps.use_hair_dynamics=True
        ps.point_cache.frame_end=60
        s.frame_set(1)
        with bpy.context.temp_override(point_cache=ps.point_cache):
            print('cloth bake',bpy.ops.ptcache.bake(bake=True),ps.point_cache.is_baked,flush=True)
    if case=='texture':
        t=bpy.data.textures.new('Gradient','BLEND')
        slot=p.texture_slots.add()
        slot.texture=t
        slot.texture_coords='ORCO'
        slot.use_map_size=True
        slot.use_map_life=True
        slot.use_map_velocity=True
        slot.use_map_time=True
        slot.use_map_gravity=True
        slot.default_value=0.25
    if case=='density':
        g=ob.vertex_groups.new(name='Right face')
        g.add([4,5,6,7],1.0,'REPLACE')
        ps.vertex_group_density=g.name
    s.frame_set(1)
    bpy.ops.wm.save_as_mainfile(filepath=str(root/('influence-'+case+'.blend')))
    out[case]={}
    for frame in range(1,61):
        s.frame_set(frame)
        if frame not in (10,30,60): continue
        eo=ob.evaluated_get(bpy.context.evaluated_depsgraph_get())
        eps=eo.particle_systems[0]
        if case=='hairdynamics':
            out[case][frame]=[[list(eps.co_hair(eo,particle_no=i,step=k)) for k in range(9)] for i in range(len(eps.particles))]
        else:
            out[case][frame]=[[list(pa.location),pa.alive_state,pa.size,pa.birth_time,pa.die_time] for pa in eps.particles]
(root/'stock-influences.json').write_text(json.dumps(out))
