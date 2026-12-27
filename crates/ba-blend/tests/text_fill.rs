//! Text and filled curves give the mesh Blender 5.3 evaluates for them.
//! `tests/fixtures/text_fill` holds the scene Blender saved and the positions
//! and faces of its `to_mesh()` for each object.

use ba_blend::codec::Blend;
use std::collections::BTreeMap;

#[derive(serde::Deserialize)]
struct Expected {
    positions: Vec<[f32; 3]>,
    faces: Vec<Vec<i32>>,
}

#[test]
fn text_and_filled_curves_match_blender() {
    let file = Blend::parse(include_bytes!("fixtures/text_fill/scene.blend")).unwrap();
    let mut expected: BTreeMap<String, Expected> =
        serde_json::from_str(include_str!("fixtures/text_fill/expected.json")).unwrap();
    // The retyped text comes after the original, so that it reuses characters.
    let mut objects: Vec<_> = file.ids("OB").collect();
    objects.sort_by_key(|o| o.id_name().to_owned() == "retyped");
    for object in objects {
        let data = object.ptr("data");
        let name = file.get(data).unwrap().id_name().to_owned();
        let Some(want) = expected.remove(&name) else {
            continue;
        };
        let mesh = if object.int("type") == 4 {
            ba_blend::font::tessellate(&file, object.old(), None, None)
        } else {
            ba_blend::curves::tessellate(&file, data)
        }
        .unwrap();
        assert_eq!(mesh.positions.len(), want.positions.len(), "{name} vertices");
        for (i, (got, want)) in mesh.positions.iter().zip(&want.positions).enumerate() {
            let near = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 3e-5);
            assert!(near, "{name} vertex {i}: {got:?} != {want:?}");
        }
        let faces: Vec<&[i32]> = mesh
            .face_offsets
            .windows(2)
            .map(|w| &mesh.corner_verts[w[0] as usize..w[1] as usize])
            .collect();
        assert_eq!(faces, want.faces, "{name} faces");
    }
    assert!(expected.is_empty(), "objects missing from the scene: {:?}", expected.keys());
}
