use crate::bmesh::{EditSelection, Mesh};
use crate::dom::{Handle, Kind, NativeEngine, ResetSpec, Result, ShimError};
use ba_blend::codec::Blend;
use serde_json::json;

const OBJECTS: [&str; 6] = ["Cube", "Shared A", "Object B", "Shared B", "Object C", "Shared C"];

#[test]
fn isolated_subsurf_keeps_viewport_and_render_levels_distinct() -> Result<()> {
    let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
    let check = |lazy| -> Result<()> {
        let mut engine = if lazy {
            let blend = Blend::from_reader(std::io::Cursor::new(&bytes), usize::MAX)?;
            NativeEngine::open_blend(blend, std::path::Path::new("PlainCube.blend"), None, None, true)?
        } else {
            NativeEngine::from_bytes(&bytes)?
        };
        assert_eq!(engine.has_deferred_eval(), lazy);
        // File opening no longer scans every mesh to prove the plain-mesh basis.
        assert!(!engine.doc.plain_mesh_validated);
        engine.depsgraph_update()?;
        assert!(!engine.doc.plain_mesh_validated);
        let cube = engine.find(Kind::Object, "Cube")?;
        engine.defer_edit_no_flush(|engine| {
            let sub = engine.create_modifier(cube, "SUBSURF", "Subdivision")?;
            engine.set_json(sub, "levels", json!(1))?;
            engine.set_json(sub, "render_levels", json!(2))
        })?;
        assert!(engine.update_local_modifier_viewport(), "lazy file import: {lazy}");
        assert!(engine.has_deferred_eval());
        let cage = engine.object_polygon_columns(cube, true, &mut Vec::new(), None)?.unwrap();
        assert_eq!(cage.mesh.face_count(), 24);
        let graph = engine.apidata_evaluated_copy(engine.view_layer()?, Some(&engine.checkpoint()))?;
        let read = graph.object_polygon_columns(cube, true, &mut Vec::new(), None)?.unwrap();
        assert_eq!(read.mesh.face_count(), 24);
        assert_eq!(engine.evaluated_mesh_named("Cube")?.triangles.len(), 192);
        Ok(())
    };
    check(false)?;
    check(true)?;
    // A script's file jail confines external reads; no render plan is recorded then.
    let resolve: crate::blend_bridge::ExternalReadResolver =
        std::sync::Arc::new(|path: &std::path::Path| Ok(path.to_owned()));
    crate::blend_bridge::with_external_read_resolver(resolve, || check(false))
}

fn mixed_scene(complex: bool) -> Result<NativeEngine> {
    let mut engine = scene(complex)?;
    engine.defer_evaluation(|e| {
        let cube = e.find(Kind::Object, "Cube")?;
        let camera = e.find(Kind::Object, "Camera")?;
        let camera_data = e.ptr(camera, "data")?.unwrap();
        e.set_json(camera_data, "dof.use_dof", true.into())?;
        e.set_ptr(camera_data, "dof.focus_object", Some(cube))?;
        let left = e.create(Kind::Collection, "Sweep Left")?;
        let right = e.create(Kind::Collection, "Sweep Right")?;
        let scene = e.active_scene()?;
        e.link_child(scene, left)?;
        e.link_child(scene, right)?;
        let marker = e.create_unlinked_object("Sweep Marker", None)?;
        e.link_object(left, marker)?;
        let mesh = e.copy_id(e.ptr(cube, "data")?.unwrap())?;
        e.create_object("Sweep Scale", Some(mesh))?;
        if complex {
            let node_light = e.create(Kind::Light, "Sweep Node Light")?;
            let light = e.create_object("Sweep Node Light", Some(node_light))?;
            e.set_ptr(light, "receiver_collection", Some(left))?;

            let vertex = e.create_object("Sweep Vertex Child", None)?;
            e.set_ptr(vertex, "parent", Some(cube))?;
            e.set_json(vertex, "parent_type", "VERTEX".into())?;
            let armature = e.create(Kind::Armature, "Sweep Armature")?;
            e.create_bone(armature, "Pivot", [0., 0., 0.], [0., 1., 0.], None)?;
            let arm = e.create_object("Sweep Armature", Some(armature))?;
            let bone_child = e.create_object("Sweep Bone Child", None)?;
            e.set_ptr(bone_child, "parent", Some(arm))?;
            e.set_json(bone_child, "parent_type", "BONE".into())?;
            e.set_str(bone_child, "parent_bone", "Pivot")?;

            let object_b = e.find(Kind::Object, "Object B")?;
            let array = e.modifiers(object_b)?[0];
            e.set_json(array, "use_object_offset", true.into())?;
            e.set_ptr(array, "offset_object", Some(marker))?;
            let mirror = e.create_modifier(e.find(Kind::Object, "Shared B")?, "MIRROR", "Sweep Mirror")?;
            e.set_ptr(mirror, "mirror_object", Some(marker))?;

            let curve = e.driver_add(marker, "location", 1)?[0];
            let driver = e.ptr(curve, "driver")?.unwrap();
            let var = e.driver_variable_add(driver, "target_x")?;
            e.driver_set_variable_type_name(var, "TRANSFORMS")?;
            e.driver_set_target(var, 0, Some(cube), "location")?;
            e.driver_set_target_transform_type(var, 0, "LOC_X")?;
            let named = e.driver_variable_add(driver, "named_x")?;
            e.driver_set_target_id_type(named, 0, "SCENE")?;
            e.driver_set_target(named, 0, Some(scene), "objects[\"Object C\"].location[0]")?;
            e.driver_set_expression(curve, "target_x + named_x * 0.25")?;

            let other = e.new_view_layer(scene, "Sweep Exclusion")?;
            let root = e.value(other)?.list("layer_collections").next().unwrap();
            let child = root.list("layer_collections").find(|r| r.ptr("collection") == right.old()).unwrap().old();
            let child = e.handle(crate::dom::Key::data(scene.old(), child))?;
            e.set_bool(child, "exclude", true)?;
            e.set_view_layer(other)?;
        }
        Ok(())
    })?;
    Ok(engine)
}

fn scene(complex: bool) -> Result<NativeEngine> {
    let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    engine.defer_evaluation(|e| {
        let cube = e.find(Kind::Object, OBJECTS[0])?;
        let a = e.ptr(cube, "data")?.unwrap();
        let b = e.copy_id(a)?;
        let c = e.copy_id(a)?;
        let a1 = e.create_object(OBJECTS[1], Some(a))?;
        let b0 = e.create_object(OBJECTS[2], Some(b))?;
        let b1 = e.create_object(OBJECTS[3], Some(b))?;
        let c0 = e.create_object(OBJECTS[4], Some(c))?;
        let c1 = e.create_object(OBJECTS[5], Some(c))?;

        e.set_ptr(b0, "parent", Some(a1))?;
        e.set_ptr(b1, "parent", Some(b0))?;
        e.set_vec(c1, "location", &[0.75, 0.25, 0.125])?;
        if complex {
            let constraint = e.create_constraint(c0, "COPY_LOCATION", "Follow")?;
            e.set_ptr(constraint, "target", Some(b1))?;
        }
        let sub = e.create_modifier(a1, "SUBSURF", "Smooth")?;
        e.set_json(sub, "render_levels", 1.into())?;
        e.keyframe_insert(a1, "location", 2, Some(1.))?;
        e.set_vec(a1, "location", &[0., 0., 0.125])?;
        e.keyframe_insert(a1, "location", 2, Some(8.))?;
        e.create_modifier(b0, "ARRAY", "Repeat")?;
        e.create_modifier(c0, "DISPLACE", "Displace")?;
        if complex {
            let boolean = e.create_modifier(cube, "BOOLEAN", "Cut")?;
            e.set_ptr(boolean, "object", Some(c1))?;

            let shape = e.shape_key_add(c0, "Lift", false)?;
            let mut points = e.key_block_points(shape)?;
            points[0][2] += 0.5;
            e.key_block_set_points_flat(shape, points.as_flattened())?;
            e.set_json(shape, "value", json!(0.5))?;
            let sub = e.create_modifier(c1, "SUBSURF", "Operand")?;
            e.set_json(sub, "render_levels", 1.into())?;
            let bevel = e.create_modifier(b1, "BEVEL", "Instance edges")?;
            e.set_json(bevel, "width", json!(0.04))?;
            let curve = e.driver_add(c1, "scale", 2)?[0];
            let channel = e.ptr(curve, "driver")?.unwrap();
            let variable = e.driver_variable_add(channel, "cutoff")?;
            e.idprop_set(b1, "Cutoff", json!(3.0))?;
            e.driver_set_target(variable, 0, Some(b1), "[\"Cutoff\"]")?;
            e.driver_set_expression(curve, "cutoff * 0.125 + frame * 0.0625")?;
        }
        let material = e.create(Kind::Material, "Sweep Surface")?;
        e.enable_nodes(material)?;
        e.clear_materials(a)?;
        e.append_material(a, material)?;

        if complex {
            let collection = e.create(Kind::Collection, "Instance source")?;
            e.link_object(collection, b1)?;
            let instance = e.create_object("Instance", None)?;
            e.set_json(instance, "instance_type", json!("COLLECTION"))?;
            e.set_ptr(instance, "instance_collection", Some(collection))?;
            e.set_vec(instance, "location", &[4., 0., 0.])?;
        }
        Ok(())
    })?;
    Ok(engine)
}

#[derive(Clone, Copy, Debug)]
enum Edit {
    Position, Extrude, DeleteFace, Uv, Material, Move, Parent, Add, Delete, Rename,
    AddModifier, ModifierSetting, Apply, Key, Frame, Undo, Redo, Restore, Reclaim,
    AddCamera, AddLight, AddCollection, AddMaterial, AddNode, Hide, MeshName, SourceName, Custom, LinkUpdate,
    StandaloneKey, AssignMaterial, CopyMeshObject, AddNgon, RemoveUnlinkedMesh, AddAndApply,
    Rotate, Scale, ScaleApply, MoveCollection, CopyLinkedObject,
}

/// Extrude the selected faces the way the edit operator does: on the neighbourhood,
/// or on the whole mesh when a row edit cannot carry it.
fn extrude_selected(e: &mut NativeEngine, object: Handle, delta: f32) -> Result<()> {
    let extrude = |mut mesh: Mesh, state: EditSelection| {
        state.attach(&mut mesh);
        let faces: Vec<usize> = state.domain_ids(2).collect();
        let op = json!({"op":"extrude", "selection":{"faces":faces}, "offset":[0., 0., delta]});
        let output = mesh.apply_owned(&[op]).unwrap();
        let mut after = EditSelection::from_mesh(&output);
        after.reconcile(&output, 4);
        (output, after)
    };
    if let Some(mut patch) = e.mesh_patch(object, [&[], &[], &[]])? {
        let (mesh, state) = patch.take_input();
        let (output, after) = extrude(mesh, state);
        if e.mesh_patch_apply(patch, output, after)? {
            return Ok(());
        }
    }
    let state = e.mesh_edit_selection(object)?;
    let (output, after) = extrude(e.bmesh_read(object)?, state);
    e.mesh_write_edit_geometry(object, output, &after, false)
}

fn apply(e: &mut NativeEngine, edit: Edit, value: usize) -> Result<()> {
    use Edit::*;
    let object = |e: &NativeEngine, i: usize| {
        e.find(Kind::Object, OBJECTS[i]).or_else(|error| {
            if i == 3 { e.find(Kind::Object, "Renamed source") } else { Err(error) }
        })
    };
    let mesh = |e: &NativeEngine, i| Ok::<_, ShimError>(e.ptr(object(e, i)?, "data")?.unwrap());
    let transient = |e: &NativeEngine| e.find(Kind::Object, "Transient")
        .or_else(|_| e.find(Kind::Object, "Renamed"));
    let delta = (1 + value % 7) as f32 / 32.;
    match edit {
        Position => {
            let mesh = mesh(e, [0, 2, 4][value % 3])?;
            let mut co = e.foreach_get_floats(mesh, "vertices", "co", 3)?;
            let i = (value / 3) % co.len();
            co[i] += delta;
            e.foreach_set_floats(mesh, "vertices", "co", &co)
        }
        Extrude | DeleteFace => {
            let object = object(e, 3)?;
            e.mesh_set_edit_mode(object, 1)?;
            let mesh = e.bmesh_read(object)?;
            let mut selection = e.mesh_edit_selection(object)?;
            for flags in &mut selection.flags { flags.fill(0); }
            selection.select_element(&mesh, 2, value % mesh.faces.len(), true)?;
            e.mesh_write_edit_selection(object, &selection)?;
            if matches!(edit, DeleteFace) {
                assert!(e.mesh_delete_selected_face_flat(object)?);
            } else {
                extrude_selected(e, object, delta)?;
            }
            e.mesh_finish_edit_uv_selection(object)?;
            e.mesh_set_edit_mode(object, 0)
        }
        Uv => {
            let mesh = mesh(e, [0, 2, 4][value % 3])?;
            let mut uv = e.foreach_get_floats(mesh, "uv_layers.UVMap", "uv", 2)?;
            let i = (value / 3) % uv.len();
            uv[i] += delta;
            e.foreach_set_floats(mesh, "uv_layers.UVMap", "uv", &uv)
        }
        Material => {
            let m = e.find(Kind::Material, "Sweep Surface")?;
            let tree = e.node_tree(m)?.unwrap();
            let bsdf = e.find_node(tree, "Principled BSDF")?;
            e.set_socket_float(e.find_socket(bsdf, "Roughness")?, delta)
        }
        Move => e.set_vec(object(e, value % OBJECTS.len())?, "location", &[delta, delta / 2., 0.]),
        Rotate => e.set_vec(object(e, value % OBJECTS.len())?, "rotation_euler", &[delta, 0., delta / 2.]),
        Scale => e.set_vec(object(e, value % 5)?, "scale", &[1. + delta, 1., 1.]),
        ScaleApply => {
            let object = e.find(Kind::Object, "Sweep Scale")?;
            e.set_vec(object, "scale", &[1. + delta, 1., 1.])?;
            assert!(e.apply_mesh_object_transforms(&[object], Some(object), [false, false, true], true, false)?);
            Ok(())
        }
        MoveCollection => {
            let left = e.find(Kind::Collection, "Sweep Left")?;
            let right = e.find(Kind::Collection, "Sweep Right")?;
            let marker = e.find(Kind::Object, "Sweep Marker")?;
            let (from, to) = if e.value(left)?.list("gobject").any(|link| link.ptr("ob") == marker.old()) {
                (left, right)
            } else {
                (right, left)
            };
            e.link_object(to, marker)?;
            e.unlink_object(from, marker)
        }
        CopyLinkedObject => {
            let copy = e.copy_id(object(e, 0)?)?;
            let root = e.ptr(e.active_scene()?, "collection")?.unwrap();
            e.link_object(root, copy)
        }
        Parent => {
            let parent = match value % 3 { 0 => None, 1 => Some(object(e, 1)?), _ => Some(object(e, 2)?) };
            e.set_ptr(object(e, 3)?, "parent", parent)
        }
        Add => e.create_object("Transient", Some(mesh(e, 0)?)).map(drop),
        Delete => e.remove(transient(e)?),
        Rename => {
            let object = transient(e)?;
            let name = if e.find(Kind::Object, "Renamed").is_ok() { "Transient" } else { "Renamed" };
            e.set_json(object, "name", name.into())
        }
        AddModifier => e.add_object_modifier(transient(e)?, "SOLIDIFY", Some("Shell")).map(drop),
        ModifierSetting => {
            let sub = e.modifiers(object(e, 1)?)?[0];
            e.set_json(sub, "render_levels", (1 + value % 2).into())
        }
        Apply => {
            let object = transient(e)?;
            let modifier = e.modifiers(object)?[0];
            e.apply_modifier(object, modifier, true, true).map(drop)
        }
        Key => {
            let object = object(e, 2)?;
            e.set_vec(object, "location", &[delta, 0., 0.])?;
            e.keyframe_insert(object, "location", 0, Some((1 + value % 8) as f64))
        }
        StandaloneKey => {
            let object = object(e, 0)?;
            e.set_vec(object, "location", &[delta, delta / 2., 0.])?;
            e.keyframe_insert(object, "location", -1, Some((1 + value % 8) as f64))
        }
        AssignMaterial => {
            let mesh = mesh(e, 0)?;
            let material = e.find(Kind::Material, "Sweep Surface")?;
            e.clear_materials(mesh)?;
            e.append_material(mesh, material)
        }
        CopyMeshObject => {
            let mesh = e.copy_id(mesh(e, 0)?)?;
            e.create_object("Copy with geometry", Some(mesh)).map(drop)
        }
        AddAndApply => {
            let object = object(e, 3)?;
            let modifier = e.create_modifier(object, "SOLIDIFY", "New shell")?;
            e.apply_modifier(object, modifier, true, true).map(drop)
        }
        Frame => e.frame_set(1 + (value % 8) as i32),
        AddCamera | AddLight => {
            let (kind, name) = if matches!(edit, AddCamera) { (Kind::Camera, "Shot") } else { (Kind::Light, "Lamp") };
            let data = e.create(kind, name)?;
            let object = e.create_object(name, Some(data))?;
            e.set_vec(object, "location", &[delta, 0., 1.])
        }
        RemoveUnlinkedMesh => {
            let mesh = e.create(Kind::Mesh, "Unused")?;
            e.remove(mesh)
        }
        AddNgon => e.mesh_upload(
            "Cap",
            &[0., 0., 0., 2., 0., 0., 3., 1., 0., 1., 2., 0., 0., 1., 0.],
            &[0, 1, 2, 3, 4], &[5], false,
        ),
        AddCollection => {
            let parent = e.ptr(e.active_scene()?, "collection")?.unwrap();
            let child = e.create(Kind::Collection, "Sweep Collection")?;
            e.link_child(parent, child)
        }
        AddMaterial => {
            let material = e.create(Kind::Material, "New Surface")?;
            e.enable_nodes(material)
        }
        AddNode => {
            let material = e.find(Kind::Material, "Sweep Surface")?;
            let tree = e.node_tree(material)?.unwrap();
            e.create_node(tree, "ShaderNodeTexNoise", "Noise").map(drop)
        }
        Hide => {
            let object = object(e, (value / 4) % OBJECTS.len())?;
            e.set_json(object, "hide_viewport", json!(value & 1 != 0))?;
            e.set_json(object, "hide_render", json!(value & 2 != 0))
        }
        MeshName => e.set_json(mesh(e, 2)?, "name", json!(format!("Mesh {}", value % 8))),
        SourceName => {
            let source = object(e, 3)?;
            let name = if e.value(source)?.id_name() == OBJECTS[3] { "Renamed source" } else { OBJECTS[3] };
            e.set_json(source, "name", name.into())
        }
        Custom => e.idprop_set(object(e, 3)?, "Cutoff", json!(f64::from(delta))),
        LinkUpdate => {
            let object = e.create_object("Refresh target", Some(mesh(e, 0)?))?;
            e.set_vec(object, "location", &[delta, 0., 0.])?;
            e.depsgraph_update()?;
            assert_eq!(e.object_world_matrix(object)?[12], delta);
            Ok(())
        }
        Undo | Redo | Restore | Reclaim => unreachable!(),
    }
}

fn assert_cold(e: &NativeEngine, seed: u32, trace: &[(Edit, usize)]) -> Result<()> {
    assert_eq!(e.doc.has_frame_bindings(), crate::dom::frame_data::has_bindings(e.document()),
        "frame bindings: seed={seed} trace={trace:?}");
    e.doc.driver_state.check_owner_index(e.document());
    let actual = e.snapshot();
    let mut cold = e.doc.clone();
    cold.local_edits = None;
    cold.eval_cache = Default::default();
    cold.driver_state = Default::default();
    let expected = cold.lower_document(true)?.graph;
    // These are content hashes, not revision numbers. The root covers entity
    // transforms and visibility, mesh positions/topology, UVs and material graphs.
    if matches!(trace.last(), Some((Edit::Hide, _))) {
        let actual = super::evaluated_meshes(&actual)?;
        let expected = super::evaluated_meshes(&expected)?;
        assert_eq!(actual.len(), expected.len(), "seed={seed} trace={trace:?}");
        for (actual, expected) in actual.iter().zip(&expected) {
            assert_eq!(actual.entity, expected.entity, "seed={seed} trace={trace:?}");
            assert_eq!(actual.triangles, expected.triangles, "seed={seed} trace={trace:?}");
            assert_eq!(actual.positions, expected.positions, "seed={seed} trace={trace:?}");
        }
    }
    if actual.root() != expected.root() {
        for object in e.document().ids("OB") {
            let id = e.doc.file.object_key(object.old());
            let incremental = actual.entity(id);
            let full = expected.entity(id);
            if incremental != full {
                eprintln!("{}: incremental={incremental:?}\nfull={full:?}", object.id_name());
            }
        }
        panic!("seed={seed} trace={trace:?}\nincremental: {:?}\nfull: {:?}", actual.root_record(), expected.root_record());
    }
    Ok(())
}

fn trial(seed: u32) -> Result<()> {
    use Edit::*;
    let mut e = scene(seed & 1 != 0)?;
    let saved = Blend::from_reader(e.exact_save(), usize::MAX)?;
    e.editor_undo_push()?;
    let mut state = seed.wrapping_add(1);
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as usize
    };
    let mut trace = Vec::new();
    let mut deck = [Position, Extrude, DeleteFace, Uv, Material, Move, Parent, Add, Delete, Rename,
        AddModifier, ModifierSetting, Apply, Key, Frame, Undo, Redo, Restore, Reclaim,
        AddCamera, AddLight, AddCollection, AddMaterial, AddNode, Hide, MeshName, SourceName, Custom,
        LinkUpdate, StandaloneKey, AssignMaterial, CopyMeshObject, AddNgon, RemoveUnlinkedMesh, AddAndApply];
    // Traverse both directions of the disabled-stack boundary, including at a
    // sampled frame and for the instanced source and Boolean operand.
    let targets: &[usize] = if seed & 1 != 0 { &[1, 3, 5] } else { &[1] };
    e.frame_set_subframe(5, 0.5)?;
    for &target in targets {
        for flags in [1, 3, 2, 0] {
            let value = target * 4 + flags;
            let checkpoint = e.checkpoint();
            e.defer_edit_no_flush(|e| apply(e, Hide, value))?;
            e.validate_command_edits(&checkpoint)?;
            assert_cold(&e, seed, &[(Hide, value)])?;
        }
    }
    for _ in 0..3 {
        for i in (1..deck.len()).rev() { deck.swap(i, next() % (i + 1)); }
        for edit in deck {
            let transient = e.find(Kind::Object, "Transient").or_else(|_| e.find(Kind::Object, "Renamed")).ok();
            let has_modifier = transient.map(|obj| e.modifiers(obj)).transpose()?.is_some_and(|m| !m.is_empty());
            let legal = match edit {
                Add => transient.is_none(),
                Delete | Rename => transient.is_some(),
                AddModifier => transient.is_some() && !has_modifier,
                Apply => has_modifier,
                Undo => e.editor_undo_available(false),
                Redo => e.editor_undo_available(true),
                _ => true,
            };
            if !legal { continue; }
            let value = next();
            trace.push((edit, value));
            let result = match edit {
                Undo | Redo => e.editor_undo_step(matches!(edit, Redo)).map(|changed| assert!(changed)),
                Restore => e.open_copy_blend(saved.clone_shared(), None, None, true).and_then(|_| e.editor_undo_push()),
                Reclaim => {
                    e.reclaim_idle_caches();
                    Ok(())
                }
                _ => (|| {
                    let checkpoint = e.checkpoint();
                    e.defer_edit_no_flush(|e| apply(e, edit, value))?;
                    e.validate_command_edits(&checkpoint)?;
                    // Observe the incremental result before an undo record can trigger another evaluation.
                    assert_cold(&e, seed, &trace)?;
                    e.editor_undo_push()
                })(),
            };
            if let Err(error) = result { panic!("seed={seed} trace={trace:?}: {error:?}"); }
            if matches!(edit, Undo | Redo | Restore | Reclaim) { assert_cold(&e, seed, &trace)?; }
        }
    }
    Ok(())
}

#[test]
fn bevel_hide_and_new_modifier_apply_match_cold_evaluation() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;

    let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = engine.find(Kind::Object, "Cube")?;
    let bevel = engine.create_modifier(cube, "BEVEL", "Round")?;
    engine.set_json(bevel, "width", json!(0.08))?;
    engine.validate_command_edits(&engine.checkpoint())?;
    let _ = engine.snapshot();
    for hidden in [true, false] {
        let checkpoint = engine.checkpoint();
        EVAL_COUNTS.with(|counts| counts.borrow_mut().full_lowers = 0);
        engine.defer_edit_no_flush(|e| e.set_json(cube, "hide_render", json!(hidden)))?;
        engine.validate_command_edits(&checkpoint)?;
        EVAL_COUNTS.with(|counts| assert_eq!(counts.borrow().full_lowers, 0));
        assert_cold(&engine, 0, &[(Edit::Hide, hidden as usize)])?;
    }
    for _ in 0..2 {
        let checkpoint = engine.checkpoint();
        EVAL_COUNTS.with(|counts| counts.borrow_mut().full_lowers = 0);
        engine.defer_edit_no_flush(|e| {
            let shell = e.create_modifier(cube, "SOLIDIFY", "New shell")?;
            e.apply_modifier(cube, shell, false, true).map(drop)
        })?;
        engine.validate_command_edits(&checkpoint)?;
        EVAL_COUNTS.with(|counts| assert_eq!(counts.borrow().full_lowers, 0));
        assert_cold(&engine, 0, &[(Edit::AddAndApply, 0)])?;
    }
    Ok(())
}

#[test]
fn bevel_slot_edit_and_mesh_copy_match_cold_evaluation() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;

    let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = engine.find(Kind::Object, "Cube")?;
    let root = engine.ptr(engine.active_scene()?, "collection")?.unwrap();
    let bevel = engine.create_modifier(cube, "BEVEL", "Round")?;
    engine.set_json(bevel, "width", json!(0.08))?;
    let material = engine.create(Kind::Material, "Surface")?;
    engine.enable_nodes(material)?;
    let mesh = engine.ptr(cube, "data")?.unwrap();
    let _ = engine.snapshot();
    for edit in [Edit::AssignMaterial, Edit::CopyMeshObject] {
        let checkpoint = engine.checkpoint();
        EVAL_COUNTS.with(|counts| counts.borrow_mut().full_lowers = 0);
        engine.defer_edit_no_flush(|e| {
            if matches!(edit, Edit::AssignMaterial) {
                e.clear_materials(mesh)?;
                e.append_material(mesh, material)
            } else {
                let copy = e.copy_id(cube)?;
                let copied_mesh = e.copy_id(mesh)?;
                e.set_ptr(copy, "data", Some(copied_mesh))?;
                e.link_object(root, copy)
            }
        })?;
        engine.validate_command_edits(&checkpoint)?;
        EVAL_COUNTS.with(|counts| assert_eq!(counts.borrow().full_lowers, 0, "{edit:?}"));
        assert_cold(&engine, 0, &[(edit, 0)])?;
    }
    Ok(())
}

#[test]
fn keyed_bevel_child_seeks_without_relowering_static_geometry() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;

    let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = engine.find(Kind::Object, "Cube")?;
    let parent = engine.create_object("Parent", None)?;
    engine.set_vec(parent, "location", &[2., -1., 0.5])?;
    engine.set_ptr(cube, "parent", Some(parent))?;
    let bevel = engine.create_modifier(cube, "BEVEL", "Round")?;
    engine.set_json(bevel, "width", json!(0.08))?;
    let _ = engine.snapshot();
    for (frame, x) in [(1, 0.), (10, 3.)] {
        let checkpoint = engine.checkpoint();
        EVAL_COUNTS.with(|counts| counts.borrow_mut().full_lowers = 0);
        engine.defer_edit_no_flush(|e| {
            e.set_vec(cube, "location", &[x, 0., 0.])?;
            e.keyframe_insert(cube, "location", -1, Some(f64::from(frame)))
        })?;
        engine.validate_command_edits(&checkpoint)?;
        EVAL_COUNTS.with(|counts| assert_eq!(counts.borrow().full_lowers, 0));
        assert_cold(&engine, 0, &[(Edit::Key, frame as usize)])?;
    }
    let root = engine.ptr(engine.active_scene()?, "collection")?.unwrap();
    let mesh = engine.ptr(cube, "data")?.unwrap();
    let material = engine.create(Kind::Material, "Keyed Surface")?;
    engine.enable_nodes(material)?;
    let _ = engine.snapshot();
    for edit in [Edit::AssignMaterial, Edit::AddAndApply, Edit::CopyMeshObject, Edit::Move] {
        let checkpoint = engine.checkpoint();
        EVAL_COUNTS.with(|counts| counts.borrow_mut().full_lowers = 0);
        engine.defer_edit_no_flush(|e| match edit {
            Edit::AssignMaterial => e.append_material(mesh, material),
            Edit::AddAndApply => {
                let modifier = e.create_modifier(cube, "SOLIDIFY", "Shell")?;
                e.apply_modifier(cube, modifier, false, true).map(drop)
            }
            Edit::CopyMeshObject => {
                let object = e.copy_id(cube)?;
                let mesh = e.copy_id(mesh)?;
                e.set_ptr(object, "data", Some(mesh))?;
                e.link_object(root, object)
            }
            Edit::Move => e.set_vec(parent, "location", &[0., 0., 2.]),
            _ => unreachable!(),
        })?;
        engine.validate_command_edits(&checkpoint)?;
        EVAL_COUNTS.with(|counts| assert_eq!(counts.borrow().full_lowers, 0, "{edit:?}"));
        assert_cold(&engine, 0, &[(edit, 0)])?;
    }
    for frame in [6, 6, 10, 1] {
        EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
        engine.frame_set(frame)?;
        EVAL_COUNTS.with(|counts| {
            assert_eq!(counts.borrow().full_lowers, 0);
            assert_eq!(counts.borrow().mesh_lowers, 0);
        });
        assert_cold(&engine, 0, &[(Edit::Frame, frame as usize)])?;
    }
    Ok(())
}

#[test]
fn validated_static_frame_command_waits_for_snapshot_consumer() -> Result<()> {
    let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    engine.flush_deferred_eval()?;
    let checkpoint = engine.checkpoint();
    engine.defer_edit_no_flush(|engine| {
        for frame in 2..=5 {
            engine.frame_set(frame)?;
        }
        Ok(())
    })?;
    engine.validate_command_edits(&checkpoint)?;
    assert!(engine.has_deferred_eval());
    assert!(engine.doc.lazy.flushed.get().is_none());
    assert_eq!(engine.frame(), 5);
    assert_cold(&engine, 0, &[(Edit::Frame, 5)])
}

#[test]
fn frame_seek_keeps_the_published_ngon_binding() -> Result<()> {
    let mut engine = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    engine.mesh_upload(
        "Animated cap",
        &[0., 0., 0., 2., 0., 0., 3., 1., 0., 1., 2., 0., 0., 1., 0.],
        &[0, 1, 2, 3, 4], &[5], true,
    )?;
    let object = engine.find(Kind::Object, "Animated cap")?;
    for (frame, x) in [(1, 0.), (10, 3.)] {
        engine.set_vec(object, "location", &[x, 0., 0.])?;
        engine.keyframe_insert(object, "location", -1, Some(f64::from(frame)))?;
    }
    for frame in [4, 10, 10, 1] {
        engine.frame_set(frame)?;
        assert_cold(&engine, 0, &[(Edit::Frame, frame as usize)])?;
    }
    Ok(())
}

#[test]
fn seeded_mixed_graph_matches_cold_evaluation() -> Result<()> {
    use Edit::*;
    // The normal suite exercises both a local plan and a graph with complex
    // dependencies. Opt in to more seeds with BA_MIXED_EVAL_SEEDS.
    let seeds = std::env::var("BA_MIXED_EVAL_SEEDS").ok();
    let sweeps = if seeds.is_some() { 3 } else { 2 };
    let (first, last): (u32, u32) = seeds.as_deref().and_then(|s| s.split_once(".."))
        .map_or((0, 1), |(a, b)| (a.parse().unwrap(), b.parse().unwrap()));
    for seed in first..=last {
        let mut e = mixed_scene(seed & 1 != 0)?;
        let mut state = seed.wrapping_add(1);
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize
        };
        let mut deck = [Move, Rotate, Scale, Parent, Hide, SourceName, MoveCollection, CopyMeshObject,
            CopyLinkedObject, ModifierSetting, Frame, ScaleApply, Restore];
        let saved = Blend::from_reader(e.exact_save(), usize::MAX)?;
        e.editor_undo_push()?;
        let mut trace = Vec::new();
        for _ in 0..sweeps {
            for i in (1..deck.len()).rev() {
                deck.swap(i, next() % (i + 1));
            }
            for edit in deck.into_iter().chain([Add, Rename, AddModifier, Apply, Delete, Undo, Redo]) {
                let value = next();
                trace.push((edit, value));
                let _ = e.doc.id_users(e.find(Kind::Object, "Cube")?.old());
                let result = match edit {
                    Undo | Redo => e.editor_undo_step(matches!(edit, Redo)).map(|changed| assert!(changed)),
                    Restore => e.open_copy_blend(saved.clone_shared(), None, None, true).and_then(|_| e.editor_undo_push()),
                    _ => (|| {
                        let checkpoint = e.checkpoint();
                        e.defer_edit_no_flush(|e| apply(e, edit, value))?;
                        e.validate_command_edits(&checkpoint)?;
                        e.check_incremental_evaluation_for_test()?;
                        e.editor_undo_push()
                    })(),
                };
                if let Err(error) = result {
                    panic!("seed={seed} trace={trace:?}: {error:?}");
                }
                if matches!(edit, Undo | Redo | Restore) {
                    if let Err(error) = e.check_incremental_evaluation_for_test() {
                        panic!("seed={seed} trace={trace:?}: {error:?}");
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn cold_world_read_distinguishes_nested_members_and_unlinked_objects() -> Result<()> {
    let mut e = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = e.find(Kind::Object, "Cube")?;
    let root = e.ptr(e.active_scene()?, "collection")?.unwrap();
    let child = e.create(Kind::Collection, "Nested")?;
    e.link_child(root, child)?;
    let member = e.copy_id(cube)?;
    e.set_vec(member, "location", &[9., 3., 0.])?;
    e.link_object(child, member)?;
    let loose = e.copy_id(member)?;
    let e = NativeEngine::open_blend(e.document().clone_shared(), std::path::Path::new(""), None, None, true)?;
    let member = e.handle(super::super::Key::id(member.old()))?;
    let loose = e.handle(super::super::Key::id(loose.old()))?;
    assert_eq!(&e.world_matrix_columns(member)?[12..15], &[9., 3., 0.]);
    assert!(e.doc.lazy.transforms.get().is_none());
    assert_eq!(&e.world_matrix_columns(loose)?[12..15], &[0.; 3]);
    Ok(())
}

#[test]
fn shader_and_structure_share_one_evaluation_without_a_world_read_lowering() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;

    for shader_first in [true, false] {
        let mut e = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
        let material = e.create(Kind::Material, "Sweep Surface")?;
        e.enable_nodes(material)?;
        let cube = e.find(Kind::Object, "Cube")?;
        let mesh = e.ptr(cube, "data")?.unwrap();
        e.append_material(mesh, material)?;
        let root = e.ptr(e.active_scene()?, "collection")?.unwrap();
        e.flush_deferred_eval()?;
        EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
        let checkpoint = e.checkpoint();
        e.defer_edit_no_flush(|e| {
            if shader_first {
                apply(e, Edit::Material, 23)?;
                assert_eq!(e.world_matrix_columns(cube)?[12], 0.);
                EVAL_COUNTS.with(|counts| assert_eq!(counts.borrow().material_patches, 0));
            }
            let copy = e.copy_id(cube)?;
            e.link_object(root, copy)?;
            e.set_vec(copy, "location", &[4., 2., 0.])?;
            if !shader_first {
                apply(e, Edit::Material, 23)?;
            }
            assert_eq!(&e.world_matrix_columns(copy)?[12..15], &[4., 2., 0.]);
            assert!(e.doc.lazy.flushed.get().is_none());
            Ok(())
        })?;
        e.validate_command_edits(&checkpoint)?;
        EVAL_COUNTS.with(|counts| assert_eq!(counts.borrow().full_lowers, 0));
        e.check_incremental_evaluation_for_test()?;
    }
    Ok(())
}

#[test]
fn frame_binding_index_tracks_authored_edits_undo_and_rollback() -> Result<()> {
    use crate::dom::frame_data::{BINDING_KEY, has_bindings};

    let mut e = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = e.find(Kind::Object, "Cube")?;
    let root = e.ptr(e.active_scene()?, "collection")?.unwrap();
    let assert_index = |engine: &NativeEngine| {
        assert_eq!(engine.doc.has_frame_bindings(), has_bindings(engine.document()));
    };
    assert_index(&e);
    e.editor_undo_push()?;
    let mut state = 317_u32;
    for _ in 0..12 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let checkpoint = e.checkpoint();
        e.defer_edit_no_flush(|e| {
            e.idprop_set_bytes(cube, BINDING_KEY, &[1, 2, 3])?;
            assert_index(e);
            let copy = e.copy_id(cube)?;
            e.link_object(root, copy)?;
            e.idprop_remove(cube, BINDING_KEY)?;
            assert_index(e);
            if state & 1 == 0 {
                e.remove_objects_unlinking(&[copy])?;
            } else {
                e.idprop_remove(copy, BINDING_KEY)?;
            }
            assert_index(e);
            if state & 2 == 0 {
                e.idprop_set_bytes(cube, BINDING_KEY, &[4, 5])?;
                assert_index(e);
            }
            Ok(())
        })?;
        if state & 4 == 0 {
            e.restore(&checkpoint)?;
        } else {
            e.editor_undo_push()?;
            assert!(e.editor_undo_step(false)?);
            assert_index(&e);
            assert!(e.editor_undo_step(true)?);
        }
        assert_index(&e);
    }
    Ok(())
}

#[test]
fn mixed_deferred_commands_keep_modifier_animation_and_frame_journals() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;
    let mut seed = 0x49c3_56f1_u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize
    };
    for round in 0..12 {
        let mut e = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
        let cube = e.find(Kind::Object, "Cube")?;
        let animated = e.create_object("Journal Motion", None)?;
        let material = e.create(Kind::Material, "Sweep Surface")?;
        e.enable_nodes(material)?;
        e.append_material(e.ptr(cube, "data")?.unwrap(), material)?;
        let shell = e.create_modifier(cube, "SOLIDIFY", "Journal Shell")?;
        let root = e.ptr(e.active_scene()?, "collection")?.unwrap();
        e.flush_deferred_eval()?;

        EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
        let mut deck = [0, 1, 2, 3, 4];
        if round != 0 {
            for i in (1..deck.len()).rev() { deck.swap(i, random() % (i + 1)); }
        }
        let length = if round == 0 { deck.len() } else { 2 + random() % 4 };
        let run = |e: &mut NativeEngine, operation| -> Result<()> {
            match operation {
                0 => {
                    let copy = e.create_unlinked_object("Journal Marker", None)?;
                    e.link_object(root, copy)?;
                    e.set_vec(copy, "location", &[2., 1., 0.])
                }
                1 => e.apply_modifier(cube, shell, false, true).map(drop),
                2 => apply(e, Edit::Material, round),
                3 => {
                    e.set_vec(animated, "location", &[0.5, 0., 0.])?;
                    e.keyframe_insert(animated, "location", 0, Some(1.))?;
                    e.set_vec(animated, "location", &[2.5, 0., 0.])?;
                    e.keyframe_insert(animated, "location", 0, Some(5.))
                }
                4 => e.frame_set_subframe(3, 0.25),
                _ => unreachable!(),
            }
        };
        for &operation in &deck[..length] {
            let checkpoint = e.checkpoint();
            e.defer_edit_no_flush(|e| run(e, operation))?;
            // Simulate separate script transactions without reading the graph
            // between them: validation must not discard the earlier journal.
            e.validate_command_edits(&checkpoint)?;
        }
        e.snapshot();
        EVAL_COUNTS.with(|counts| assert_eq!(counts.borrow().full_lowers, 0,
            "round={round}, edits={:?}", &deck[..length]));
        e.check_incremental_evaluation_for_test()?;
        if round == 0 {
            e.flush_deferred_eval()?;
            let next = e.create_modifier(cube, "SOLIDIFY", "Rollback Shell")?;
            e.defer_edit_no_flush(|e| apply(e, Edit::Material, 7))?;
            let checkpoint = e.checkpoint();
            let before = e.doc.local_edits.as_ref().unwrap().clone();
            let err: Result<()> = e.transaction(|e| {
                e.apply_modifier(cube, next, false, true)?;
                Err(ShimError::invalid("abort modifier application"))
            });
            assert!(err.is_err());
            assert!(e.exact_save_eq(&checkpoint));
            let after = e.doc.local_edits.as_ref().unwrap();
            assert_eq!(after.base, before.base);
            assert_eq!(after.material_owners, before.material_owners);
            assert_eq!(after.applied_modifiers, before.applied_modifiers);
            assert_eq!(after.links, before.links);
            e.check_incremental_evaluation_for_test()?;
        }
    }
    Ok(())
}

#[test]
fn zero_scale_candidates_keep_file_order_after_revisions() -> Result<()> {
    const EPSILON: f32 = 1e-8;
    let mut e = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = e.find(Kind::Object, "Cube")?;
    let camera = e.find(Kind::Object, "Camera")?;
    let check = |e: &NativeEngine| {
        let file = e.document();
        let expected: Vec<_> = file.ids("OB").filter_map(|object| {
            let scale = object.field("scale").or_else(|| object.field("size"))
                .map_or([1.; 3], |field| field.floats::<3>(""));
            scale.iter().any(|axis| axis.abs() <= EPSILON)
                .then_some((object.id_name(), scale))
        }).collect();
        let actual: Vec<_> = file.near_zero_scale_objects(EPSILON)
            .map(|(object, scale)| (object.id_name(), scale)).collect();
        assert_eq!(actual, expected);
    };
    check(&e);
    e.defer_edit_no_flush(|e| {
        e.set_vec(cube, "scale", &[1., -0., 1.])?;
        e.set_vec(camera, "scale", &[EPSILON, 1., 1.])?;
        Ok(())
    })?;
    check(&e);
    let checkpoint = e.checkpoint();
    e.editor_undo_push()?;
    e.defer_edit_no_flush(|e| {
        let copy = e.copy_id(cube)?;
        e.set_vec(copy, "scale", &[0., 1., 1.])?;
        e.remove_objects_unlinking(&[cube])?;
        Ok(())
    })?;
    check(&e);
    e.editor_undo_push()?;
    assert!(e.editor_undo_step(false)?);
    check(&e);
    assert!(e.editor_undo_step(true)?);
    check(&e);
    let reopened = NativeEngine::from_bytes(e.exact_save())?;
    check(&reopened);
    e.restore(&checkpoint)?;
    check(&e);
    Ok(())
}

#[test]
fn driver_owner_index_preserves_subframe_samples_through_edits() -> Result<()> {
    let mut e = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = e.find(Kind::Object, "Cube")?;
    let source = e.create_object("Driver Source", None)?;
    let scene = e.active_scene()?;
    let material = e.create(Kind::Material, "Driver Surface")?;
    e.append_material(cube, material)?;
    let check = |e: &NativeEngine| {
        e.doc.driver_state.check_owner_index(e.document());
        e.doc.driver_state.check_frame_samples(e.document());
    };
    check(&e);
    e.idprop_set(source, "gain", json!(2.0))?;
    let curve = e.driver_add(cube, "location", 0)?[0];
    let channel = e.ptr(curve, "driver")?.unwrap();
    let variable = e.driver_variable_add(channel, "gain")?;
    e.driver_set_target(variable, 0, Some(source), "[\"gain\"]")?;
    e.driver_set_expression(curve, "frame + gain")?;
    e.frame_set_subframe(4, 0.25)?;
    check(&e);
    assert_eq!(e.world_matrix_columns(cube)?[12], 6.25);
    let checkpoint = e.checkpoint();

    let second = e.driver_add(cube, "location", 1)?[0];
    let channel = e.ptr(second, "driver")?.unwrap();
    let variable = e.driver_variable_add(channel, "x")?;
    e.driver_set_target(variable, 0, Some(cube), "location[0]")?;
    e.driver_set_expression(second, "x * 2")?;
    e.enable_nodes(material)?;
    let tree = e.node_tree(material)?.unwrap();
    let bsdf = e.find_node(tree, "Principled BSDF")?;
    let roughness = e.find_socket(bsdf, "Roughness")?;
    let node_curve = e.driver_add(roughness, "default_value", 0)?[0];
    e.driver_set_expression(node_curve, "frame * 0.03125")?;
    let world = e.ptr(scene, "world")?.unwrap();
    e.idprop_set(world, "gain", json!(0.5))?;
    let world_curve = e.driver_add(world, "[\"gain\"]", 0)?[0];
    e.driver_set_expression(world_curve, "frame / 16")?;
    for i in 0..8 {
        let light = e.create(Kind::Light, &format!("Driver Light {i}"))?;
        let curve = e.driver_add(light, "shadow_soft_size", 0)?[0];
        e.driver_set_expression(curve, "frame / 16")?;
    }
    check(&e);
    e.editor_undo_push()?;
    e.set_str(source, "name", "Renamed Driver Source")?;
    e.idprop_set(source, "gain", json!(3.0))?;
    e.set_json(scene, "render.use_motion_blur", json!(true))?;
    e.set_json(scene, "render.motion_blur_shutter", json!(0.5))?;
    e.frame_set_subframe(6, 0.5)?;
    check(&e);
    assert_eq!(e.world_matrix_columns(cube)?[12], 9.5);
    e.check_incremental_evaluation_for_test()?;

    e.set_json(second, "mute", json!(true))?;
    e.frame_set_subframe(7, 0.75)?;
    check(&e);
    assert!(e.driver_remove(world, "[\"gain\"]", 0)?);
    e.remove_objects_unlinking(&[source])?;
    check(&e);
    e.editor_undo_push()?;
    assert!(e.editor_undo_step(false)?);
    check(&e);
    assert!(e.editor_undo_step(true)?);
    check(&e);
    e.restore(&checkpoint)?;
    check(&e);
    assert_eq!(e.world_matrix_columns(cube)?[12], 6.25);
    Ok(())
}

#[test]
fn cached_users_survive_relation_preserving_edits_and_rollback() -> Result<()> {
    let mut e = mixed_scene(false)?;
    for step in 0..3 {
        let parent = e.create_object("Sweep Delete Parent", None)?;
        let child = e.create_object("Sweep Delete Child", None)?;
        e.set_ptr(child, "parent", Some(parent))?;
        e.flush_deferred_eval()?;
        let _ = e.doc.id_users(parent.old());
        match step {
            0 => e.set_ptr(child, "parent", None)?,
            1 => e.set_str(parent, "name", "Sweep Renamed Parent")?,
            _ => {
                e.editor_undo_push()?;
                e.set_vec(parent, "location", &[2., 0., 0.])?;
                e.editor_undo_push()?;
                assert!(e.editor_undo_step(false)?);
            }
        }
        e.check_incremental_evaluation_for_test()?;
        let name = e.value(parent)?.id_name().to_owned();
        e.remove_objects_unlinking(&[parent])?;
        e.check_incremental_evaluation_for_test()?;
        assert!(e.find(Kind::Object, &name).is_err());
        assert_eq!(e.ptr(child, "parent")?, None);
        assert_eq!(e.find(Kind::Object, "Sweep Delete Child")?, child);
        e.remove(child)?;
    }
    Ok(())
}

#[test]
fn first_authored_edits_match_pre_evaluated_commands() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;
    let mut fixture = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = fixture.find(Kind::Object, "Cube")?;
    let mesh = fixture.ptr(cube, "data")?.unwrap();
    let marker = fixture.create_object("Marker", None)?;
    fixture.set_vec(marker, "rotation_euler", &[0.21, 0.37, -0.32])?;
    let scene = fixture.active_scene()?;
    let master = fixture.ptr(scene, "collection")?.unwrap();
    let nested = fixture.create(Kind::Collection, "Nested")?;
    fixture.link_child(master, nested)?;
    fixture.link_object(nested, cube)?;
    fixture.unlink_object(master, cube)?;
    let surface = fixture.create(Kind::Material, "New Surface")?;
    fixture.enable_nodes(surface)?;
    fixture.set_mesh_materials(mesh, &[Some(surface)])?;
    let solid = fixture.create_modifier(cube, "SOLIDIFY", "Shell")?;
    fixture.set_json(solid, "thickness", json!(0.125))?;
    let bytes = fixture.exact_save();
    let open = |lazy| {
        let file = Blend::from_reader(std::io::Cursor::new(bytes), usize::MAX)?;
        NativeEngine::open_blend(file, std::path::Path::new("ColdEdits.blend"), None, None, lazy)
    };
    let mut cold = open(true)?;
    let mut warm = open(false)?;
    let edit = |engine: &mut NativeEngine, step| -> Result<()> {
        let cube = engine.find(Kind::Object, if step <= 1 { "Cube" } else { "Renamed" })?;
        let mesh = engine.ptr(cube, "data")?.unwrap();
        let before = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| {
            match step {
                0 => {
                    engine.set_vec(cube, "location", &[1.25, 0., 0.])?;
                    let light = engine.find(Kind::Object, "Light")?;
                    engine.set_vec(light, "location", &[2.5, 1., 3.])?;
                }
                1 => engine.set_json(cube, "name", json!("Renamed"))?,
                2 => {
                    let marker = engine.find(Kind::Object, "Marker")?;
                    engine.set_ptr(cube, "parent", Some(marker))?;
                }
                3 => {
                    let solid = engine.modifiers(cube)?[0];
                    engine.apply_modifier(cube, solid, false, true)?;
                }
                4 => {
                    let surface = engine.find(Kind::Material, "New Surface")?;
                    engine.set_mesh_materials(mesh, &[None, Some(surface)])?;
                }
                5 => { engine.duplicate_objects(&[cube], false)?; }
                6 => { engine.keyframe_insert(cube, "location", 2, Some(5.))?; }
                7 => {
                    engine.append_keyframe_buffered(cube, "location", 2, Some(7.))?;
                    assert!(engine.pending_keyframe_target().is_some());
                    engine.append_keyframe_buffered(cube, "location", 2, Some(8.))?;
                    engine.flush_pending_keyframes()?;
                }
                _ => engine.frame_set(6)?,
            }
            Ok(())
        })?;
        engine.validate_command_edits(&before)
    };

    for step in 0..9 {
        EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
        edit(&mut cold, step)?;
        assert_eq!(EVAL_COUNTS.with(|counts| counts.borrow().full_lowers), 0, "edit {step}");
        assert!(cold.has_deferred_eval(), "edit {step} published the scene");
        edit(&mut warm, step)?;
        warm.flush_deferred_eval()?;
        assert_eq!(cold.exact_save(), warm.exact_save(), "edit {step}");
        if step <= 2 {
            let name = if step == 0 { "Cube" } else { "Renamed" };
            let world = |engine: &NativeEngine| engine.object_world_matrix(engine.find(Kind::Object, name)?);
            assert_eq!(world(&cold)?, world(&warm)?);
            assert!(cold.doc.lazy.transforms.get().is_none(), "standalone nested member needed the scene solve");
        }
    }
    cold.flush_deferred_eval()?;
    assert_eq!(cold.snapshot().root(), warm.snapshot().root());
    assert_eq!(cold.warnings(), warm.warnings());
    let world = |engine: &NativeEngine| engine.object_world_matrix(engine.find(Kind::Object, "Renamed")?);
    assert_eq!(world(&cold)?, world(&warm)?);
    Ok(())
}

#[test]
fn first_authored_edit_errors_match_before_rollback() -> Result<()> {
    let mut fixture = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = fixture.find(Kind::Object, "Cube")?;
    let child = fixture.create_object("Child", None)?;
    fixture.set_ptr(child, "parent", Some(cube))?;
    let bytes = fixture.exact_save();
    let rejected = |lazy, invalid| -> Result<String> {
        let file = Blend::from_reader(std::io::Cursor::new(bytes), usize::MAX)?;
        let mut engine = NativeEngine::open_blend(file, std::path::Path::new("ColdErrors.blend"), None, None, lazy)?;
        let before = engine.checkpoint();
        let result = engine.defer_edit_no_flush(|engine| {
            let cube = engine.find(Kind::Object, "Cube")?;
            engine.set_vec(cube, "location", &[2., 0., 0.])?;
            match invalid {
                0 => {
                    let child = engine.find(Kind::Object, "Child")?;
                    engine.set_ptr(cube, "parent", Some(child))?;
                }
                1 => {
                    let driver = engine.driver_add(cube, "location", 0)?[0];
                    engine.driver_set_expression(driver, "not_a_variable + 1")?;
                }
                _ => { engine.create_modifier(cube, "not_a_modifier", "Bad stack")?; }
            }
            Ok(())
        }).and_then(|()| engine.validate_command_edits(&before));
        let error = result.expect_err("invalid edit must fail before returning to the caller");
        engine.restore(&before)?;
        assert_eq!(engine.exact_save(), before.exact_save());
        Ok(format!("{error:?}"))
    };
    for invalid in 0..3 {
        assert_eq!(rejected(true, invalid)?, rejected(false, invalid)?);
    }
    Ok(())
}

#[test]
fn first_modifier_diagnostics_use_regular_lowering() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;
    let mut fixture = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    fixture.mesh_upload("Open", &[0., 0., 0., 1., 0., 0., 1., 1., 0., 0., 1., 0.1], &[0, 1, 2, 3], &[4], true)?;
    let bytes = fixture.exact_save();
    let apply = |lazy| -> Result<_> {
        let file = Blend::from_reader(std::io::Cursor::new(bytes), usize::MAX)?;
        let mut engine = NativeEngine::open_blend(file, std::path::Path::new("ColdStack.blend"), None, None, lazy)?;
        let before = engine.checkpoint();
        EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
        engine.defer_edit_no_flush(|engine| {
            let open = engine.find(Kind::Object, "Open")?;
            let modifier = engine.create_modifier(open, "DECIMATE", "Decimate")?;
            engine.set_json(modifier, "ratio", 0.5.into())
        })?;
        engine.validate_command_edits(&before)?;
        if lazy {
            assert!(!engine.has_deferred_eval(), "the modifier diagnosis belongs to the command");
            assert!(EVAL_COUNTS.with(|counts| counts.borrow().full_lowers) > 0);
        }
        Ok((engine.warnings().to_vec(), engine.snapshot().root(), engine.exact_save().to_vec()))
    };
    let cold = apply(true)?;
    assert!(cold.0.iter().any(|warning| warning.contains("Decimate requires more than three")), "{:?}", cold.0);
    assert_eq!(cold, apply(false)?);
    Ok(())
}

#[test]
fn first_mesh_mode_edit_keeps_geometry_deferred() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;
    let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
    let open = |lazy| {
        let file = Blend::from_reader(std::io::Cursor::new(&bytes), usize::MAX)?;
        NativeEngine::open_blend(file, std::path::Path::new("ColdMeshMode.blend"), None, None, lazy)
    };
    let mut cold = open(true)?;
    let mut warm = open(false)?;
    let enter = |engine: &mut NativeEngine| {
        let cube = engine.find(Kind::Object, "Cube")?;
        let before = engine.checkpoint();
        engine.defer_edit_no_flush(|engine| engine.mesh_set_edit_mode(cube, 1))?;
        engine.validate_command_edits(&before)
    };
    EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
    enter(&mut cold)?;
    assert!(cold.has_deferred_eval());
    assert_eq!(EVAL_COUNTS.with(|counts| counts.borrow().full_lowers), 0);
    enter(&mut warm)?;
    assert_eq!(cold.exact_save(), warm.exact_save());
    cold.flush_deferred_eval()?;
    assert_eq!(cold.snapshot().root(), warm.snapshot().root());
    Ok(())
}

#[test]
fn cold_scale_after_deleted_object_keeps_validation_frontier() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;
    let mut fixture = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = fixture.find(Kind::Object, "Cube")?;
    fixture.set_vec(cube, "scale", &[1.25, 1., 1.])?;
    fixture.create_object("Removed", None)?;
    let bytes = fixture.exact_save();
    let open = |cold| {
        let file = Blend::from_reader(std::io::Cursor::new(&bytes), usize::MAX)?;
        NativeEngine::open_blend(file, std::path::Path::new("ColdSequence.blend"), None, None, cold)
    };
    let mut cold = open(true)?;
    let mut warm = open(false)?;
    for engine in [&mut cold, &mut warm] {
        let light = engine.find(Kind::Object, "Light")?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let empty = engine.find(Kind::Object, "Removed")?;
        let command = |e: &mut NativeEngine, step| -> Result<()> {
            let before = e.checkpoint();
            e.defer_edit_no_flush(|e| {
                match step {
                    0 => e.set_vec(light, "location", &[1., 2., 3.])?,
                    1 => e.set_str(cube, "name", "Scaled")?,
                    2 => { e.remove_objects_unlinking(&[empty])?; }
                    _ => {
                        assert!(e.apply_mesh_object_transforms(&[cube], Some(cube), [false, false, true], true, false)?);
                    }
                }
                Ok(())
            })?;
            e.validate_command_edits(&before)
        };
        EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
        for step in 0..4 { command(engine, step)?; }
        if engine.doc.cold_edit_basis {
            assert_eq!(EVAL_COUNTS.with(|counts| counts.borrow().full_lowers), 0);
        }
    }
    assert!(cold.doc.cold_edit_basis && cold.has_deferred_eval());
    assert_eq!(cold.exact_save(), warm.exact_save());
    cold.flush_deferred_eval()?;
    warm.flush_deferred_eval()?;
    assert_eq!(cold.snapshot().root(), warm.snapshot().root());
    Ok(())
}

#[test]
fn cold_world_reads_reuse_validated_frame_and_key_samples() -> Result<()> {
    let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
    let mut fixture = NativeEngine::from_bytes(&bytes)?;
    let cube = fixture.find(Kind::Object, "Cube")?;
    fixture.set_vec(cube, "location", &[2., 0., 0.])?;
    fixture.keyframe_insert(cube, "location", 0, Some(1.))?;
    fixture.set_vec(cube, "location", &[5., 0., 0.])?;
    fixture.keyframe_insert(cube, "location", 0, Some(20.))?;
    let bytes = fixture.exact_save();
    let open = |cold| {
        let file = Blend::from_reader(std::io::Cursor::new(&bytes), usize::MAX)?;
        NativeEngine::open_blend(file, std::path::Path::new("ColdAnimation.blend"), None, None, cold)
    };
    let mut cold = open(true)?;
    let mut eager = open(false)?;
    let cold_cube = cold.find(Kind::Object, "Cube")?;
    let eager_cube = eager.find(Kind::Object, "Cube")?;
    let mut last = None;
    for i in 0..10 {
        for (engine, cube) in [(&mut cold, cold_cube), (&mut eager, eager_cube)] {
            let before = engine.checkpoint();
            engine.defer_edit_no_flush(|e| {
                if i < 5 {
                    e.frame_set_subframe(2 + i, 0.25)?;
                } else {
                    e.keyframe_insert(cube, "location", 0, Some(f64::from(i - 3)))?;
                }
                Ok(())
            })?;
            engine.validate_command_edits(&before)?;
        }
        let columns = cold.object_world_matrix(cold_cube)?;
        eager.flush_deferred_eval()?;
        assert_eq!(columns, eager.object_world_matrix(eager_cube)?, "edit {i}");
        assert!(cold.doc.lazy.transforms.get().is_none(), "edit {i} solved the entire transform frame");
        let copy = cold.apidata_evaluated_copy(cold.view_layer()?, None)?;
        let expected = eager.apidata_evaluated_copy(eager.view_layer()?, None)?;
        assert_eq!(copy.object_world_matrix(cold_cube)?, expected.object_world_matrix(eager_cube)?);
        assert!(copy.doc.lazy.transforms.get().is_none(), "edit {i} solved the entire evaluated transform frame");
        let (_, mesh_columns) = copy.object_authored_mesh_columns(cold_cube, true)?.unwrap();
        let (_, expected_columns) = expected.object_authored_mesh_columns(eager_cube, true)?.unwrap();
        assert_eq!(mesh_columns.read_words("positions", Some((0, 3))),
            expected_columns.read_words("positions", Some((0, 3))));
        assert_eq!(copy.object_polygon_count_columns(cold_cube)?.unwrap().columns,
            expected.object_polygon_count_columns(eager_cube)?.unwrap().columns);
        assert!(cold.has_deferred_eval(), "edit {i} published a render graph");
        assert_eq!(cold.exact_save(), eager.exact_save(), "edit {i}");
        if i < 5 {
            assert_ne!(last.replace(columns), Some(columns));
        }
    }
    cold.flush_deferred_eval()?;
    assert_eq!(cold.snapshot().root(), eager.snapshot().root());
    Ok(())
}

#[test]
fn cold_mesh_rewire_checks_vertex_parent_consumers() -> Result<()> {
    let mut fixture = NativeEngine::from_bytes(&ResetSpec { factory: true, ..Default::default() }.encode()?)?;
    let cube = fixture.find(Kind::Object, "Cube")?;
    let mesh = fixture.ptr(cube, "data")?.unwrap();
    let replacement = fixture.copy_id(mesh)?;
    fixture.mesh_set_float_row(replacement, "vertices", "co", 0, &[4., 1., 1.])?;
    let mesh_name = fixture.value(replacement)?.id_name().to_owned();
    let child = fixture.create_object("Vertex Child", None)?;
    fixture.set_ptr(child, "parent", Some(cube))?;
    fixture.set_json(child, "parent_type", json!("VERTEX"))?;
    fixture.set_json(child, "parent_vertices", json!([0, 1, 2]))?;
    let bytes = fixture.exact_save();
    let open = |cold| {
        let file = Blend::from_reader(std::io::Cursor::new(&bytes), usize::MAX)?;
        NativeEngine::open_blend(file, std::path::Path::new("ColdVertexParent.blend"), None, None, cold)
    };
    let mut cold = open(true)?;
    let mut eager = open(false)?;
    for engine in [&mut cold, &mut eager] {
        let light = engine.find(Kind::Object, "Light")?;
        let before = engine.checkpoint();
        engine.defer_edit_no_flush(|e| e.set_vec(light, "location", &[1., 2., 3.]))?;
        engine.validate_command_edits(&before)?;
    }
    assert!(cold.has_deferred_eval());
    let eager_child = eager.find(Kind::Object, "Vertex Child")?;
    let original = eager.object_world_matrix(eager_child)?;
    for engine in [&mut cold, &mut eager] {
        let cube = engine.find(Kind::Object, "Cube")?;
        let replacement = engine.find(Kind::Mesh, &mesh_name)?;
        let before = engine.checkpoint();
        engine.defer_edit_no_flush(|e| e.set_ptr(cube, "data", Some(replacement)))?;
        engine.validate_command_edits(&before)?;
    }
    assert!(!cold.has_deferred_eval());
    let world = cold.object_world_matrix(cold.find(Kind::Object, "Vertex Child")?)?;
    assert_ne!(world, original);
    assert_eq!(world, eager.object_world_matrix(eager_child)?);
    assert_eq!(cold.exact_save(), eager.exact_save());
    Ok(())
}

#[test]
fn cold_explicit_position_update_reuses_cage_validation() -> Result<()> {
    use crate::blend_bridge::EVAL_COUNTS;
    let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
    let open = |cold| {
        let file = Blend::from_reader(std::io::Cursor::new(&bytes), usize::MAX)?;
        NativeEngine::open_blend(file, std::path::Path::new("ColdVertices.blend"), None, None, cold)
    };
    let mut engine = open(true)?;
    let mut eager = open(false)?;
    let cube = engine.find(Kind::Object, "Cube")?;
    let eager_cube = eager.find(Kind::Object, "Cube")?;
    for z in [1.5, 2.0] {
        EVAL_COUNTS.with(|counts| *counts.borrow_mut() = Default::default());
        let before = engine.checkpoint();
        engine.defer_edit_no_flush(|e| e.mesh_set_float_row(cube, "vertices", "co", 0, &[1., 1., z]))?;
        assert!(engine.update_local_position_viewport());
        assert!(engine.object_authored_mesh_columns(cube, true)?.is_some());
        engine.validate_command_edits(&before)?;
        assert!(engine.has_deferred_eval());
        if z == 2.0 {
            assert_eq!(EVAL_COUNTS.with(|counts| counts.borrow().mesh_count_validations), 0);
        }
        eager.defer_edit_no_flush(|e| e.mesh_set_float_row(eager_cube, "vertices", "co", 0, &[1., 1., z]))?;
        eager.flush_deferred_eval()?;
    }
    assert_eq!(engine.exact_save(), eager.exact_save());
    engine.flush_deferred_eval()?;
    assert_eq!(engine.snapshot().root(), eager.snapshot().root());
    Ok(())
}

#[test]
fn seeded_deferred_edits_match_cold_evaluation() -> Result<()> {
    // To replay one seed, set BA_EVAL_SEEDS to an inclusive range such as 28..28.
    let seeds = std::env::var("BA_EVAL_SEEDS").ok();
    let (first, last) = seeds.as_deref().and_then(|s| s.split_once("..")).map_or((0, 3), |(a, b)| {
        (a.parse().expect("first seed"), b.parse().expect("last seed"))
    });
    for seed in first..=last { trial(seed)?; }
    Ok(())
}
