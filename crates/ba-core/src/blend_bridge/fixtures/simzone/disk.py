import bpy
p=fixture_dir
bpy.ops.wm.open_mainfile(filepath=str(p/'live.blend'))
bpy.context.scene.frame_end = 60
for o in bpy.context.scene.objects:
    o.select_set(True)
    m=o.modifiers[0]
    m.bake_target = 'DISK'
    m.bake_directory = '//stock_disk/' + o.name
bpy.context.view_layer.objects.active = bpy.data.objects['Audit']
bpy.ops.object.simulation_nodes_cache_delete(selected=True)
assert 'FINISHED' in bpy.ops.object.simulation_nodes_cache_bake(selected=True)
bpy.ops.wm.save_as_mainfile(filepath=str(p/'blender-disk.blend'),compress=False)
