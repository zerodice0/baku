use super::*;

fn node(
    name: &str,
    parent: Option<usize>,
    transforms: Vec<DMat4>,
    shapes: Vec<Geometry>,
) -> ExportNode {
    ExportNode {
        name: name.into(),
        shape_name: name.into(),
        parent,
        transforms,
        hidden: Vec::new(),
        shapes,
        extra_shapes: Vec::new(),
        ..Default::default()
    }
}
fn sampling() -> Sampling {
    Sampling {
        cycle: 1. / 24.,
        times: vec![1. / 24.],
    }
}

#[test]
fn repeated_alembic_shape_reuses_bytes_without_changing_sample_tracks() -> Result<()> {
    let geometry = Geometry::Mesh(Mesh {
        positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        indices: vec![0, 1, 2],
        counts: vec![3],
        uv: Some(Attribute {
            name: "UV".into(),
            extent: 2,
            scope: Scope::FaceVarying,
            interpretation: "vector".into(),
            values: Values::Floats(vec![0., 0., 1., 0., 0., 1.]),
        }),
        face_sets: vec![("Surface".into(), vec![0])],
        ..Default::default()
    });
    let mut node = node("Surface", None, vec![DMat4::IDENTITY], Vec::new());
    let mut writer = Encoder::new(std::io::Cursor::new(Vec::new()), true)?;
    writer.push(&mut node.stream, &geometry)?;
    assert!(node.stream.repeat_last()?);
    let (encoded, _) = writer.finish(vec![node.clone()], sampling(), sampling())?;
    node.stream = Default::default();
    node.shapes = vec![geometry.clone(), geometry];
    let expected = encode(vec![node], sampling(), sampling(), true)?;
    assert_eq!(encoded.into_inner(), expected);
    Ok(())
}

#[test]
fn parity_alembic_stock_hierarchy_topology_and_attributes() -> Result<()> {
    // Blender 5.3.1 fixture: Parent keys (x,z-angle) = (0,0),(2,0.2),(5,0.5),
    // Cam local location (1,2,3); corner 2 of Surface deforms from z=0 to z=2.
    let camera = [
        37., 3.6, 0., 2.4, 0., 1., 0., 0., 0., 0., 2.8, 10., 0., 1., 0.1, 1000.,
    ];
    let points = vec![[0., 0., 0.], [1., 2., 3.], [2., 4., 6.]];
    let mut transforms = Vec::new();
    let mut deformed = Vec::new();
    let mut topology = Vec::new();
    for f in 1..=10 {
        let (x, z, n) = if f < 5 {
            (f64::from(f - 1) / 2., f32::from((f - 1) as u8) / 4., 0)
        } else if f < 10 {
            (
                2. + f64::from(f - 5) * 0.6,
                1. + f32::from((f - 5) as u8) * 0.2,
                1,
            )
        } else {
            (5., 2., 3)
        };
        transforms
            .push(DMat4::from_translation(DVec3::new(x, 1., 2.)) * DMat4::from_rotation_z(x * 0.1));
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., z], [0., 1., 0.]],
            counts: vec![4],
            indices: vec![0, 1, 2, 3],
            uv: Some(Attribute {
                name: "SurfaceUV".into(),
                scope: Scope::FaceVarying,
                interpretation: "vector".into(),
                extent: 2,
                values: Values::Floats(vec![0., 0., 1., 0., 0., 1., 1., 1.]),
            }),
            attributes: vec![Attribute {
                name: "Tint".into(),
                scope: Scope::FaceVarying,
                interpretation: "rgba".into(),
                extent: 4,
                values: Values::Floats(
                    (0..4)
                        .flat_map(|i| [i as f32 / 4., 0.5, 0.25, 1.])
                        .collect(),
                ),
            }],
            ..Default::default()
        };
        deformed.push(Geometry::Mesh(mesh));
        topology.push(Geometry::Mesh(Mesh {
            positions: if n == 0 {
                vec![]
            } else {
                (0..n + 2).map(|i| [i as f32, 0., 0.]).collect()
            },
            counts: vec![3; n],
            indices: (1..=n as u32).flat_map(|i| [0, i, i + 1]).collect(),
            ..Default::default()
        }));
    }
    let bytes = encode(
        vec![
            node("Parent", None, transforms, vec![]),
            node(
                "Cam",
                Some(0),
                vec![DMat4::from_translation(DVec3::new(1., 2., 3.))],
                vec![Geometry::Camera(camera)],
            ),
            node("Surface", Some(0), vec![DMat4::IDENTITY], deformed),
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
                    positions: points.clone(),
                    ids: vec![0, 1, 2],
                    ..Default::default()
                })],
            ),
        ],
        sampling(),
        sampling(),
        true,
    )?;
    let archive = Archive::parse(&bytes)?;
    let at = |path: &str, t: f64| -> Result<Geometry> {
        Ok(archive
            .geometry(archive.object(path)?, t, true, None)?
            .geometry)
    };
    for (f, camera_x, z, verts, faces) in [
        (1, 1., 0., 0, 0),
        (5, 2.5827279090881348, 1., 3, 1),
        (10, 4.918731689453125, 2., 5, 3),
    ] {
        let t = f64::from(f) / 24.;
        let p = archive.transform("/Parent", t, false, 1.)?;
        let c = archive.transform("/Parent/Cam/Cam", t, true, 1.)?;
        assert!(((p.matrix * c.matrix).w_axis.x - camera_x).abs() < 1e-5);
        let Geometry::Camera(cam) = at("/Parent/Cam/Cam", t)? else {
            panic!("camera")
        };
        assert_eq!(cam[0], 37.);
        let Geometry::Mesh(m) = at("/Parent/Surface/Surface", t)? else {
            panic!("surface")
        };
        assert_eq!(m.positions[2], [1., 1., z]);
        assert_eq!(m.indices, vec![0, 1, 2, 3]);
        assert_eq!(
            m.uv.unwrap().values,
            Values::Floats(vec![0., 0., 1., 0., 0., 1., 1., 1.])
        );
        assert_eq!(
            m.attributes[0].values,
            Values::Floats(vec![
                0., 0.5, 0.25, 1., 0.25, 0.5, 0.25, 1., 0.5, 0.5, 0.25, 1., 0.75, 0.5, 0.25, 1.
            ])
        );
        let Geometry::Mesh(m) = at("/Topology/Topology", t)? else {
            panic!("topology")
        };
        assert_eq!((m.positions.len(), m.counts.len()), (verts, faces));
        let Geometry::Curves(c) = at("/Spline/Spline", t)? else {
            panic!("curves")
        };
        assert_eq!(c.positions, points);
        let Geometry::Points(p) = at("/Cloud/Cloud", t)? else {
            panic!("points")
        };
        assert_eq!(p.positions, points);
    }
    Ok(())
}

#[test]
fn parity_alembic_rejects_hdf5_offsets_and_truncated_input() -> Result<()> {
    assert!(
        matches!(Archive::parse(b"\x89HDF\r\n\x1a\n"),Err(Error::Unsupported(msg)) if msg.contains("HDF5"))
    );
    let bytes = encode(
        vec![node("Empty", None, vec![DMat4::IDENTITY], vec![])],
        sampling(),
        sampling(),
        true,
    )?;
    let mut corrupt = bytes.clone();
    corrupt[8..16].copy_from_slice(&(u64::MAX >> 1).to_le_bytes());
    assert!(Archive::parse(&corrupt).is_err());
    let root = u64::from_le_bytes(bytes[8..16].try_into().unwrap()) as usize;
    let mut oversized = bytes.clone();
    oversized[root..root + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(Archive::parse(&oversized).is_err());
    assert!(Archive::parse(&bytes[..bytes.len() - 1]).is_err());
    Ok(())
}
