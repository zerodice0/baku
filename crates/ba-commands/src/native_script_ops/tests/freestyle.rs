use super::{Bench, json};

#[test]
fn parity_freestyle_authoring_operators_and_mesh_marks() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        C.scene.render.use_freestyle = true;
        const sets = C.view_layer.freestyle_settings.linesets;
        const strokes = D.linestyles.new('Strokes');
        const source = sets.new('Source');
        source.linestyle = strokes;
        source.select_border = true;
        C.view_layer.freestyle_settings.linesets.active_index = sets.length - 1;
        bpy.ops.scene.freestyle_lineset_copy();
        bpy.ops.scene.freestyle_lineset_add();
        bpy.ops.scene.freestyle_lineset_paste();
        const target = sets.active;
        const stroke = target.linestyle;
        bpy.ops.scene.freestyle_thickness_modifier_add({type: 'ALONG_STROKE'});
        const mod = stroke.thickness_modifiers[0];
        mod.curve.curves[0].points.new(0.25, 0.75);
        const light = stroke.color_modifiers.new('Light', 'ALONG_STROKE');
        light.color_ramp.elements[1].color = [1, 0.5, 0, 1];
        const mesh = D.objects.get('Cube').data;
        mesh.edges[0].use_freestyle_mark = true;
        mesh.polygons[0].use_freestyle_mark = true;
        bpy.ops.scene.freestyle_stroke_material_create();
        const inkShader = D.materials.get('stroke_shader').node_tree;
        const attributes = [...inkShader.nodes].filter(n => n.bl_idname === 'ShaderNodeAttribute')
            .map(n => n.attribute_name).sort();
        const moveAtLast = [...bpy.ops.scene.freestyle_lineset_move({direction:'DOWN'})];
        const last = sets.active.name;
        bpy.ops.scene.freestyle_lineset_move({});
        const moveOrder = [...sets].map(s => s.name);
        bpy.ops.material.new();
        return [target.name, stroke.name, target.select_border, mod.curve.curves[0].points[1].location,
                light.color_ramp.elements[1].color, mesh.edges[0].use_freestyle_mark,
                mesh.edges[1].use_freestyle_mark, mesh.polygons[0].use_freestyle_mark,
                attributes, inkShader.nodes.active.name, moveAtLast, last, moveOrder,
                D.materials.get('Material').node_tree.nodes.active.name];
    "#);
    assert_eq!(
        result,
        json!([
            "Source.001",
            "Strokes",
            true,
            [0.25, 0.75],
            [1, 0.5, 0, 1],
            true,
            false,
            true,
            ["Alpha", "Color"],
            "Material Output",
            ["FINISHED"],
            "Source.001",
            ["LineSet", "Source.001", "Source"],
            "Material Output"
        ])
    );
}

#[test]
fn parity_gpencil_lineart_operators() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        const scene = C.scene;
        scene.camera.location = [0, 0, 8];
        scene.camera.rotation_euler = [0, 0, 0];
        scene.camera.data.type = 'ORTHO';
        scene.camera.data.ortho_scale = 6;
        scene.frame_start = 1;
        scene.frame_end = 3;
        scene.frame_step = 2;
        D.objects.remove(D.objects.get('Cube'), {do_unlink:true});
        bpy.ops.mesh.primitive_plane_add({size:2});
        const plane = C.object;
        const data = D.grease_pencils.new('Ink');
        const ink = D.objects.new('Ink', data);
        scene.collection.objects.link(ink);
        plane.select_set(false);
        ink.select_set(true);
        C.view_layer.objects.active = ink;
        const layer = data.layers.new('Ink', true);
        layer.frames.new(1);
        const material = D.materials.new('Ink');
        D.materials.create_gpencil_data(material);
        data.materials.append(material);
        const line = ink.modifiers.new('Line Art', 'LINEART');
        line.source_type = 'OBJECT';
        line.source_object = plane;
        line.target_layer = layer.name;
        line.target_material = material;
        line.use_contour = true;
        for (const key of ['crease', 'loose', 'intersection', 'material', 'edge_mark', 'shadow', 'light_contour']) {
            line['use_' + key] = false;
        }
        const bake = bpy.ops.object.lineart_bake_strokes();
        const baked = [...layer.frames].map(f => [f.frame_number, [...f.drawing.strokes].map(s => s.points.length)]);
        const clear = bpy.ops.object.lineart_clear();
        const cleared = [...layer.frames].map(f => f.frame_number);
        const convert = bpy.ops.object.convert({target:'CURVES'});
        return [bake, baked, clear, cleared, convert, C.view_layer.objects.active.type];
    "#);
    assert_eq!(
        result,
        json!([
            ["FINISHED"],
            [[1, [5]], [3, [5]]],
            ["FINISHED"],
            [0],
            ["FINISHED"],
            "CURVES"
        ])
    );
}
