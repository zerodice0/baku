//! Bind authored Blender Volume objects to OpenVDB grids for Cycles.
//!
//! A BAVDB002 asset travels in the ordinary content-addressed asset index, so
//! render-view projection keeps it without adding synthetic BSG entities. The
//! worker parses it after shader creation and owns the Cycles volume actors.

use ba_blend::{
    Blend, Value,
    material::Material,
    scene::{Object, ObjectType},
};
use ba_scene_graph::{H, Scene};
use std::{
    collections::HashSet,
    io::Read,
    path::{Component, Path},
};

/// Local Blender node-tree identities survive edits to individual sockets.
/// Distinct material datablocks may have byte-identical volume graphs.
pub(super) fn binding(scene: &Scene, tree: u64) -> H {
    let mut hash = blake3::Hasher::new();
    hash.update(b"ba-blend/volume-tree");
    hash.update(&scene.scene_id);
    hash.update(&tree.to_le_bytes());
    *hash.finalize().as_bytes()
}

fn active_members(blend: &Blend<'_>) -> Option<HashSet<u64>> {
    let source = blend
        .ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .filter(|v| v.ty() == "Scene")
        .or_else(|| blend.ids("SC").next());
    source.and_then(super::super::members)
}

fn shares_material(blend: &Blend<'_>, o: &Object, m: &Material) -> bool {
    if let Some(slot) = o.material_slots.first() {
        return slot.material == m.old;
    }
    if o.data == 0 {
        return false;
    }
    let Some(vol) = blend.get(o.data).filter(|v| v.ty() == "Volume") else {
        return false;
    };
    let count = vol.int("totcol");
    if count < 1 {
        return false;
    }
    // Blender renders only the first material on a Volume.
    vol.pointers("mat").next() == Some(m.old)
}

fn finite_field(vol: Value<'_>, name: &str, default: f32) -> Option<f32> {
    let value = if vol.field(name).is_some() {
        vol.float(name)
    } else {
        default
    };
    value.is_finite().then_some(value)
}

fn packed(vol: Value<'_>, limit: usize) -> Option<Vec<u8>> {
    let pf = vol.follow("packedfile")?;
    if pf.ty() != "PackedFile" {
        return None;
    }
    let size = usize::try_from(pf.int("size")).ok()?;
    if size == 0 || size > limit {
        return None;
    }
    Some(pf.data("data")?.get(..size)?.to_vec())
}

fn is_vdb_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vdb"))
}

/// Read a regular OpenVDB file. Anything missing, unreadable or without the
/// OpenVDB magic number is not a volume grid.
pub(in crate::blend_bridge) fn read_vdb(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let path = crate::blend_bridge::external_path(path).ok()?;
    let meta = path.metadata().ok()?;
    if !meta.is_file() { return None; }
    let mut file = std::fs::File::open(path.as_ref()).ok()?;
    let mut bytes = Vec::new();
    if limit == usize::MAX {
        file.read_to_end(&mut bytes).ok()?;
    } else {
        if meta.len() > limit as u64 {
            return None;
        }
        file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    }
    (bytes.len() >= 8 && bytes.len() <= limit && bytes.starts_with(b" BDV")).then_some(bytes)
}

fn resolve_vdb_bytes(base: &Path, filepath: &str, limit: usize) -> Option<Vec<u8>> {
    if filepath.is_empty() || filepath.contains('\0') {
        return None;
    }
    if let Some(relative) = filepath.strip_prefix("//") {
        let relative = Path::new(relative);
        if !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return None;
        }
        crate::blend_bridge::note_external_lookup();
        let root = base.canonicalize().ok()?;
        let path = root.join(relative).canonicalize().ok()?;
        if !path.starts_with(&root) {
            return None;
        }
        return read_vdb(&path, limit);
    }
    let path = Path::new(filepath);
    if path.is_absolute() {
        if !is_vdb_extension(path) {
            return None;
        }
        return read_vdb(path, limit);
    }
    // Relative paths without the blend-relative marker are tried against the
    // blend folder first, then as given.
    let candidate = base.join(path);
    if path
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        if let Some(bytes) = read_vdb(&candidate, limit) {
            return Some(bytes);
        }
    } else if let (Some(root), Some(confined)) =
        (base.canonicalize().ok(), candidate.canonicalize().ok())
        && confined.starts_with(&root)
        && let Some(bytes) = read_vdb(&confined, limit)
    {
        return Some(bytes);
    }
    read_vdb(path, limit)
}

/// Blender's volume_sequence_frame: the cycle/clip/extend/ping-pong rule,
/// then the authored frame offset. Returns the one-based file frame number.
fn sequence_frame(
    scene_frame: i32,
    frame_start: i64,
    frame_duration: i64,
    frame_offset: i64,
    sequence_mode: i64,
) -> Option<u32> {
    if frame_duration <= 0 {
        return None;
    }
    let t = i64::from(scene_frame) - frame_start;
    let relative = match sequence_mode {
        0 if !(0..frame_duration).contains(&t) => return None,
        0 | 1 => t.clamp(0, frame_duration - 1),
        2 => t.rem_euclid(frame_duration),
        3 if frame_duration == 1 => 0,
        3 => {
            frame_duration - 1 - (t.rem_euclid(2 * frame_duration - 2) - (frame_duration - 1)).abs()
        }
        _ => return None,
    };
    let file_frame = relative.checked_add(1)?.checked_add(frame_offset)?;
    u32::try_from(file_frame).ok()
}

/// Replace the trailing run of digits (or '#' placeholders) in the VDB filename
/// stem with the file frame, preserving the zero-padding width.
fn sequence_filepath(filepath: &str, frame: u32) -> Option<String> {
    let (directory, name) = match filepath.rfind(['/', '\\']) {
        Some(index) => filepath.split_at(index + 1),
        None => ("", filepath),
    };
    if name.len() < 4 || !name[name.len() - 4..].eq_ignore_ascii_case(".vdb") {
        return None;
    }
    let extension_start = name.len() - 4;
    let stem = &name[..extension_start];
    let prefix = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '#');
    let width = stem.len() - prefix.len();
    if width == 0 {
        return None;
    }
    Some(format!(
        "{directory}{prefix}{frame:0width$}{}",
        &name[extension_start..]
    ))
}

pub(crate) fn volume_bytes(
    base: &Path,
    vol: Value<'_>,
    scene_frame: i32,
    limit: usize,
) -> Option<Vec<u8>> {
    if vol.ptr("packedfile") != 0 {
        let bytes = packed(vol, limit)?;
        return (bytes.len() >= 8 && bytes.starts_with(b" BDV")).then_some(bytes);
    }
    volume_file_bytes(base, vol, scene_frame, limit)
}

/// The file behind a Volume. Modifiers and geometry nodes read it alone, as Blender does:
/// a packed copy is not loaded back.
pub(crate) fn volume_file_bytes(
    base: &Path,
    vol: Value<'_>,
    scene_frame: i32,
    limit: usize,
) -> Option<Vec<u8>> {
    let bytes = {
        let filepath = vol.string("filepath");
        let resolved = if vol.int("is_sequence") != 0 {
            let file_frame = sequence_frame(
                scene_frame,
                vol.int("frame_start"),
                vol.int("frame_duration"),
                vol.int("frame_offset"),
                vol.int("sequence_mode"),
            )?;
            sequence_filepath(filepath, file_frame)?
        } else {
            filepath.to_owned()
        };
        resolve_vdb_bytes(base, &resolved, limit)?
    };
    if bytes.len() < 8 || !bytes.starts_with(b" BDV") {
        return None;
    }
    Some(bytes)
}

pub(crate) fn volume_bounds(base: &Path, volume: Value<'_>, frame: i32) -> Option<([f32; 3], [f32; 3])> {
    use std::{io::Write,process::{Command,Stdio}};

    let worker = crate::cycles_live::discover_worker(&[]).ok()?;
    let bytes = volume_bytes(base, volume, frame, usize::MAX)?;
    let mut child = Command::new(worker).arg("--inspect-vdb-bounds").stdin(Stdio::piped())
        .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdin = child.stdin.take().unwrap();
    let written = stdin.write_all(&bytes);
    drop(stdin);
    drop(bytes);
    let output = child.wait_with_output().ok()?;
    written.ok()?;
    if !output.status.success() {return None;}
    let text = std::str::from_utf8(&output.stdout).ok()?;
    let mut coordinates = text.lines().find_map(|line|line.strip_prefix("BAVDBBOUNDS OK "))?.split_ascii_whitespace();
    let mut bounds = [[0.0_f32; 3]; 2];
    for value in bounds.iter_mut().flatten() {
        *value = coordinates.next()?.parse().ok()?;
        if !value.is_finite() {return None;}
    }
    let [min,max]=bounds;
    (coordinates.next().is_none()&&(0..3).all(|i|min[i]<=max[i])).then_some((min,max))
}

struct GridData {
    bytes: Vec<u8>,
    object_space: bool,
    precision: u32,
    clipping: f32,
    step_size: f32,
    velocity_scale: f32,
    velocity_unit: u32,
    velocity_grid: String,
}

fn volume_data(base: &Path, vol: Value<'_>, scene_frame: i32) -> Option<GridData> {
    let bytes = volume_bytes(base, vol, scene_frame, usize::MAX)?;
    let clipping = finite_field(vol, "render.clipping", 0.001)?;
    let step_size = finite_field(vol, "render.step_size", 0.0)?;
    if clipping < 0.0 || step_size < 0.0 {
        return None;
    }
    let precision = vol.int("render.precision");
    if !(0..=2).contains(&precision) {
        return None;
    }
    let space = vol.int("render.space");
    if !(0..=1).contains(&space) {
        return None;
    }
    let velocity_scale = finite_field(vol, "velocity_scale", 1.0)?;
    let velocity_unit = vol.int("velocity_unit");
    if !(0..=1).contains(&velocity_unit) {
        return None;
    }
    let velocity_grid = vol.string("velocity_grid");
    Some(GridData {
        bytes,
        object_space: space == 0,
        precision: precision as u32,
        clipping,
        step_size,
        velocity_scale,
        velocity_unit: velocity_unit as u32,
        velocity_grid: velocity_grid.to_owned(),
    })
}

fn put_f32(out: &mut Vec<u8>, value: f32) -> Option<()> {
    if !value.is_finite() {
        return None;
    }
    let bits = if value == 0.0 { 0u32 } else { value.to_bits() };
    out.extend_from_slice(&bits.to_le_bytes());
    Some(())
}

fn put_text(out: &mut Vec<u8>, text: &str) -> Option<()> {
    out.extend_from_slice(&u32::try_from(text.len()).ok()?.to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    Some(())
}

fn encode(
    data: &GridData,
    bytes: &[u8],
    name: &str,
    transform: [f32; 12],
    visibility: u32,
    binding_key: H,
) -> Option<Vec<u8>> {
    if name.is_empty() {
        return None;
    }
    let flags: u32 = if data.object_space { 1 } else { 0 };
    let mut out = Vec::new();
    out.try_reserve(
        128usize
            .checked_add(name.len())?
            .checked_add(data.velocity_grid.len())?
            .checked_add(bytes.len())?,
    )
    .ok()?;
    out.extend_from_slice(b"BAVDB002");
    out.extend_from_slice(&binding_key);
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&data.precision.to_le_bytes());
    put_f32(&mut out, data.clipping)?;
    put_f32(&mut out, data.step_size)?;
    put_f32(&mut out, data.velocity_scale)?;
    out.extend_from_slice(&data.velocity_unit.to_le_bytes());
    out.extend_from_slice(&visibility.to_le_bytes());
    for value in transform {
        put_f32(&mut out, value)?;
    }
    put_text(&mut out, name)?;
    put_text(&mut out, &data.velocity_grid)?;
    out.extend_from_slice(&u32::try_from(bytes.len()).ok()?.to_le_bytes());
    out.extend_from_slice(bytes);
    Some(out)
}

pub(super) fn generated(bytes: Vec<u8>, name: &str, key: H) -> anyhow::Result<Vec<u8>> {
    let grid = GridData {
        bytes,
        object_space: false,
        precision: 0,
        clipping: 0.,
        step_size: 0.,
        velocity_scale: 1.,
        velocity_unit: 0,
        velocity_grid: "velocity".into(),
    };
    encode(&grid,&grid.bytes,name,ba_scene_graph::IDENTITY,63,key)
        .ok_or_else(|| anyhow::anyhow!("invalid volume grid"))
}

#[derive(Clone)]
pub(in crate::blend_bridge) struct EvaluatedVolume {
    pub payload: std::sync::Arc<[u8]>,
    pub local_transform: glam::Mat4,
    pub material: u64,
    pub clipping: f32,
    pub velocity_per_second: Option<f32>,
}

#[derive(Clone)]
pub(in crate::blend_bridge) struct CachedVolumes {
    pub owner: u64,
    pub input_hash: u64,
    pub frame: (i32,u32),
    pub volume_only: bool,
    pub reusable: bool,
    pub rows: std::sync::Arc<[EvaluatedVolume]>,
}

pub(in crate::blend_bridge) fn stage_cached(
    scene: &mut Scene,
    blend: &Blend<'_>,
    objects: &std::collections::HashMap<u64,&Object>,
    volumes: &std::collections::HashMap<ba_scene_graph::Id,CachedVolumes>,
    key: &impl Fn(&[u8],u64) -> ba_scene_graph::Id,
) -> anyhow::Result<()> {
    // The generated default shader is owned by the evaluated volume assets.
    scene.materials.remove(&key(b"evaluation-volume-default",0));
    for entry in volumes.values() {
        if let Some(object) = objects.get(&entry.owner) {
            stage_evaluated(scene,blend,object,&entry.rows,key)?;
        }
    }
    Ok(())
}

fn bind_evaluated_material(scene: &mut Scene, material: ba_scene_graph::Id, binding: H) {
    use ba_scene_graph::{shader::Value,wire};
    let Some(graph) = scene.materials.get_mut(&material) else { return; };
    for node in graph.nodes.values_mut() {
        let Some(Value::Asset(hash)) = node.params.get_mut("filename") else { continue; };
        let id: ba_scene_graph::Id = hash[..16].try_into().unwrap();
        let Some(bytes) = scene.assets.0.get(&id) else { continue; };
        if !bytes.starts_with(b"BACL0001") || !matches!(bytes.get(8),Some(1..=3)) { continue; }
        let mut bound = bytes.clone();
        bound[..8].copy_from_slice(b"BACL0002");
        bound.extend(binding);
        *hash = wire::slab_hash(13,1,1,bound.len() as u64,&bound);
        scene.assets.0.entry(hash[..16].try_into().unwrap()).or_insert(bound.into());
    }
}

pub(in crate::blend_bridge) fn stage_evaluated(
    scene: &mut Scene,
    blend: &Blend<'_>,
    object: &Object,
    volumes: &[EvaluatedVolume],
    key: &impl Fn(&[u8],u64) -> ba_scene_graph::Id,
) -> anyhow::Result<()> {
    let object_id = key(b"OB",object.old);
    let Some(entity) = scene.entities.get(&object_id) else { return Ok(()); };
    let (world,visibility) = (super::super::matrix(entity.transform),super::super::visibility(object) & 63);
    if visibility == 0 || super::super::matrix(super::super::world_transform(object)).determinant() == 0.0 {
        return Ok(());
    }
    for (i,volume) in volumes.iter().enumerate() {
        let id = super::super::key(object_id,b"evaluation-volume",i as u64);
        let material = if volume.material == 0 {
            let id = key(b"evaluation-volume-default",0);
            if !scene.materials.contains_key(&id) {
                super::generated_volume_material(scene,id,[1.0;3],1.0,0.0,0.0,[0.0;3],0.0,[1.0;3],1000.0)?;
            }
            binding(scene,u64::from_le_bytes(id[8..].try_into().unwrap()))
        } else if let Some(tree) = blend.get(volume.material).and_then(|value|value.follow("nodetree")) {
            let bound = binding(scene,tree.old());
            bind_evaluated_material(scene,key(b"MA",volume.material),bound);
            bound
        } else { continue; };
        let data = GridData {
            bytes: Vec::new(), object_space: true, precision: 1, clipping: volume.clipping, step_size: 0.0,
            velocity_scale: volume.velocity_per_second.unwrap_or(1.0),
            velocity_unit: u32::from(volume.velocity_per_second.is_some()), velocity_grid: "velocity".into(),
        };
        let transform = (world*volume.local_transform).to_cols_array_2d();
        let pose = std::array::from_fn(|i|transform[i%4][i/4]);
        let bytes = encode(&data,&volume.payload,&object.name,pose,visibility,material)
            .ok_or_else(||anyhow::anyhow!("invalid geometry-nodes volume asset"))?;
        scene.assets.0.insert(id,bytes.into());
    }
    Ok(())
}

/// Attach every authored Volume object in the active scene that uses `m`.
/// Unsupported volume sources are skipped without failing the whole import.
pub(super) fn import(
    blend: &Blend<'_>,
    m: &Material,
    scene: &mut Scene,
    base: &Path,
    binding_key: H,
) -> anyhow::Result<()> {
    if binding_key == [0; 32] {
        return Ok(());
    }
    if blend.ids("VO").next().is_none() {
        return Ok(());
    }
    let Some(membership) = active_members(blend) else {
        return Ok(());
    };
    for object in blend.objects() {
        if object.ty != ObjectType::Volume || object.data == 0 {
            continue;
        }
        if !shares_material(blend, &object, m) {
            continue;
        }
        if !membership.contains(&object.old) {
            continue;
        }
        let Some(vol) = blend.get(object.data).filter(|v| v.ty() == "Volume") else {
            continue;
        };
        let Some(data) = volume_data(base, vol, scene.frame) else {
            continue;
        };
        let visibility = super::super::visibility(&object);
        let transform = super::super::world_transform(&object);
        if visibility == 0 || super::super::matrix(transform).determinant().abs() <= 1e-12 {
            continue;
        }
        let Some(bytes) = encode(&data,&data.bytes,&object.name,transform,visibility,binding_key) else {
            continue;
        };
        // Directory keys identify actors, not payloads. The arena still
        // hashes and verifies the complete bytes independently.
        let id = super::super::key(scene.scene_id, b"VDB", object.old);
        scene.assets.0.insert(id, bytes.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_shaders_on_different_trees_have_distinct_bindings() {
        let mut scene = Scene::default();
        let key = binding(&scene, 23);
        assert_ne!(key, binding(&scene, 24));
        scene
            .materials
            .insert([1; 16], ba_scene_graph::MaterialGraph::principled([0.1; 3]));
        assert_eq!(key, binding(&scene, 23));
    }

    fn vdb_bytes(tag: u8) -> Vec<u8> {
        let mut bytes = b" BDV".to_vec();
        bytes.extend_from_slice(&[0; 8]);
        bytes.push(tag);
        bytes
    }

    #[test]
    fn absolute_vdb_paths_resolve_outside_the_blend_folder() {
        let blend = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let file = cache.path().join("frame_0001.vdb");
        let bytes = vdb_bytes(1);
        std::fs::write(&file, &bytes).unwrap();
        assert_eq!(
            resolve_vdb_bytes(blend.path(), &file.to_string_lossy(), usize::MAX),
            Some(bytes)
        );

        let wrong_extension = cache.path().join("frame_0001.bin");
        std::fs::write(&wrong_extension, vdb_bytes(2)).unwrap();
        assert_eq!(
            resolve_vdb_bytes(blend.path(), &wrong_extension.to_string_lossy(), usize::MAX),
            None
        );

        let bad_magic = cache.path().join("bad.vdb");
        std::fs::write(&bad_magic, b"not a volume").unwrap();
        assert_eq!(
            resolve_vdb_bytes(blend.path(), &bad_magic.to_string_lossy(), usize::MAX),
            None
        );
    }

    #[test]
    fn sequence_resolves_every_scene_frame_and_keeps_zero_padding() {
        let root = tempfile::tempdir().unwrap();
        for frame in 1..=3u32 {
            std::fs::write(
                root.path().join(format!("frame_{frame:04}.vdb")),
                vdb_bytes(frame as u8),
            )
            .unwrap();
        }
        let filepath = root.path().join("frame_0001.vdb");
        let filepath = filepath.to_string_lossy();
        for (scene_frame, expected_frame, expected_tag) in
            [(1, "0001", 1u8), (2, "0002", 2), (3, "0003", 3)]
        {
            let frame = sequence_frame(scene_frame, 1, 3, 0, 1).unwrap();
            let path = sequence_filepath(&filepath, frame).unwrap();
            assert!(
                path.ends_with(&format!("frame_{expected_frame}.vdb")),
                "{path}"
            );
            let bytes = resolve_vdb_bytes(root.path(), &path, usize::MAX).unwrap();
            assert_eq!(bytes.last(), Some(&expected_tag));
        }
    }

    #[test]
    fn sequence_modes_match_blender_volume_rules() {
        // Clip: outside the range has no frame.
        assert_eq!(sequence_frame(0, 2, 3, 0, 0), None);
        assert_eq!(sequence_frame(2, 2, 3, 0, 0), Some(1));
        assert_eq!(sequence_frame(4, 2, 3, 0, 0), Some(3));
        assert_eq!(sequence_frame(5, 2, 3, 0, 0), None);
        // Extend holds before and after the authored range.
        assert_eq!(sequence_frame(0, 2, 3, 0, 1), Some(1));
        assert_eq!(sequence_frame(7, 2, 3, 0, 1), Some(3));
        // Repeat cycles over the duration.
        assert_eq!(sequence_frame(5, 2, 3, 0, 2), Some(1));
        assert_eq!(sequence_frame(6, 2, 3, 0, 2), Some(2));
        // Ping-pong reflects at both ends and holds a single frame.
        assert_eq!(sequence_frame(2, 2, 3, 0, 3), Some(1));
        assert_eq!(sequence_frame(5, 2, 3, 0, 3), Some(2));
        assert_eq!(sequence_frame(6, 2, 3, 0, 3), Some(1));
        assert_eq!(sequence_frame(7, 2, 3, 0, 3), Some(2));
        assert_eq!(sequence_frame(9, 2, 1, 0, 3), Some(1));
        // Frame offset is applied after cycling.
        assert_eq!(sequence_frame(2, 2, 3, 4, 0), Some(5));
        assert_eq!(sequence_frame(5, 2, 3, 0, 2), Some(1));
    }
}
