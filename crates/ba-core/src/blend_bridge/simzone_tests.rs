use crate::dom::{Kind, NativeEngine};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{io::Read, path::Path};

#[test]
fn checkpoint_key_ignores_scene_time_in_overlaid_and_flat_blends() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let scene = engine.active_scene()?;
    engine.create_object("Overlay Object", None)?;
    let document = engine.document();
    let key = |file: &ba_blend::Blend<'_>| {
        let scene = file.ids("SC").next().context("saved scene")?;
        super::content_key(file, scene, 1, 2, 3)
    };
    let time = crate::blend_bridge::with_scene_time(document, document.get(scene.old()).unwrap(), 25, 0.5)?;
    assert!(key(document)? == key(&time)?);
    let flat = ba_blend::Blend::parse(time.as_bytes())?;
    assert!(key(document)? == key(&flat)?);
    let data = time.id_payload(scene.old()).context("scene payload")?;
    let field = time.get(scene.old()).unwrap().field("r.sfra").unwrap();
    let mut changed = data.to_vec();
    let at = field.offset();
    changed[at..at + 4].copy_from_slice(&42i32.to_le_bytes());
    let changed = time.with_block_overrides([(field.block_start(), changed)])?;
    assert!(key(&changed)? != key(&flat)?);
    Ok(())
}

fn fixtures(paths: &[&str]) -> Result<tempfile::TempDir> {
    // Each test owns its scene directory so disk caches and modified .blend
    // files can never be reused by another test.
    let dir = tempfile::Builder::new().prefix("baku-simzone-").tempdir()?;
    let data = include_bytes!("fixtures/simzone/fixtures.tar.zst");
    let stream = ruzstd::decoding::StreamingDecoder::new(data.as_slice())?;
    let mut archive = tar::Archive::new(stream.take(16 << 20));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        if paths.iter().any(|p| path.starts_with(p)) {
            ensure!(
                entry.unpack_in(dir.path())?,
                "invalid simulation fixture entry"
            );
        }
    }
    Ok(dir)
}

fn compare(dir: &Path, path: &str, frames: &[i32]) -> Result<()> {
    compare_reference(dir, path, "reference.json", frames)
}

fn extended_object(engine: &NativeEngine, name: &str, expected: &Value) -> Result<()> {
    let obj = engine.find(Kind::Object, name)?;
    let mut warnings = Vec::new();
    let mesh = engine
        .evaluated_polygon_mesh(obj, &mut warnings)?
        .context("missing mesh")?;
    ensure!(warnings.is_empty(), "{warnings:?}");
    let positions: Vec<[f32; 3]> = serde_json::from_value(expected["positions"].clone())?;
    ensure!(
        mesh.positions.len() == positions.len(),
        "got {} points, expected {}",
        mesh.positions.len(),
        positions.len()
    );
    let order = |vertices: &[[f32; 3]]| {
        let mut rows = (0..vertices.len()).collect::<Vec<_>>();
        rows.sort_by(|&a, &b| {
            let quantize = |v: [f32; 3]| v.map(|x| (x * 1e4).round() as i64);
            quantize(vertices[a]).cmp(&quantize(vertices[b]))
        });
        rows
    };
    let got = order(&mesh.positions);
    let stock = order(&positions);
    for (&a, &b) in got.iter().zip(&stock) {
        ensure!(
            mesh.positions[a]
                .iter()
                .zip(positions[b])
                .all(|(a, b)| (*a - b).abs() < 1e-4),
            "point {a} {:?} != {b} {:?}",
            mesh.positions[a],
            positions[b]
        );
    }
    for (name, attr) in expected.as_object().context("missing mesh reference")? {
        if name == "positions" {
            continue;
        }
        if name == "check_rgba" {
            let color = mesh
                .colors
                .iter()
                .find(|a| a.name == *name)
                .context("missing check_rgba color")?;
            let expected: Vec<[f32; 4]> = serde_json::from_value(attr.clone())?;
            for (&a, &b) in got.iter().zip(&stock) {
                ensure!(
                    color.values[a]
                        .iter()
                        .zip(expected[b])
                        .all(|(a, b)| (*a - b).abs() < 1e-5),
                    "color {:?} != {:?}",
                    color.values[a],
                    expected[b]
                );
            }
        } else {
            let code = match name.as_str() {
                "id" | "check_int" => 'i',
                "check_bool" => 'b',
                _ => 'f',
            };
            let carrier = format!(".ba_p{code}.{name}");
            let a = mesh
                .colors
                .iter()
                .find(|a| a.name == carrier)
                .with_context(|| format!("missing attr {name}"))?;
            for (&i, &j) in got.iter().zip(&stock) {
                let want = attr[j].as_f64().context("invalid scalar reference")?;
                let stored = a.values[i][0];
                let value = if code == 'i' {
                    f64::from(stored.to_bits() as i32)
                } else {
                    f64::from(stored)
                };
                ensure!(
                    (value - want).abs() < 1e-5,
                    "{name}[{i}] {value} != {want} at {:?}",
                    mesh.positions[i]
                );
            }
        }
    }
    Ok(())
}

fn compare_extended(dir: &Path, path: &str, frames: &[i32]) -> Result<()> {
    let expected: Value =
        serde_json::from_slice(&std::fs::read(dir.join("extended-reference.json"))?)?;
    let mut engine = NativeEngine::open(dir.join(path))?;
    let mut fails = Vec::new();
    for &frame in frames {
        engine.scene_set_frame(frame)?;
        for (name, expected) in expected[frame.to_string()]
            .as_object()
            .context("missing extended reference")?
        {
            if let Err(error) = extended_object(&engine, name, expected) {
                fails.push(format!("{path} {frame} {name}: {error:#}"));
            }
        }
    }
    ensure!(fails.is_empty(), "{}", fails.join("\n"));
    Ok(())
}

#[test]
fn parity_simzone_extended_blender_inputs() -> Result<()> {
    let files = fixtures(&[
        "extended-live.blend",
        "extended-blender.blend",
        "extended-reference.json",
        "cube.vdb",
    ])?;
    let live = compare_extended(files.path(), "extended-live.blend", &[1]);
    let cached = compare_extended(files.path(), "extended-blender.blend", &[3, 1, 2]);
    match (live, cached) {
        (Err(a), Err(b)) => bail!("{a:#}\n{b:#}"),
        (a, b) => {
            a?;
            b
        }
    }
}

#[test]
fn parity_simzone_extended_blender_bake_output() -> Result<()> {
    let files = fixtures(&["extended-live.blend", "extended-reference.json", "cube.vdb"])?;
    let dir = files.path();
    let mut engine = NativeEngine::open(dir.join("extended-live.blend"))?;
    engine.scene_set_frame(1)?;
    let mut errors = Vec::new();
    for name in ["RGBA", "Splines", "For Each Layer", "VDB"] {
        let object = engine.find(Kind::Object, name)?;
        let targets = engine.simzone_targets(object, None, None, false, None)?;
        match engine.simzone_collect(object, targets, || false) {
            Ok(bake) => engine.simzone_install(&bake)?,
            Err(error) => errors.push(format!("{name}: {error}")),
        }
    }
    engine.file_save_exact(dir.join("extended-baku.blend"))?;
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    compare_extended(dir, "extended-baku.blend", &[3, 1, 2])
}

#[test]
fn parity_simzone_bake_socket_values_blender_531() -> Result<()> {
    let files = fixtures(&[
        "sockets-live.blend",
        "sockets-blender.blend",
        "sockets-reference.json",
    ])?;
    let dir = files.path();
    let expected: Value =
        serde_json::from_slice(&std::fs::read(dir.join("sockets-reference.json"))?)?;
    let name = "State Sockets";
    let mut live = NativeEngine::open(dir.join("sockets-live.blend"))?;
    let object = live.find(Kind::Object, name)?;
    for frame in [1, 2] {
        live.scene_set_frame(frame)?;
        extended_object(&live, name, &expected[frame.to_string()])
            .with_context(|| format!("live {frame}"))?;
    }
    let targets = live.simzone_targets(object, None, None, false, None)?;
    let bake = live.simzone_collect(object, targets, || false)?;
    ensure!(
        bake.len() == 1 && bake[0].meta.len() == 2,
        "expected two animation samples"
    );
    live.simzone_install(&bake)?;
    live.file_save_exact(dir.join("sockets-baku.blend"))?;
    for path in ["sockets-blender.blend", "sockets-baku.blend"] {
        let mut engine = NativeEngine::open(dir.join(path))?;
        for (frame, sub, key) in [
            (2, 0.0, "2"),
            (1, 0.0, "1"),
            (1, 0.25, "1.25"),
            (1, 0.5, "1.5"),
            (1, 0.75, "1.75"),
        ] {
            engine.frame_set_subframe(frame, sub)?;
            extended_object(&engine, name, &expected[key])
                .with_context(|| format!("{path} frame {key}"))?;
        }
    }
    Ok(())
}

fn compare_reference(dir: &Path, path: &str, baseline: &str, frames: &[i32]) -> Result<()> {
    let expected: Value = serde_json::from_slice(&std::fs::read(dir.join(baseline))?)?;
    let mut engine = NativeEngine::open(dir.join(path))?;
    for &frame in frames {
        engine.scene_set_frame(frame)?;
        for (name, positions) in expected[frame.to_string()]
            .as_object()
            .context("missing stock frame")?
        {
            let object = engine.find(Kind::Object, name)?;
            let mut warnings = Vec::new();
            let got = engine.evaluated_polygon_mesh(object, &mut warnings)?;
            ensure!(
                warnings.is_empty(),
                "{path} {name} frame {frame}: {warnings:?}"
            );
            let got = got.context("missing evaluated geometry")?;
            let positions = positions.as_array().context("missing stock positions")?;
            ensure!(
                got.positions.len() == positions.len(),
                "{path} {name} frame {frame}: got {} points, expected {}",
                got.positions.len(),
                positions.len()
            );
            for (i, (a, b)) in got.positions.iter().zip(positions).enumerate() {
                let b: [f32; 3] = serde_json::from_value(b.clone())?;
                ensure!(
                    (0..3).all(|j| (a[j] - b[j]).abs() < 0.0001),
                    "{path} {name} frame {frame} point {i}: got {a:?}, expected {b:?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn parity_simzone_live_blender_531() -> Result<()> {
    let files = fixtures(&["live.blend", "reference.json"])?;
    compare(files.path(), "live.blend", &[60, 1, 2, 3, 5, 30, 60])
}

#[test]
fn parity_simzone_foreach_repeat_and_mixed_blender_531() -> Result<()> {
    let files = fixtures(&["loops.blend", "loops-reference.json"])?;
    let dir = files.path();
    compare_reference(dir, "loops.blend", "loops-reference.json", &[5, 1, 5])?;
    let mut engine = NativeEngine::open(dir.join("loops.blend"))?;
    for name in ["Loops", "Mixed", "Animated", "Driven"] {
        let object = engine.find(Kind::Object, name)?;
        let targets = engine.simzone_targets(object, None, None, true, None)?;
        let baked = engine.simzone_collect(object, targets, || false)?;
        engine.simzone_install(&baked)?;
    }
    engine.file_save_exact(dir.join("baku-loops.blend"))?;
    compare_reference(dir, "baku-loops.blend", "loops-reference.json", &[5, 1, 5])
}

fn audit_subframe(dir: &Path, path: &str, frame: i32, expected: f32) -> Result<()> {
    let mut engine = NativeEngine::open(dir.join(path))?;
    engine.frame_set_subframe(frame, 0.5)?;
    let audit = engine.find(Kind::Object, "Audit")?;
    let mut warnings = Vec::new();
    let actual = engine
        .evaluated_polygon_mesh(audit, &mut warnings)?
        .context("missing Audit mesh")?;
    ensure!(warnings.is_empty(), "{path}: {warnings:?}");
    ensure!(
        (actual.positions[0][2] - expected).abs() < 1e-4,
        "{path} frame {frame}.5: {:?} expected z={expected}",
        actual.positions
    );
    Ok(())
}

#[test]
fn parity_simzone_stock_packed_blender_531() -> Result<()> {
    let files = fixtures(&["blender-packed.blend", "reference.json"])?;
    compare(files.path(), "blender-packed.blend", &[60, 5, 30])?;
    audit_subframe(files.path(), "blender-packed.blend", 5, 1.375)
}

#[test]
fn parity_simzone_stock_disk_blender_531() -> Result<()> {
    let files = fixtures(&["blender-disk.blend", "reference.json", "stock_disk"])?;
    compare(files.path(), "blender-disk.blend", &[60, 5, 30])?;
    audit_subframe(files.path(), "blender-disk.blend", 5, 1.375)
}

#[test]
fn parity_simzone_write_blender_packed() -> Result<()> {
    let files = fixtures(&["live.blend", "reference.json"])?;
    let dir = files.path();
    let mut engine = NativeEngine::open(dir.join("live.blend"))?;
    for name in ["Audit", "Nested", "Growing Curves", "Particles"] {
        let object = engine.find(Kind::Object, name)?;
        let targets = engine.simzone_targets(object, None, None, true, None)?;
        ensure!(
            targets.len() == 1,
            "expected one simulation target for {name}"
        );
        let baked = engine.simzone_collect(object, targets, || false)?;
        ensure!(baked[0].meta.len() == 60, "expected 60 baked frames");
        engine.simzone_install(&baked)?;
    }
    engine.file_save_exact(dir.join("baku-packed.blend"))?;
    compare(dir, "baku-packed.blend", &[60, 5, 30])?;
    audit_subframe(dir, "baku-packed.blend", 5, 1.375)
}

#[test]
fn parity_simzone_single_still_bake_and_delete() -> Result<()> {
    let files = fixtures(&["still.blend"])?;
    let dir = files.path();
    let mut engine = NativeEngine::open(dir.join("still.blend"))?;
    let object = engine.find(Kind::Object, "Still")?;
    let targets = engine.simzone_targets(object, Some("GN"), None, false, None)?;
    ensure!(
        targets.len() == 1
            && !targets[0].simulation
            && (targets[0].first, targets[0].last) == (3, 3),
        "wrong still bake target: {targets:?}"
    );
    let baked = engine.simzone_collect(object, targets.clone(), || false)?;
    engine.simzone_install(&baked)?;
    engine.file_save_exact(dir.join("baku-still.blend"))?;
    engine.scene_set_frame(6)?;
    let z = |engine: &NativeEngine| -> Result<Vec<f32>> {
        let mut warns = Vec::new();
        let mesh = engine
            .evaluated_polygon_mesh(object, &mut warns)?
            .context("missing Bake output")?;
        ensure!(warns.is_empty(), "{warns:?}");
        Ok(mesh.positions.iter().map(|p| p[2]).collect())
    };
    ensure!(z(&engine)? == [3.0, 3.0], "still bake did not hold frame 3");
    engine.simzone_clear_packed(&targets)?;
    ensure!(
        z(&engine)? == [6.0, 6.0],
        "Bake output did not resume evaluating after delete"
    );
    Ok(())
}

#[test]
fn parity_simzone_write_blender_disk() -> Result<()> {
    let files = fixtures(&["live.blend", "reference.json"])?;
    let dir = files.path();
    let mut engine = NativeEngine::open(dir.join("live.blend"))?;
    for name in ["Audit", "Nested", "Growing Curves", "Particles"] {
        let object = engine.find(Kind::Object, name)?;
        let modifier = engine.modifiers(object)?[0];
        engine.simzone_modifier_option(modifier, "bake_target", &serde_json::json!("DISK"))?;
        let directory = format!("//baku_disk/{name}");
        engine.simzone_modifier_option(
            modifier,
            "bake_directory",
            &serde_json::json!(directory),
        )?;
        let targets = engine.simzone_targets(object, None, None, true, None)?;
        let baked = engine.simzone_collect(object, targets, || false)?;
        for bake in &baked {
            let root = bake
                .target
                .disk
                .as_ref()
                .context("missing disk directory")?;
            for (folder, files) in [("meta", &bake.meta), ("blobs", &bake.blobs)] {
                std::fs::create_dir_all(root.join(folder))?;
                for (name, data) in files {
                    std::fs::write(root.join(folder).join(name), data)?;
                }
            }
        }
        engine.simzone_install(&baked)?;
    }
    engine.file_save_exact(dir.join("baku-disk.blend"))?;
    compare(dir, "baku-disk.blend", &[60, 5, 30])?;
    audit_subframe(dir, "baku-disk.blend", 5, 1.375)
}
