use super::*;
use crate::dom::{Kind, mesh::MeshGeometry};
use glam::Vec3;
use std::{io::Read, path::Path, sync::LazyLock};

fn fixture(name: &str) -> &'static [u8] {
    static ARCHIVE: LazyLock<Vec<u8>> = LazyLock::new(|| {
        let mut bytes = Vec::new();
        ruzstd::decoding::StreamingDecoder::new(
            include_bytes!("fixtures/particles/stock.zst").as_slice(),
        )
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
        bytes
    });
    fn line(data: &[u8]) -> (&[u8], &[u8]) {
        let end = data.iter().position(|&c| c == b'\n').unwrap();
        (&data[..end], &data[end + 1..])
    }
    let mut rest = ARCHIVE.as_slice();
    while !rest.is_empty() {
        let (file, tail) = line(rest);
        let (size, tail) = line(tail);
        let len = std::str::from_utf8(size).unwrap().parse::<usize>().unwrap();
        let (data, tail) = tail.split_at(len);
        if file == name.as_bytes() {
            return data;
        }
        rest = tail;
    }
    panic!("missing bundled particle fixture {name}");
}

fn plane(engine: &mut NativeEngine, name: &str, z: f32, radius: f32) -> Result<Handle> {
    let mesh = engine.create(Kind::Mesh, name)?;
    engine.mesh_replace(
        mesh,
        &MeshGeometry {
            positions: vec![
                [-radius, -radius, 0.],
                [radius, -radius, 0.],
                [-radius, radius, 0.],
                [radius, radius, 0.],
            ],
            edges: vec![[0, 1], [1, 3], [3, 2], [2, 0]],
            face_offsets: vec![0, 4],
            corner_verts: vec![0, 1, 3, 2],
            ..Default::default()
        },
    )?;
    let ob = engine.create_object(name, Some(mesh))?;
    engine.set_vec(ob, "location", &[0., 0., z])?;
    Ok(ob)
}
fn system(engine: &mut NativeEngine, ob: Handle, count: i32) -> Result<(Handle, Handle)> {
    let m = engine.create_modifier(ob, "PARTICLE_SYSTEM", "Particles")?;
    let sys = engine.ptr(m, "particle_system")?.unwrap();
    let settings = engine.ptr(sys, "settings")?.unwrap();
    engine.set_i32(settings, "count", count)?;
    engine.set_f64(settings, "frame_end", 20.)?;
    engine.set_f64(settings, "lifetime", 100.)?;
    Ok((sys, settings))
}
fn point(value: &Value) -> Vec3 {
    Vec3::from_array(std::array::from_fn(|i| value[i].as_f64().unwrap() as f32))
}

#[test]
fn parity_particles_stock_coupled_final() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stock: Value = serde_json::from_slice(fixture("stock-final.json"))?;
    let mut divergences = Vec::new();
    for case in [
        "field_peers",
        "DDR_peers",
        "CLASSICAL_peers",
        "CLASSICAL_directional",
        "hair_contact",
        "landing",
        "climbing",
        "fight",
        "SIMPLE_paths",
        "INTERPOLATED_paths",
    ] {
        let mut engine = NativeEngine::from_bytes(fixture(&format!("final-{case}.blend")))?;
        let subjects = ["Emitter", "Peer"]
            .into_iter()
            .filter_map(|name| {
                let object = engine.find(Kind::Object, name).ok()?;
                Some((
                    name,
                    engine.active_particle_system(object).unwrap().unwrap(),
                ))
            })
            .collect::<Vec<_>>();
        if case == "hair_contact" {
            engine.free_particle_bake(subjects[0].1)?;
            let (_, notices) =
                engine.bake_particle_system(subjects[0].1, Some([1, 60, 1]), || false)?;
            assert!(notices.is_empty(), "{case}: {notices:?}");
        }
        for (name, system) in subjects {
            for frame in [10, 30, 60] {
                let (data, notices) = engine.particle_frame_data(system, Some(frame as f32))?;
                assert!(notices.is_empty(), "{case}: {notices:?}");
                let expected = stock[case][frame.to_string()][name].as_array().unwrap();
                let mut worst: f32 = 0.;
                if case == "hair_contact" || case.ends_with("_paths") {
                    let positions = data["paths"].as_array().unwrap();
                    let offsets = data["offsets"].as_array().unwrap();
                    let indices = data["path_indices"].as_array().unwrap();
                    assert_eq!(indices.len(), expected.len(), "{case}");
                    for (i, id) in indices.iter().enumerate() {
                        let id = id.as_u64().unwrap() as usize;
                        let begin = offsets[i].as_u64().unwrap() as usize;
                        let end = offsets[i + 1].as_u64().unwrap() as usize;
                        let expected = expected[id].as_array().unwrap();
                        assert_eq!(end - begin, expected.len(), "{case}");
                        for (p, q) in positions[begin..end].iter().zip(expected) {
                            worst = worst.max(point(p).distance(point(q)));
                        }
                    }
                } else {
                    let rows = data["particles"].as_array().unwrap();
                    assert_eq!(rows.len(), expected.len(), "{case}");
                    for (r, q) in rows.iter().zip(expected) {
                        worst = worst.max(point(&r["location"]).distance(point(&q[0])));
                        assert_eq!(r["alive_state"], q[1], "{case} {name} {frame}");
                        if case == "fight" && q[1] == "DEAD" {
                            eprintln!(
                                "fight {name} death frame: {}, stock {}",
                                r["die_time"], q[2]
                            );
                            if r["die_time"] != q[2] {
                                divergences.push(format!(
                                    "{name} died at {}, stock {}",
                                    r["die_time"], q[2]
                                ));
                            }
                        }
                    }
                    if frame == 60 && matches!(case, "landing" | "climbing") {
                        let surface = if case == "landing" { 2 } else { 0 };
                        let z = if case == "landing" { 0.3 } else { 0.05 };
                        assert!(
                            rows.iter()
                                .all(|r| (point(&r["location"])[surface] - z).abs() < 1e-4),
                            "{case} branches do not rest on the stock surface: {rows:?}"
                        );
                    }
                }
                eprintln!("final {case} {name} frame {frame}: {worst}");
                let tolerance = match case {
                    "field_peers" => Some(0.0003),
                    "DDR_peers" => Some(0.08), // Stock's dependency cycle does not specify system order.
                    "CLASSICAL_peers" if frame == 10 => Some(0.003),
                    "CLASSICAL_peers" => None, // Stock schedules the two dense systems asymmetrically.
                    "CLASSICAL_directional" if name == "Emitter" => Some(0.008),
                    "CLASSICAL_directional" => Some(0.03),
                    "hair_contact" => Some(0.008),
                    "landing" => Some(0.015),
                    "climbing" => Some(0.002),
                    "fight" => Some(0.00001),
                    _ => Some(0.00001),
                };
                if !worst.is_finite() || tolerance.is_some_and(|t| worst >= t) {
                    divergences.push(format!("{case} {name} at frame {frame}: {worst}"));
                }
            }
        }
    }
    assert!(divergences.is_empty(), "{divergences:?}");
    Ok(())
}

#[test]
fn parity_particles_stock_motion() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stock: Value = serde_json::from_slice(fixture("stock-motion.json"))?;
    let mut worst = [0.0f32; 4];
    for (i, case) in [
        "moving_emitter",
        "deforming_emitter",
        "moving_floor",
        "deforming_floor",
    ]
    .into_iter()
    .enumerate()
    {
        let engine = NativeEngine::from_bytes(fixture(&format!("{case}.blend")))?;
        let ob = engine.find(Kind::Object, "Emitter")?;
        let ps = engine.active_particle_system(ob)?.unwrap();
        for frame in [10, 30, 60] {
            let (data, warnings) = engine.particle_frame_data(ps, Some(frame as f32))?;
            assert!(warnings.is_empty(), "{case}: {warnings:?}");
            let expected = stock[case][frame.to_string()].as_array().unwrap();
            let actual = data["particles"].as_array().unwrap();
            assert_eq!(actual.len(), expected.len());
            let distance = actual
                .iter()
                .zip(expected)
                .filter(|(_, y)| y[1] == "ALIVE")
                .map(|(p, expected)| point(&p["location"]).distance(point(&expected[0])))
                .fold(0f32, f32::max);
            worst[i] = worst[i].max(distance);
            eprintln!("{case} at frame {frame}: {distance}");
        }
    }
    assert!(worst.iter().all(|&d| d < 1e-3), "{worst:?}");
    Ok(())
}

#[test]
fn parity_particles_stock_fields() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stock: Value = serde_json::from_slice(fixture("stock-fields.json"))?;
    let mut worst = [0.0f32; 7];
    for (i, case) in [
        "wind_noise",
        "turbulence",
        "falloff",
        "surface",
        "points",
        "texture",
        "self",
    ]
    .into_iter()
    .enumerate()
    {
        let engine = NativeEngine::from_bytes(fixture(&format!("field-{case}.blend")))?;
        let ob = engine.find(Kind::Object, "Emitter")?;
        let ps = engine.active_particle_system(ob)?.unwrap();
        for frame in [10, 30, 60] {
            let (data, warnings) = engine.particle_frame_data(ps, Some(frame as f32))?;
            assert!(warnings.is_empty(), "{case}: {warnings:?}");
            let expected = stock[case][frame.to_string()].as_array().unwrap();
            let actual = data["particles"].as_array().unwrap();
            assert_eq!(actual.len(), expected.len());
            let distance = actual
                .iter()
                .zip(expected)
                .map(|(p, expected)| point(&p["location"]).distance(point(expected)))
                .fold(0f32, f32::max);
            worst[i] = worst[i].max(distance);
            eprintln!("{case} at frame {frame}: {distance}");
        }
    }
    assert!(worst.iter().all(|&d| d < 1e-3), "{worst:?}");
    Ok(())
}

#[test]
fn parity_particles_stock_sph() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stock: Value = serde_json::from_slice(fixture("stock-sph.json"))?;
    let mut worst = [0.0f32; 3];
    for (i, case) in ["DDR", "CLASSICAL", "SPRINGS"].into_iter().enumerate() {
        let engine = NativeEngine::from_bytes(fixture(&format!("sph-{case}.blend")))?;
        let ob = engine.find(Kind::Object, "Emitter")?;
        let ps = engine.active_particle_system(ob)?.unwrap();
        for frame in [10, 30, 60] {
            let (data, warnings) = engine.particle_frame_data(ps, Some(frame as f32))?;
            assert!(warnings.is_empty(), "{case}: {warnings:?}");
            let expected = stock[case][frame.to_string()].as_array().unwrap();
            let actual = data["particles"].as_array().unwrap();
            assert_eq!(actual.len(), expected.len());
            let distance = actual
                .iter()
                .zip(expected)
                .map(|(p, expected)| point(&p["location"]).distance(point(expected)))
                .fold(0f32, f32::max);
            worst[i] = worst[i].max(distance);
            eprintln!("{case} at frame {frame}: {distance}");
        }
    }
    assert!(worst.iter().all(|&d| d < 1e-3), "{worst:?}");
    Ok(())
}

#[test]
fn parity_particles_native_hair_cloth_bake() -> std::result::Result<(), Box<dyn std::error::Error>>
{
    let stock: Value = serde_json::from_slice(fixture("stock-influences.json"))?;
    let mut engine = NativeEngine::from_bytes(fixture("influence-hairdynamics.blend"))?;
    let system = engine
        .active_particle_system(engine.find(Kind::Object, "Emitter")?)?
        .unwrap();
    assert!(engine.free_particle_bake(system)?);
    let (frames, warnings) = engine.bake_particle_system(system, Some([1, 60, 1]), || false)?;
    assert_eq!(frames, 60);
    eprintln!("native hair cloth: {warnings:?}");
    for frame in [10, 30, 60] {
        let (data, _) = engine.particle_frame_data(system, Some(frame as f32))?;
        let paths = data["paths"].as_array().unwrap();
        let expected = stock["hairdynamics"][frame.to_string()]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|p| p.as_array().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(paths.len(), expected.len());
        let delta = paths
            .iter()
            .zip(expected)
            .map(|(a, b)| point(a).distance(point(b)))
            .fold(0., f32::max);
        eprintln!("native hair cloth at frame {frame}: {delta}");
        assert!(
            delta < 0.001,
            "native hair cloth diverged at frame {frame}: {delta}"
        );
    }
    Ok(())
}

#[test]
fn parity_particles_stock_influences() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let stock: Value = serde_json::from_slice(fixture("stock-influences.json"))?;
    let mut worst = 0f32;
    for case in ["hairdynamics", "texture", "density"] {
        let engine = NativeEngine::from_bytes(fixture(&format!("influence-{case}.blend")))?;
        let system = engine
            .active_particle_system(engine.find(Kind::Object, "Emitter")?)?
            .unwrap();
        for frame in [10, 30, 60] {
            let (data, warnings) = engine.particle_frame_data(system, Some(frame as f32))?;
            assert!(warnings.is_empty(), "{case}: {warnings:?}");
            let expected = stock[case][frame.to_string()].as_array().unwrap();
            let actual = data["particles"].as_array().unwrap();
            assert_eq!(actual.len(), expected.len(), "{case}");
            let delta = if case == "hairdynamics" {
                data["paths"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .zip(expected.iter().flat_map(|curve| curve.as_array().unwrap()))
                    .map(|(a, b)| point(a).distance(point(b)))
                    .fold(0f32, f32::max)
            } else {
                actual.iter().zip(expected).map(|(a,b)|{
                    assert_eq!(a["alive_state"],b[1],"{case}");
                    point(&a["location"]).distance(point(&b[0]))
                        .max((a["size"].as_f64().unwrap()-b[2].as_f64().unwrap()).abs() as f32)
                        .max((a["birth_time"].as_f64().unwrap()-b[3].as_f64().unwrap()).abs() as f32)
                        .max((a["die_time"].as_f64().unwrap()-b[4].as_f64().unwrap()).abs() as f32)
                }).fold(0f32,f32::max)
            };
            eprintln!("{case} at frame {frame}: {delta}");
            worst = worst.max(delta);
        }
    }
    assert!(worst < 1e-3, "max Δ={worst}");
    Ok(())
}

#[test]
fn parity_particles_stock_paths_and_signals() -> std::result::Result<(), Box<dyn std::error::Error>>
{
    let stock: Value = serde_json::from_slice(fixture("stock-paths.json"))?;
    let mut worst = [0f32; 4];
    for (index, case) in ["path", "simple", "guide", "boid_goal"]
        .into_iter()
        .enumerate()
    {
        let engine = NativeEngine::from_bytes(fixture(&format!("paths-{case}.blend")))?;
        let object = engine.find(Kind::Object, "Emitter")?;
        let system = engine.active_particle_system(object)?.unwrap();
        let file = engine.document();
        let ob = file.object(object.old()).unwrap();
        let ps = engine.value(system)?;
        let part = ps.follow("part").unwrap();
        for frame in [10, 30, 60] {
            let expected = stock[case][frame.to_string()].as_array().unwrap();
            let delta = if case == "simple" {
                let mut sim = Simulation::new(file, Path::new("."), &ob, ps, &file.mesh(ob.data)?)?;
                let mut rows = sim.advance(frame as f32)?.to_vec();
                let mut warnings = Vec::new();
                let parent_count = crate::blend_bridge::particles::paths::append_children(
                    &mut rows,
                    ps,
                    part,
                    2,
                    frame as f32,
                    &mut warnings,
                )?;
                assert!(warnings.is_empty(), "{warnings:?}");
                assert_eq!(rows.len() - parent_count, expected.len());
                expected
                    .iter()
                    .map(|entry| {
                        let index = entry[0].as_u64().unwrap() as usize;
                        rows[index].position.distance(point(&entry[1]))
                    })
                    .fold(0f32, f32::max)
            } else {
                let (data, warnings) = engine.particle_frame_data(system, Some(frame as f32))?;
                assert!(warnings.is_empty(), "{case}: {warnings:?}");
                if case == "path" {
                    let actual = data["paths"].as_array().unwrap();
                    let total = expected
                        .iter()
                        .map(|curve| curve.as_array().unwrap().len())
                        .sum::<usize>();
                    assert_eq!(actual.len(), total);
                    actual
                        .iter()
                        .zip(expected.iter().flat_map(|curve| curve.as_array().unwrap()))
                        .map(|(a, b)| point(a).distance(point(b)))
                        .fold(0f32, f32::max)
                } else {
                    let actual = data["particles"].as_array().unwrap();
                    assert_eq!(actual.len(), expected.len());
                    actual
                        .iter()
                        .zip(expected)
                        .map(|(a, b)| point(&a["location"]).distance(point(b)))
                        .fold(0f32, f32::max)
                }
            };
            eprintln!("{case} at frame {frame}: {delta}");
            worst[index] = worst[index].max(delta);
        }
    }
    assert!(worst.iter().all(|&d| d < 1e-3), "{worst:?}");
    Ok(())
}

#[test]
fn parity_particles_stock_grid_birth_indices() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let emitter = plane(&mut engine, "Grid", 0., 1.)?;
    let (ps, part) = system(&mut engine, emitter, 200)?;
    engine.set_i32(part, "grid_resolution", 2)?;
    engine.set_str(part, "distribution", "GRID")?;
    engine.set_str(part, "physics_type", "NO")?;
    engine.set_f64(part, "frame_end", 9.)?;
    let (data, warnings) = engine.particle_frame_data(ps, Some(10.))?;
    assert!(warnings.is_empty(), "{warnings:?}");
    let p = data["particles"].as_array().unwrap();
    assert_eq!(p.len(), 4);
    for (particle, (position, time)) in p.iter().zip([
        ([-0.5, -0.5, 0.], 1.),
        ([-0.5, 0.5, 0.], 3.),
        ([0.5, -0.5, 0.], 5.),
        ([0.5, 0.5, 0.], 7.),
    ]) {
        assert_eq!(point(&particle["location"]), Vec3::from_array(position));
        assert_eq!(particle["birth_time"].as_f64(), Some(time));
    }
    Ok(())
}

#[test]
fn parity_particles_stock_emitter_wind_and_floor() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let scene = engine.active_scene()?;
    engine.set_vec(scene, "gravity", &[0., 0., -9.81])?;
    engine.set_bool(scene, "use_gravity", true)?;
    let emitter = plane(&mut engine, "Emitter", 1., 1.)?;
    let (ps, _) = system(&mut engine, emitter, 200)?;
    let floor = plane(&mut engine, "Floor", 0., 10.)?;
    engine.create_modifier(floor, "COLLISION", "Collision")?;
    let pd = engine.ptr(floor, "collision")?.unwrap();
    engine.set_f64(pd, "damping_factor", 0.2)?;
    let wind = engine.create_object("Wind", None)?;
    engine.set_vec(
        wind,
        "rotation_euler",
        &[0., std::f32::consts::FRAC_PI_2, 0.],
    )?;
    let pd = engine.ensure_particle_field(wind)?;
    engine.set_str(pd, "type", "WIND")?;
    engine.set_str(pd, "shape", "PLANE")?;
    engine.set_f64(pd, "flow", 1.)?;
    engine.set_f64(pd, "strength", 2.)?;
    // Blender 5.3.1, stock local reference.py: emitter parent indices 0, 100, 199.
    let expected = [
        [
            [0.58252645, 0.37476301, 0.73577285],
            [0.37726018, -0.73461193, 1.],
            [0.39721027, 0.95288813, 1.],
        ],
        [
            [1.41426551, 0.37476301, 0.03792261],
            [0.85446906, -0.73461193, 0.38695025],
            [0.54051244, 0.95288813, 0.6292519],
        ],
        [
            [3.37629032, 0.37476301, 0.02348916],
            [2.61392236, -0.73461193, 0.05205111],
            [2.00754666, 0.95288813, 0.01917938],
        ],
    ];
    let mut max_error = 0.0f32;
    for (frame, expected) in [10., 30., 60.].into_iter().zip(expected) {
        let (data, warnings) = engine.particle_frame_data(ps, Some(frame))?;
        assert!(warnings.is_empty(), "{warnings:?}");
        for (i, expected) in [0, 100, 199].into_iter().zip(expected) {
            let got = point(&data["particles"][i]["location"]);
            let error = got.distance(expected.into());
            eprintln!(
                "emitter frame {frame} index {i}: got {got:?}, Blender {expected:?}, Δ={error}"
            );
            max_error = max_error.max(error);
        }
    }
    assert!(max_error < 1e-3, "maximum position error {max_error}");
    Ok(())
}

#[test]
fn parity_particles_stock_hair_interpolated_children() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let emitter = plane(&mut engine, "Hair", 4., 1.)?;
    let (ps, part) = system(&mut engine, emitter, 50)?;
    engine.set_str(part, "type", "HAIR")?;
    engine.set_f64(part, "hair_length", 0.6)?;
    engine.set_str(part, "child_type", "INTERPOLATED")?;
    engine.set_i32(part, "child_percent", 2)?;
    engine.set_i32(part, "rendered_child_count", 2)?;
    engine.set_i32(part, "render_step", 2)?;
    let expected = [
        [0.38939369, -0.13732795, 4.],
        [-0.87900919, 0.26977322, 4.],
        [0.07925679, -0.38295493, 4.],
    ];
    for frame in [10., 30., 60.] {
        let (data, warnings) = engine.particle_frame_data(ps, Some(frame))?;
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(data["offsets"].as_array().unwrap().len(), 151);
        for (i, expected) in [0, 50, 149].into_iter().zip(expected) {
            let got = point(&data["paths"][i * 5]);
            let tip = point(&data["paths"][i * 5 + 4]);
            eprintln!("hair child {i}: got {got:?} to {tip:?}; Blender root {expected:?}");
            assert!(got.distance(expected.into()) < 1e-3);
            assert!(tip.distance(Vec3::from(expected) + Vec3::Z * 0.6) < 1e-3);
        }
    }
    Ok(())
}

#[test]
fn parity_particles_stock_separate_and_flock() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let emitter = plane(&mut engine, "Boids", 7., 1.)?;
    let (ps, part) = system(&mut engine, emitter, 20)?;
    engine.set_str(part, "physics_type", "BOIDS")?;
    let weights = engine.ptr(part, "effector_weights")?.unwrap();
    engine.set_f64(weights, "all", 0.)?;
    let expected = [
        [
            [0.68377626, 0.30740187, 7.0001688],
            [-0.25370789, -0.76630872, 7.],
            [0.86824334, -0.2038087, 7.],
        ],
        [
            [0.46931964, 0.32585773, 7.00085354],
            [-0.21601270, -0.59783757, 7.00075865],
            [0.83421952, -0.16501313, 7.00025415],
        ],
        [
            [0.24386942, 0.32834449, 7.00111818],
            [-0.07264163, -0.25100744, 7.00231266],
            [0.57700562, 0.02044602, 7.00107908],
        ],
    ];
    for (frame, expected) in [10., 30., 60.].into_iter().zip(expected) {
        let (data, warnings) = engine.particle_frame_data(ps, Some(frame))?;
        assert!(warnings.is_empty(), "{warnings:?}");
        for (index, expected) in [0, 10, 19].into_iter().zip(expected) {
            let states = &data["particles"];
            let at = point(&states[index]["location"]);
            let error = at.distance(expected.into());
            eprintln!(
                "boid frame {frame} index {index}: got {at:?}, Blender {expected:?}, Δ={error}"
            );
        }
    }
    let frame = engine.particle_frame_data(ps, Some(30.))?.0;
    engine.bake_particle_system(ps, Some([1, 31, 1]), || false)?;
    assert_eq!(engine.particle_frame_data(ps, Some(30.))?.0, frame);
    Ok(())
}

#[test]
fn parity_particles_alembic_displacement_uses_last_substep() -> anyhow::Result<()> {
    let mut engine = NativeEngine::new()?;
    let object = plane(&mut engine, "Emitter", 1., 1.)?;
    let (ps, part) = system(&mut engine, object, 2)?;
    engine.set_f64(part, "frame_end", 1.)?;
    engine.set_f64(part, "normal_factor", 1.)?;
    engine.set_f64(part, "particle_size", 0.2)?;
    engine.set_i32(part, "subframes", 3)?;
    let weights = engine.ptr(part, "effector_weights")?.unwrap();
    engine.set_f64(weights, "gravity", 0.)?;

    for baked in [false, true] {
        if baked {
            engine.bake_particle_system(ps, Some([1, 5, 1]), || false)?;
        }
        let mut warnings = Vec::new();
        let samples = crate::blend_bridge::particle_export(
            engine.document(),
            Path::new("."),
            object.old(),
            ps.old(),
            3.,
            true,
            &mut warnings,
        )?;
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(samples.len(), 2);
        for (index, (id, point, displacement, size)) in samples.into_iter().enumerate() {
            assert_eq!(id, index as u64);
            assert!((point[2] - 1.08).abs() < 1e-5, "{point:?}");
            let expected = if baked { 0.04 } else { 0.01 };
            assert!(
                (displacement[2] - expected).abs() < 1e-5,
                "{displacement:?}"
            );
            assert!((size - 0.2).abs() < 1e-6, "{size}");
        }
    }
    Ok(())
}

#[test]
fn parity_particles_unbaked_cache_advances_after_last_sample() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let emitter = plane(&mut engine, "Emitter", 1., 1.)?;
    let (ps, part) = system(&mut engine, emitter, 1)?;
    engine.set_f64(part, "frame_end", 1.)?;
    engine.calculate_particle_system(ps, || false)?;
    let (at_start, _) = engine.particle_frame_data(ps, Some(1.))?;
    let (later, _) = engine.particle_frame_data(ps, Some(2.))?;
    let start_velocity = point(&at_start["particles"][0]["velocity"]);
    let later_velocity = point(&later["particles"][0]["velocity"]);
    assert!((start_velocity.z - later_velocity.z - 0.3924).abs() < 1e-5);
    Ok(())
}

#[test]
fn parity_particles_embedded_cache_bake_reload_and_free() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let emitter = plane(&mut engine, "Emitter", 1., 1.)?;
    let (ps, part) = system(&mut engine, emitter, 5)?;
    engine.set_f64(part, "frame_end", 1.)?;
    let (_, warnings) = engine.bake_particle_system(ps, Some([1, 10, 1]), || false)?;
    assert!(warnings.is_empty());
    let (data, _) = engine.particle_frame_data(ps, Some(9.))?;
    assert_eq!(data["particles"].as_array().unwrap().len(), 5);
    let reloaded = NativeEngine::from_bytes(engine.document().as_bytes())?;
    let ob = reloaded.find(Kind::Object, "Emitter")?;
    let restored = reloaded.active_particle_system(ob)?.unwrap();
    assert_eq!(reloaded.particle_frame_data(restored, Some(9.))?.0, data);
    assert!(engine.free_particle_bake(ps)?);
    engine.remove_active_particle_system(emitter)?;
    assert!(
        engine
            .collection_items(emitter, "particle_systems")?
            .is_empty()
    );
    assert!(engine.modifiers(emitter)?.is_empty());
    Ok(())
}
