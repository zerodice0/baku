use super::super::local::add_test_layers;
use super::*;
use crate::bmesh::{EditSelection, Mesh};
use serde_json::{Value as Json, json};

const CELLS: usize = 8;

/// A `CELLS` by `CELLS` grid of quads in edit mode with face selection.
fn grid() -> Result<(NativeEngine, Handle)> {
    let mut engine = NativeEngine::new()?;
    engine.mesh_upload("Grid", &[0., 0., 0., 1., 0., 0., 0., 1., 0.], &[0, 1, 2], &[3], false)?;
    let object = engine.find(Kind::Object, "Grid")?;
    engine.set_i32(object, "mode", 1)?;
    engine.mesh_set_select_mode(4)?;
    let side = CELLS + 1;
    engine.mesh_replace(object, &MeshGeometry {
        positions: (0..side * side).map(|i| [(i % side) as f32, (i / side) as f32, 0.]).collect(),
        face_offsets: (0..=CELLS * CELLS).map(|f| f as i32 * 4).collect(),
        corner_verts: (0..CELLS * CELLS).flat_map(|f| {
            let v = (f / CELLS * side + f % CELLS) as i32;
            let up = v + side as i32;
            [v, v + 1, up + 1, up]
        }).collect(),
        ..Default::default()
    })?;
    Ok((engine, object))
}

fn select(engine: &mut NativeEngine, object: Handle, faces: &[usize]) -> Result<()> {
    let mesh = engine.bmesh_read(object)?;
    let mut state = engine.mesh_edit_selection(object)?;
    state.flags.iter_mut().for_each(|flags| flags.fill(0));
    state.history.clear();
    state.active_face = None;
    for &face in faces {
        state.select_element(&mesh, 2, face, true)?;
    }
    engine.mesh_write_edit_selection(object, &state)
}

#[test]
fn row_reorder_keeps_mixed_face_corners_and_edit_history() -> Result<()> {
    use crate::dom::{MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values};
    let (mut engine, object) = grid()?;
    let mesh = engine.mesh_target_write(object)?;
    engine.mesh_replace(object, &MeshGeometry {
        positions: vec![[0.,0.,0.], [1.,0.,0.], [0.,1.,0.],
                        [3.,0.,0.], [4.,0.,0.], [4.,1.,0.], [3.,1.,0.]],
        face_offsets: vec![0, 3, 7],
        corner_verts: (0..7).collect(),
        ..Default::default()
    })?;
    engine.mesh_attribute_set(mesh, "corners", Domain::Corner, Ty::Int, Values::Ints(&[0, 1, 2, 3, 4, 5, 6]))?;
    select(&mut engine, object, &[0])?;
    let mut original = engine.mesh_edit_selection(object)?;
    original.active_face = Some(0);
    original.history = vec![[2, 0]];
    engine.mesh_write_edit_selection(object, &original)?;

    let orders: [Vec<usize>; 3] = std::array::from_fn(|d| (0..original.flags[d].len()).rev().collect());
    let mut expected = engine.bmesh_read(object)?;
    original.attach(&mut expected);
    expected.reorder_edit_elements(&orders[0], &orders[1], &orders[2]);
    let mut state = EditSelection::from_mesh(&expected);
    state.history = vec![[2, 1]];
    state.active_face = Some(1);

    let saved = engine.checkpoint();
    assert!(engine.mesh_reorder_rows(object, &orders, &original)?);
    let reordered = observed(&engine, object)?;
    engine.restore(&saved)?;
    engine.mesh_write_edit_geometry(object, expected, &state, false)?;
    assert_eq!(reordered, observed(&engine, object)?);
    Ok(())
}

/// An operator: a kernel operation and the domain its selection is given in.
fn operators() -> [(Json, usize); 7] {
    [
        (json!({"op":"extrude", "offset":[0, 0, 0.25]}), 2),
        (json!({"op":"extrude", "offset":[0, 0, 0], "individual":true}), 2),
        (json!({"op":"inset", "thickness":0.125}), 2),
        (json!({"op":"delete", "type":"FACE"}), 2),
        (json!({"op":"delete", "type":"VERT"}), 0),
        (json!({"op":"dissolve_faces"}), 2),
        (json!({"op":"subdivide", "cuts":1}), 1),
    ]
}

fn kernel(mut mesh: Mesh, state: EditSelection, (op, domain): &(Json, usize)) -> (Mesh, EditSelection) {
    state.attach(&mut mesh);
    let ids: Vec<usize> = state.domain_ids(*domain).collect();
    let mut op = op.clone();
    op["selection"] = json!({(["verts", "edges", "faces"][*domain]): ids});
    let deletes = op["op"] == "delete";
    let output = mesh.apply_owned(&[op]).unwrap();
    let mut after = EditSelection::from_mesh(&output);
    if deletes {
        after.flags.iter_mut().for_each(|flags| flags.fill(0));
    } else {
        after.reconcile(&output, 4);
    }
    (output, after)
}

/// Run an operator on the neighbourhood of the selection.
fn patched(engine: &mut NativeEngine, object: Handle, op: &(Json, usize)) -> Result<()> {
    let faces = engine.mesh_collection_len(object, "polygons")?;
    let mut patch = engine.mesh_patch(object, [&[], &[], &[]])?.expect("row editable mesh");
    let (mesh, state) = patch.take_input();
    assert!(mesh.faces.len() < faces, "the neighbourhood is part of the mesh");
    let (output, after) = kernel(mesh, state, op);
    assert!(engine.mesh_patch_apply(patch, output, after)?);
    Ok(())
}

/// The same operator through a rewrite of the whole mesh.
fn whole(engine: &mut NativeEngine, object: Handle, op: &(Json, usize)) -> Result<()> {
    let state = engine.mesh_edit_selection(object)?;
    let (output, after) = kernel(engine.bmesh_read(object)?, state, op);
    engine.mesh_write_edit_geometry(object, output, &after, false)
}

fn observed(engine: &NativeEngine, object: Handle) -> Result<(Mesh, EditSelection)> {
    let mut mesh = engine.bmesh_read(object)?;
    mesh.attrs.point_attrs.sort_by(|a, b| a.name.cmp(&b.name));
    mesh.attrs.edge_attrs.sort_by(|a, b| a.name.cmp(&b.name));
    mesh.attrs.face_attrs.sort_by(|a, b| a.name.cmp(&b.name));
    mesh.attrs.corner_attrs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((mesh, engine.mesh_edit_selection(object)?))
}

/// A patched operator now gives what a whole rewrite of the same state gives.
fn assert_patch_matches_whole(engine: &mut NativeEngine, object: Handle) -> Result<()> {
    let op = &operators()[0];
    let before = engine.checkpoint();
    patched(engine, object, op)?;
    let fast = observed(engine, object)?;
    engine.restore(&before)?;
    whole(engine, object, op)?;
    assert_eq!(fast, observed(engine, object)?);
    Ok(())
}

#[test]
fn neighbourhood_edits_match_whole_mesh_rewrites() -> Result<()> {
    for layered in [false, true] {
        let (mut engine, object) = grid()?;
        if layered {
            add_test_layers(&mut engine, object)?;
        }
        for faces in [&[27][..], &[27, 28], &[0]] {
            select(&mut engine, object, faces)?;
            let start = engine.checkpoint();
            for op in operators() {
                engine.restore(&start)?;
                patched(&mut engine, object, &op)?;
                let fast = observed(&engine, object)?;
                engine.restore(&start)?;
                whole(&mut engine, object, &op)?;
                assert_eq!(fast, observed(&engine, object)?, "{op:?} on {faces:?}, layered {layered}");
            }
        }
    }
    Ok(())
}

#[test]
fn repeated_edits_on_one_live_mesh_match_whole_mesh_rewrites() -> Result<()> {
    let ops = operators();
    let chain = [&ops[0], &ops[0], &ops[2], &ops[1], &ops[3]];
    let (mut engine, object) = grid()?;
    select(&mut engine, object, &[27])?;
    let start = engine.checkpoint();
    for op in chain {
        patched(&mut engine, object, op)?;
        assert!(engine.mesh_has_live_edit(object));
    }
    let fast = observed(&engine, object)?;
    engine.restore(&start)?;
    for op in chain {
        whole(&mut engine, object, op)?;
    }
    assert_eq!(fast, observed(&engine, object)?);
    Ok(())
}

#[test]
fn renumbering_edits_keep_the_adjacency_current() -> Result<()> {
    let ops = operators();
    let (mut engine, object) = grid()?;
    for (faces, op) in [(&[27][..], &ops[3]), (&[4, 5], &ops[5]), (&[40], &ops[3]), (&[12], &ops[2])] {
        select(&mut engine, object, faces)?;
        patched(&mut engine, object, op)?;
        let mesh = engine.mesh_target_write(object)?;
        let columns = Columns::load(&engine, mesh)?.expect("row editable mesh");
        let rebuilt = Topology::build(&columns).expect("indexed columns");
        let live = engine.live_meshes[&mesh.old()].topology.as_ref().expect("adjacency kept");
        for vert in 0..columns.counts[0] as u32 {
            assert_eq!(live.faces.row(vert), rebuilt.faces.row(vert), "faces at {vert} after {op:?}");
            assert_eq!(live.edges.row(vert), rebuilt.edges.row(vert), "edges at {vert} after {op:?}");
        }
    }
    Ok(())
}

#[test]
fn undo_discards_the_live_mesh() -> Result<()> {
    let (mut engine, object) = grid()?;
    select(&mut engine, object, &[27])?;
    let before = engine.checkpoint();
    patched(&mut engine, object, &operators()[0])?;
    assert!(engine.mesh_has_live_edit(object));
    engine.restore(&before)?;
    assert!(!engine.mesh_has_live_edit(object));
    assert_patch_matches_whole(&mut engine, object)
}

#[test]
fn leaving_edit_mode_drops_the_live_mesh() -> Result<()> {
    let (mut engine, object) = grid()?;
    select(&mut engine, object, &[27])?;
    patched(&mut engine, object, &operators()[0])?;
    engine.mesh_set_edit_mode(object, 0)?;
    assert!(!engine.mesh_has_live_edit(object));
    engine.mesh_set_edit_mode(object, 1)?;
    assert_patch_matches_whole(&mut engine, object)
}

#[test]
fn edit_mode_round_trip_only_keeps_complete_uv_selection() -> Result<()> {
    use crate::dom::{MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values};
    let names = [
        (".uv_select_vert", Domain::Corner, &[1, 0, 0][..]),
        (".uv_select_edge", Domain::Corner, &[1, 0, 0][..]),
        (".uv_select_face", Domain::Face, &[1][..]),
    ];
    for (count, valid) in [(0, false), (2, false), (3, false), (3, true)] {
        let mut engine = NativeEngine::new()?;
        engine.mesh_upload("Triangle", &[0., 0., 0., 1., 0., 0., 0., 1., 0.], &[0, 1, 2], &[3], false)?;
        let object = engine.find(Kind::Object, "Triangle")?;
        let mesh = engine.ptr(object, "data")?.unwrap();
        engine.mesh_attribute_set(mesh, "UVMap", Domain::Corner, Ty::Float2,
            Values::Floats(&[0., 0., 1., 0., 0., 1.]))?;
        for (name, domain, data) in &names[..count] {
            engine.mesh_attribute_set(mesh, name, *domain, Ty::Bool, Values::Ints(data))?;
        }
        if valid {
            engine.edit(|e| e.int(mesh.key, "flag", 1 << 3))?;
        }
        engine.mesh_set_edit_mode(object, 1)?;
        engine.mesh_finish_edit_uv_selection(object)?;
        engine.mesh_set_edit_mode(object, 0)?;
        for (name, _, data) in names {
            let got = engine.foreach_get_ints(mesh, "attributes", name, 1)?;
            // Blender 5.3.1 writes all-false flags for both missing and partial columns.
            let retained = count == names.len() && (!valid || name == ".uv_select_vert");
            let expected = if retained { data.to_vec() } else { vec![0; data.len()] };
            assert_eq!(got, expected, "{name}, given {count} selection columns and validity {valid}");
        }
    }
    Ok(())
}

#[test]
fn a_foreign_write_discards_the_live_mesh() -> Result<()> {
    let (mut engine, object) = grid()?;
    select(&mut engine, object, &[27])?;
    patched(&mut engine, object, &operators()[0])?;
    let mut co = engine.foreach_get_floats(object, "vertices", "co", 3)?;
    co[0] -= 2.;
    engine.foreach_set_floats(object, "vertices", "co", &co)?;
    assert!(!engine.mesh_has_live_edit(object));
    assert_patch_matches_whole(&mut engine, object)
}

#[test]
fn a_rolled_back_transaction_discards_the_live_mesh() -> Result<()> {
    let (mut engine, object) = grid()?;
    select(&mut engine, object, &[27])?;
    patched(&mut engine, object, &operators()[2])?;
    let before = observed(&engine, object)?;
    let aborted: Result<()> = engine.transaction(|engine| {
        patched(engine, object, &operators()[0])?;
        Err(ShimError::value("abort"))
    });
    assert!(aborted.is_err());
    assert!(!engine.mesh_has_live_edit(object));
    assert_eq!(observed(&engine, object)?, before);
    assert_patch_matches_whole(&mut engine, object)
}

#[test]
fn objects_sharing_a_mesh_share_its_live_mesh() -> Result<()> {
    let ops = operators();
    let (mut engine, object) = grid()?;
    let data = engine.ptr(object, "data")?.unwrap();
    let twin = engine.create_object("Grid twin", Some(data))?;
    engine.set_i32(twin, "mode", 1)?;
    select(&mut engine, object, &[27])?;
    let start = engine.checkpoint();
    patched(&mut engine, object, &ops[0])?;
    assert!(engine.mesh_has_live_edit(twin));
    patched(&mut engine, twin, &ops[2])?;
    assert!(engine.mesh_has_live_edit(object));
    patched(&mut engine, object, &ops[0])?;
    let fast = observed(&engine, twin)?;
    engine.restore(&start)?;
    for op in [&ops[0], &ops[2], &ops[0]] {
        whole(&mut engine, object, op)?;
    }
    assert_eq!(fast, observed(&engine, object)?);
    Ok(())
}
