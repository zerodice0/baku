use super::*;
use crate::native_assets_ops::{self, files::DirectFiles};
use ba_alembic::{Curves, ExportNode, Mesh, Points, Sampling};
use ba_core::dom::ResetSpec;
use glam::{DMat4, DVec3};

fn fixture() -> Vec<u8> {
    let grid = Sampling {
        cycle: 1. / 24.,
        times: vec![1. / 24.],
    };
    let node = |name: &str, parent, transforms, shapes| ExportNode {
        name: name.into(),
        shape_name: name.into(),
        parent,
        transforms,
        hidden: Vec::new(),
        shapes,
        extra_shapes: Vec::new(),
        ..Default::default()
    };
    let mut positions = Vec::new();
    let mut surface = Vec::new();
    let mut topology = Vec::new();
    for f in 1..=10 {
        let (x, z, n) = match f {
            1..=4 => (f64::from(f - 1) * 0.5, f as f32 * 0.25 - 0.25, 0),
            5..=9 => (2. + f64::from(f - 5) * 0.6, 1. + (f - 5) as f32 * 0.2, 1),
            _ => (5., 2., 3),
        };
        positions
            .push(DMat4::from_translation(DVec3::new(x, 1., 2.)) * DMat4::from_rotation_z(x * 0.1));
        surface.push(Geometry::Mesh(Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., z], [0., 1., 0.]],
            counts: vec![4],
            indices: vec![0, 1, 2, 3],
            ..Default::default()
        }));
        topology.push(Geometry::Mesh(Mesh {
            positions: if n == 0 {
                vec![]
            } else {
                vec![
                    [0., 0., 0.],
                    [1., 0., 0.],
                    [1., 1., 0.],
                    [0., 1., 0.],
                    [-1., 1., 0.],
                ][..n + 2]
                    .to_vec()
            },
            counts: vec![3; n],
            indices: (1..=n as u32).flat_map(|i| [0, i, i + 1]).collect(),
            ..Default::default()
        }));
    }
    let points = vec![[0., 0., 0.], [1., 2., 3.], [2., 4., 6.]];
    ba_alembic::encode(
        vec![
            node("Parent", None, positions, vec![]),
            node(
                "Cam",
                Some(0),
                vec![DMat4::from_translation(DVec3::new(1., 2., 3.))],
                vec![Geometry::Camera([
                    37., 3.6, 0., 2.4, 0., 1., 0., 0., 0., 0., 2.8, 10., 0., 1., 0.1, 1000.,
                ])],
            ),
            node("Surface", Some(0), vec![DMat4::IDENTITY], surface),
            node("Topology", None, vec![DMat4::IDENTITY], topology),
            node(
                "Spline",
                None,
                vec![DMat4::IDENTITY],
                vec![Geometry::Curves(Curves {
                    positions: points.clone(),
                    counts: vec![3],
                    basis: [1, 0, 0, 0],
                    ..Default::default()
                })],
            ),
            node(
                "Cloud",
                None,
                vec![DMat4::IDENTITY],
                vec![Geometry::Points(Points {
                    positions: points,
                    ids: vec![0, 1, 2],
                    ..Default::default()
                })],
            ),
        ],
        grid.clone(),
        grid,
        true,
    )
    .unwrap()
}
fn run(engine: &mut NativeEngine, op: &str, params: Value) -> Value {
    native_assets_ops::dispatch(
        &mut NativeContext {
            engine,
            files: &mut DirectFiles,
        },
        op,
        &params,
    )
    .unwrap_or_else(|e| panic!("{op}: {e:?}"))
}
#[test]
fn parity_alembic_native_cache_blender_reference() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let scratch = tempfile::tempdir_in(exe.parent().unwrap())?;
    // With the interop fixture present, the same assertions exercise stock Blender's writer.
    // The default path is self-contained for unit tests and source distributions.
    let interop = std::env::var_os("BAKU_TEST_ALEMBIC_INTEROP").map(PathBuf::from);
    let root = interop.as_deref().unwrap_or(scratch.path());
    let input = root.join("stock.abc");
    if interop.is_none() {
        std::fs::write(&input, fixture())?;
    }
    let saved = root.join("baku.blend");
    let out = root.join("baku.abc");
    let bytes = ResetSpec {
        factory: true,
        ..Default::default()
    }
    .encode()?;
    let mut engine = NativeEngine::from_bytes(&bytes)?;
    let status = run(&mut engine, "asset.import", json!({"path":input}));
    assert!(
        status["warnings"].as_array().unwrap().is_empty(),
        "{status}"
    );
    assert_eq!(engine.items(Kind::CacheFile).len(), 1);
    let cam = engine.find(Kind::Object, "Cam")?;
    let parent = engine.find(Kind::Object, "Parent")?;
    assert_eq!(engine.ptr(cam, "parent")?, Some(parent));
    let saved_names = status["objects"].clone();
    // Save and reopen to verify the sequence constraint and CacheFile pointers survive serialization.
    engine.save(&saved)?;
    let mut engine = NativeEngine::open(&saved)?;
    let mut measurements = Vec::new();
    for (frame, x, z, n, f) in [
        (1, 1., 0., 0, 0),
        (5, 2.5827279, 1., 3, 1),
        (10, 4.9187317, 2., 5, 3),
    ] {
        engine.frame_set(frame)?;
        engine.depsgraph_update()?;
        let cam = engine.find(Kind::Object, "Cam")?;
        let matrix = engine.get_json(cam, "matrix_world")?;
        assert!((matrix[12].as_f64().unwrap() - x).abs() < 1e-5, "{matrix}");
        let surf = engine.find(Kind::Object, "Surface")?;
        let topo = engine.find(Kind::Object, "Topology")?;
        let mut warnings = Vec::new();
        let surface = engine.evaluated_polygon_mesh(surf, &mut warnings)?.unwrap();
        let topo = engine.evaluated_polygon_mesh(topo, &mut warnings)?.unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(surface.positions[2], [1., 1., z]);
        assert_eq!((topo.positions.len(), topo.face_count()), (n, f));
        measurements.push(json!({"frame":frame,"camera_x":matrix[12],"surface_z":surface.positions[2][2],"vertices":n,"faces":f}));
    }
    if interop.is_some() {
        std::fs::write(
            root.join("baku-eval.json"),
            serde_json::to_vec_pretty(&measurements)?,
        )?;
    }
    let status = run(
        &mut engine,
        "asset.export",
        json!({"path":out,"objects":saved_names,"start":1,"end":10,"vcolors":true}),
    );
    assert!(
        status["warnings"].as_array().unwrap().is_empty(),
        "{status}"
    );
    let bytes = ba_alembic::read_file(&out)?;
    let archive = Archive::parse(&bytes)?;
    let obj = archive.children(archive.object("/Topology")?)?[0];
    let last = archive.geometry(obj, 10. / 24., true, None)?;
    let Geometry::Mesh(last) = last.geometry else {
        panic!("Topo schema is not a mesh")
    };
    assert_eq!((last.positions.len(), last.counts.len()), (5, 3));
    Ok(())
}
