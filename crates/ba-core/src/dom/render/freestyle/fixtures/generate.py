"""Blender 5.3.1: blender -b -t 2 --python generate.py -- <scratch-directory>.
Requires zstd and ImageMagick. Only the compressed scene and alpha masks are retained.
"""
import math
import subprocess
import sys
from pathlib import Path

import bpy

OUT = Path(__file__).resolve().parent
SCRATCH = Path(sys.argv[sys.argv.index('--') + 1]).resolve()
SCRATCH.mkdir(parents=True, exist_ok=True)


def fresh(width, height, scale, samples):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    scene.render.engine = 'CYCLES'
    scene.cycles.samples = samples
    scene.cycles.use_denoising = False
    scene.render.resolution_x = width
    scene.render.resolution_y = height
    scene.render.resolution_percentage = 100
    scene.render.film_transparent = True
    scene.render.image_settings.color_mode = 'RGBA'
    scene.view_settings.view_transform = 'Standard'
    bpy.ops.object.camera_add(location=(0, 0, 9))
    scene.camera = bpy.context.object
    scene.camera.data.type = 'ORTHO'
    scene.camera.data.ortho_scale = scale
    return scene


def alpha(scene, name):
    rgba = SCRATCH / (name + '.png')
    scene.render.filepath = str(rgba)
    bpy.ops.render.render(write_still=True)
    subprocess.run(['magick', str(rgba), '-alpha', 'extract', '-strip', '-define',
                    'png:compression-level=9', '-define', 'png:color-type=0',
                    str(OUT / rgba.name)], check=True)


def freestyle():
    # Converged samples, so the masks hold the pixel filter rather than its noise.
    scene = fresh(320, 240, 8, 512)
    scene.render.use_freestyle = True
    fs = bpy.context.view_layer.freestyle_settings
    fs.as_render_pass = True
    bpy.ops.mesh.primitive_cube_add(size=1.65, location=(-2.35, 0.48, 0))
    ob = bpy.context.object
    ob.name = 'Bevel'
    ob.rotation_euler = (0.43, -0.49, 0.12)
    bevel = ob.modifiers.new('Round', 'BEVEL')
    bevel.width = .16
    bevel.segments = 3
    bpy.ops.object.modifier_apply(modifier=bevel.name)
    marks = ob.data.attributes.new('freestyle_edge', 'BOOLEAN', 'EDGE')
    for i in range(2, len(marks.data), 9):
        marks.data[i].value = True
    bpy.ops.mesh.primitive_uv_sphere_add(segments=24, ring_count=16, radius=.9, location=(0, .39, 0))
    ob = bpy.context.object
    ob.name = 'Sphere'
    for p in ob.data.polygons:
        p.use_smooth = True
    bpy.ops.mesh.primitive_monkey_add(location=(2.24, .3, 0))
    ob = bpy.context.object
    ob.name = 'Suzanne'
    ob.rotation_euler = (math.pi / 2, .04, -.26)
    for p in ob.data.polygons:
        p.use_smooth = True
        if p.index % 7 == 0:
            p.material_index = 1
    for name in ('Light', 'Dark'):
        ob.data.materials.append(bpy.data.materials.new(name))
    bpy.ops.mesh.primitive_plane_add(size=2, location=(-.41, -.53, 1.5))
    bpy.context.object.name = 'Occluder'
    bpy.context.object.scale = (1.15, .21, 1)

    if fs.linesets.active:
        fs.linesets.remove(fs.linesets.active)
    line = fs.linesets.new('Parity')
    style = line.linestyle
    style.thickness = 2
    style.dash1, style.gap1 = 13, 6
    nodes = bpy.data.node_groups.new('Extract Freestyle', 'CompositorNodeTree')
    scene.compositing_node_group = nodes
    nodes.interface.new_socket(name='Image', in_out='OUTPUT', socket_type='NodeSocketColor')
    out = nodes.nodes.new('NodeGroupOutput')
    render_layers = nodes.nodes.new('CompositorNodeRLayers')
    nodes.links.new(render_layers.outputs['Freestyle'], out.inputs[0])

    features = ('silhouette', 'border', 'crease', 'edge_mark', 'material_boundary')
    for name in (*features, 'dashed', 'tapered'):
        for key in features:
            setattr(line, 'select_' + key, key == name or key == 'border' and name in ('dashed', 'tapered'))
        style.use_dashed_line = name == 'dashed'
        if name == 'tapered':
            taper = style.thickness_modifiers.new('Taper', 'ALONG_STROKE')
            taper.value_min, taper.value_max = .5, 5.5
        if name == 'border':
            scene.render.filepath = '//'
            path = SCRATCH / 'freestyle.blend'
            bpy.ops.wm.save_as_mainfile(filepath=str(path), compress=False)
            subprocess.run(['zstd', '-qf', '-19', str(path), '-o', str(OUT / 'freestyle.blend.zst')], check=True)
        alpha(scene, name)
    style.thickness_modifiers.remove(taper)

    for key in features:
        setattr(line, 'select_' + key, key in ('silhouette', 'border', 'crease'))
    blueprint = style.geometry_modifiers.new('Blueprint', 'BLUEPRINT')
    blueprint.rounds = 2
    blueprint.random_radius = blueprint.random_center = blueprint.random_backbone = 0
    for shape in ('CIRCLES', 'ELLIPSES', 'SQUARES'):
        blueprint.shape = shape
        alpha(scene, 'geometry-blueprint-' + shape.lower())
    style.geometry_modifiers.remove(blueprint)
    for kind in ('PERLIN_NOISE_1D', 'PERLIN_NOISE_2D'):
        noise = style.geometry_modifiers.new(kind, kind)
        noise.seed = 1729
        alpha(scene, 'geometry-' + kind.lower())
        style.geometry_modifiers.remove(noise)
    style.use_split_pattern = True
    style.split_dash1, style.split_gap1 = 12, 7
    alpha(scene, 'split-pattern')
    style.use_split_pattern = False
    style.use_chain_count = True
    style.chain_count = 7
    alpha(scene, 'select-count')


def lineart():
    scene = fresh(192, 144, 6, 8)
    scene.camera.location.z = 8
    scene.frame_start, scene.frame_end, scene.frame_step = 1, 3, 2
    bpy.ops.mesh.primitive_plane_add(size=2)
    source = bpy.context.object
    source.name = 'Line Source'
    source.visible_camera = False
    source.keyframe_insert(data_path='location', frame=1)
    source.location.x = .5
    source.keyframe_insert(data_path='location', frame=3)
    gp = bpy.data.grease_pencils.new('Ink')
    ob = bpy.data.objects.new('Ink', gp)
    scene.collection.objects.link(ob)
    bpy.context.view_layer.objects.active = ob
    ob.select_set(True)
    source.select_set(False)
    layer = gp.layers.new('Ink', set_active=True)
    layer.use_lights = False
    layer.frames.new(1)
    material = bpy.data.materials.new('Black Ink')
    bpy.data.materials.create_gpencil_data(material)
    material.grease_pencil.color = (0, 0, 0, 1)
    material.grease_pencil.show_stroke = True
    gp.materials.append(material)
    line = ob.modifiers.new('Line Art', 'LINEART')
    line.source_type = 'OBJECT'
    line.source_object = source
    line.target_layer = 'Ink'
    line.target_material = material
    line.radius, line.opacity, line.stroke_depth_offset = .08, 1, .01
    line.use_contour = True
    for key in ('loose', 'crease', 'material', 'edge_mark', 'intersection', 'light_contour', 'shadow'):
        setattr(line, 'use_' + key, False)
    ob.modifiers.new('Scale Width', 'GREASE_PENCIL_THICKNESS').thickness_factor = 1.5
    scene.frame_set(1)
    alpha(scene, 'stock-lineart-live')
    assert bpy.ops.object.lineart_bake_strokes() == {'FINISHED'}
    assert [(f.frame_number, [len(s.points) for s in f.drawing.strokes]) for f in layer.frames] == [(1, [5]), (3, [5])]
    scene.frame_set(3)
    alpha(scene, 'stock-lineart-baked-03')


freestyle()
lineart()
