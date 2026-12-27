use super::*;

#[test]
fn operator_authoring_object_origin_parent_and_material() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        bpy.ops.object.select_all({action:'DESELECT'});
        const cube = D.objects.get('Cube');
        cube.select_set(true);
        C.view_layer.objects.active = cube;
        const parent = D.objects.get('Light');
        parent.location = [7, 0, 0];
        cube.parent = parent;
        cube.location = [3, 0, 0];
        bpy.ops.object.parent_clear({type: 'CLEAR_KEEP_TRANSFORM'});
        const detached = [cube.parent === null, Array.from(cube.location)];
        const original = Array.from(cube.data.vertices[0].co);
        C.scene.cursor.location = [1, 2, 3];
        bpy.ops.object.origin_set({type: 'ORIGIN_CURSOR'});
        const origin = [Array.from(cube.location), Array.from(cube.data.vertices[0].co)];
        cube.data.materials.clear();
        cube.data.materials.append(D.materials.new('First'));
        cube.data.materials.append(D.materials.new('Second'));
        cube.active_material_index = 99;
        if (cube.active_material_index !== 1) throw new Error('Upper material slot clamp');
        cube.active_material_index = -2;
        if (cube.active_material_index !== 0) throw new Error('Lower material slot clamp');
        cube.data.polygons[0].material_index = 1;
        bpy.ops.object.material_slot_move({direction: 'DOWN'});
        const moved = [Array.from(cube.material_slots, s => s.material.name), cube.data.polygons[0].material_index];
        return [detached, origin, moved, original];
    "#);
    assert_eq!(result[0], json!([true, [10, 0, 0]]));
    assert_eq!(result[1][0], json!([1, 2, 3]));
    assert_eq!(result[2], json!([["Second", "First"], 0]));
    let moved = result[1][1].as_array().unwrap();
    let original = result[3].as_array().unwrap();
    for ((v, old), shift) in moved.iter().zip(original).zip([9.0, -2.0, -3.0]) {
        assert!((v.as_f64().unwrap() - old.as_f64().unwrap() - shift).abs() < 1e-5);
    }
}

#[test]
fn operator_authoring_object_weights_and_shape_keys() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        const ob = D.objects.get('Cube');
        ob.select_set(true);
        C.view_layer.objects.active = ob;
        const group = ob.vertex_groups.new({name: 'Arm.L'});
        group.add([0, 1], 0.25, 'REPLACE');
        group.add([2], 0.5, 'REPLACE');
        bpy.ops.object.vertex_group_copy();
        bpy.ops.object.vertex_group_normalize();
        const copy = ob.vertex_groups.get('Arm.L_copy');
        const weight = [group.weight(0), copy.weight(0), copy.weight(2)];
        bpy.ops.object.shape_key_add();
        bpy.ops.object.shape_key_add({from_mix: false});
        const keys = ob.data.shape_keys.key_blocks;
        keys.get('Key 1').value = 0.25;
        bpy.ops.object.shape_key_copy();
        bpy.ops.object.shape_key_clear();
        return [weight, Array.from(keys, k => [k.name, k.value])];
    "#);
    assert_eq!(result, json!([[0.25, 0.5, 1], [["Basis", 0], ["Key 1", 0], ["Key 1.001", 0]]]));
}

#[test]
fn operator_authoring_collection_membership() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        const cube = D.objects.get('Cube');
        cube.select_set(true);
        C.view_layer.objects.active = cube;
        D.objects.get('Camera').select_set(true);
        bpy.ops.collection.create({name: 'Authoring Set'});
        const col = D.collections.get('Authoring Set');
        const linked = Array.from(col.objects, ob => ob.name).sort();
        bpy.ops.collection.objects_remove_active({collection:'Authoring Set'});
        return [linked, Array.from(col.objects, ob => ob.name), Array.from(C.scene.objects, ob => ob.name).sort()];
    "#);
    assert_eq!(result, json!([["Camera", "Cube"], [], ["Camera", "Cube", "Light"]]));
}

#[test]
fn operator_authoring_geometry_color_layers() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        const cube = D.objects.get('Cube');
        cube.select_set(true);
        C.view_layer.objects.active = cube;
        const mesh = cube.data;
        bpy.ops.geometry.attribute_add({name:'Edge Tag', domain:'EDGE', data_type:'INT'});
        bpy.ops.geometry.color_attribute_add({name:'Paint', domain:'POINT', data_type:'FLOAT_COLOR', color:[0.25,0.5,0.75,1]});
        bpy.ops.geometry.color_attribute_duplicate();
        bpy.ops.geometry.color_attribute_convert({domain:'CORNER', data_type:'FLOAT_COLOR'});
        const colors=mesh.color_attributes;
        const copied=colors.active_color;
        const first=Array.from(copied.data[0].color);
        const columns=[mesh.attributes.get('Edge Tag').domain,copied.name,copied.domain,copied.data.length,first,colors.default_color_name];
        bpy.ops.geometry.color_attribute_remove();
        return [columns, colors.active_color_name];
    "#);
    assert_eq!(result, json!([["EDGE", "Paint.001", "CORNER", 24, [0.25,0.5,0.75,1], "Paint"], "Paint"]));
}

#[test]
fn operator_authoring_material_is_node_based() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        bpy.ops.material.new();
        bpy.ops.material.new();
        const m=D.materials.get('Material.001');
        return [m.use_nodes, Array.from(m.node_tree.nodes, n => n.type).sort()];
    "#);
    assert_eq!(result, json!([true, ["BSDF_PRINCIPLED", "OUTPUT_MATERIAL"]]));
}

#[test]
fn operator_authoring_object_single_user_only_replaces_selected_shared_ids() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        const cube = D.objects.get('Cube');
        const mesh = cube.data;
        const material = D.materials.new('Shared Finish');
        mesh.materials.clear();
        mesh.materials.append(material);
        const peer = D.objects.new('Peer', mesh);
        C.scene.collection.objects.link(peer);
        bpy.ops.object.select_all({action:'DESELECT'});
        cube.select_set(true);
        C.view_layer.objects.active = cube;
        bpy.ops.object.make_single_user({obdata:true,material:true});
        return [C.object.name, cube.data.name, peer.data.name,
            cube.data.materials[0].name, peer.data.materials[0].name,
            cube.data.vertices.length, peer.select_get()];
    "#);
    assert_eq!(result, json!(["Cube", "Cube.001", "Cube", "Shared Finish.001", "Shared Finish", 8, false]));
}

#[test]
fn operator_authoring_material_paste_retains_slots_after_donor_deletion() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        bpy.ops.material.new();
        bpy.ops.material.new();
        const source = D.materials.get('Material');
        const dest = D.materials.get('Material.001');
        const ob = D.objects.get('Cube');
        ob.data.materials.clear();
        ob.data.materials.append(dest);
        ob.active_material_index = 0;
        C.view_layer.objects.active = ob;
        source.diffuse_color = [0.25,0.5,0.75,1];
        source.node_tree.nodes.get('Principled BSDF').location = [24,38];
        bpy.ops.material.copy({}, {material:source});
        D.materials.remove(source, {do_unlink:true});
        bpy.ops.material.paste({}, {material:dest});
        return [dest.name, ob.data.materials[0].session_uid === dest.session_uid,
            Array.from(dest.diffuse_color),
            Array.from(dest.node_tree.nodes.get('Principled BSDF').location),
            dest.node_tree.links.length];
    "#);
    assert_eq!(result, json!(["Material.001", true, [0.25, 0.5, 0.75, 1], [24, 38], 1]));
}

#[test]
fn operator_authoring_empty_hair_imports_essentials_and_attaches_to_surface() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        const cube = D.objects.get('Cube');
        C.view_layer.objects.active = cube;
        cube.select_set(true);
        const count = C.scene.objects.length;
        const poll = bpy.ops.object.curves_empty_hair_add.poll();
        const [status] = bpy.ops.object.curves_empty_hair_add();
        const hair = C.object;
        return [poll, status, hair.type, C.scene.objects.length - count, hair.parent.name,
            hair.data.surface.name, cube.add_rest_position_attribute,
            Array.from(cube.modifiers, m => m.node_group.name),
            Array.from(hair.modifiers, m => [m.node_group.name, m.use_pin_to_last])];
    "#);
    assert_eq!(result, json!([true, "FINISHED", "CURVES", 1, "Cube", "Cube", true,
        ["Capture Rest Geometry"], [["Hair Dynamics", true]]]));
}

#[test]
fn operator_authoring_scene_lightgroup_and_switch() {
    let mut bench = Bench::new();
    let result = bench.result(r#"
        const cube = D.objects.get('Cube');
        cube.select_set(true);
        C.view_layer.objects.active = cube;
        bpy.ops.scene.view_layer_add_aov();
        bpy.ops.scene.view_layer_add_lightgroup({name:'Keep'});
        bpy.ops.scene.view_layer_add_lightgroup({name:'Unused'});
        C.object.lightgroup='Keep';
        bpy.ops.scene.view_layer_remove_unused_lightgroups();
        const groups=Array.from(C.view_layer.lightgroups, g=>g.name);
        const aovs=Array.from(C.view_layer.aovs, a=>a.name);
        bpy.ops.scene.new();
        const next=[C.scene.name,C.scene.objects.length];
        const fresh=C.scene;
        bpy.ops.scene.drop_scene_asset({session_uid:D.scenes.get('Scene').session_uid});
        const byUid=[C.scene.name,C.object.name];
        bpy.ops.scene.drop_scene_asset({session_uid:fresh.session_uid});
        bpy.ops.scene.delete();
        return [groups,aovs,next,byUid,C.scene.name,C.object.name];
    "#);
    assert_eq!(result, json!([["Keep"], ["AOV"], ["Scene.001", 0], ["Scene", "Cube"], "Scene", "Cube"]));
}
