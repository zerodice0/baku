//! Author Blender's nested node references and modifier bake records. Disk IO
//! is deliberately left to the command host and its file journal.
use super::{Edit, Handle, Key, NativeEngine, Result, ShimError, nested::geometry::field_layout};
use crate::blend_bridge::{self, SimzoneFiles};
use ba_blend::{Blend, Value};
use serde_json::{Value as Json, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

const MAX_NODES: usize = 100_000;
// Blender 5.3 keeps the historical identifier in serialized SDNA.
const MODIFIER_DIRECTORY: &str = "simulation_bake_directory";
const MAX_ARCHIVE: usize = 512 << 20;

#[derive(Clone, Debug)]
pub struct SimzoneTarget {
    pub modifier: Handle,
    pub id: i32,
    pub first: i32,
    pub last: i32,
    pub simulation: bool,
    pub disk: Option<PathBuf>,
    pub packed: bool,
}

pub struct SimzoneBake {
    pub target: SimzoneTarget,
    pub meta: Vec<(String, Vec<u8>)>,
    pub blobs: Vec<(String, Vec<u8>)>,
    size: usize,
}

fn bad(message: impl ToString) -> ShimError {
    ShimError::invalid(message)
}
fn map(error: anyhow::Error) -> ShimError {
    bad(format!("Geometry Nodes bake: {error:#}"))
}

fn write_row(
    e: &mut Edit<'_>,
    array: Key,
    i: usize,
    ty: &str,
    field: &str,
    value: i64,
) -> Result<()> {
    let (offset, width, stride) = field_layout(e, ty, field)?;
    let start = i * stride + offset;
    e.bytes_mut(array)?[start..start + width].copy_from_slice(&value.to_le_bytes()[..width]);
    Ok(())
}

struct References {
    sim: BTreeMap<i32, bool>,
}

fn sync_tree(
    e: &mut Edit<'_>,
    raw: Value<'_>,
    seen: &mut HashMap<u64, References>,
    active: &mut HashSet<u64>,
) -> Result<()> {
    if seen.contains_key(&raw.old()) {
        return Ok(());
    }
    if active.len() >= 64 || !active.insert(raw.old()) {
        return Err(bad("recursive or deeply nested Geometry Nodes group"));
    }
    let mut paths = BTreeMap::new();
    for node in raw.list("nodes").take(MAX_NODES + 1) {
        let identifier = node.int("identifier") as i32;
        match node.string("idname") {
            "GeometryNodeSimulationOutput" => {
                paths.insert((identifier, -1), true);
            }
            "GeometryNodeBake" => {
                paths.insert((identifier, -1), false);
            }
            "GeometryNodeGroup" => {
                if let Some(child) = node.follow("id").filter(|c| c.ty() == "bNodeTree") {
                    sync_tree(e, child, seen, active)?;
                    paths.extend(
                        seen[&child.old()]
                            .sim
                            .iter()
                            .map(|(&id, &sim)| ((identifier, id), sim)),
                    );
                }
            }
            _ => {}
        }
        if paths.len() > MAX_NODES {
            return Err(bad("nested bake node count limit"));
        }
    }
    let old: BTreeMap<_, _> = raw
        .array("nested_node_refs")
        .take(raw.int("nested_node_refs_num").clamp(0, MAX_NODES as i64) as usize)
        .map(|row| {
            (
                (
                    row.int("path.node_id") as i32,
                    row.int("path.id_in_node") as i32,
                ),
                row.int("id") as i32,
            )
        })
        .collect();
    let mut reserved: HashSet<_> = old.values().copied().collect();
    let mut next = 1i32;
    let mut ids = BTreeMap::new();
    let mut sim = BTreeMap::new();
    for (path, is_sim) in paths {
        let id = old.get(&path).copied().unwrap_or_else(|| {
            while !reserved.insert(next) {
                next += 1;
            }
            next
        });
        ids.insert(path, id);
        sim.insert(id, is_sim);
    }
    if ids != old {
        let key = Key::id(raw.old());
        let ptr = raw.ptr("nested_node_refs");
        let array = if ids.is_empty() {
            0
        } else {
            let array = e.add(raw.old(), "bNestedNodeRef", ids.len())?;
            for (i, (&(node, child), &id)) in ids.iter().enumerate() {
                write_row(e, array, i, "bNestedNodeRef", "id", i64::from(id))?;
                write_row(
                    e,
                    array,
                    i,
                    "bNestedNodeRef",
                    "path.node_id",
                    i64::from(node),
                )?;
                write_row(
                    e,
                    array,
                    i,
                    "bNestedNodeRef",
                    "path.id_in_node",
                    i64::from(child),
                )?;
            }
            array.old
        };
        e.ptr(key, "nested_node_refs", array)?;
        e.int(key, "nested_node_refs_num", ids.len() as i64)?;
        if ptr != 0 {
            e.delete(Key::data(raw.old(), ptr))?;
        }
    }
    active.remove(&raw.old());
    seen.insert(raw.old(), References { sim });
    Ok(())
}

fn mode_bits(modifier: Value<'_>, row: Value<'_>) -> i64 {
    let own = row.int("bake_target");
    if own == 0 {
        modifier.int("bake_target")
    } else {
        own
    }
}

fn remove_packed(e: &mut Edit<'_>, owner: u64, packed: Value<'_>) -> Result<()> {
    for (field, count) in [
        ("meta_files", "meta_files_num"),
        ("blob_files", "blob_files_num"),
    ] {
        for row in packed
            .array(field)
            .take(packed.int(count).clamp(0, MAX_NODES as i64) as usize)
        {
            if let Some(file) = row.follow("packed_file") {
                if file.ptr("data") != 0 {
                    e.delete(Key::data(owner, file.ptr("data")))?;
                }
                e.delete(Key::data(owner, file.old()))?;
            }
            if row.ptr("name") != 0 {
                e.delete(Key::data(owner, row.ptr("name")))?;
            }
        }
        if packed.ptr(field) != 0 {
            e.delete(Key::data(owner, packed.ptr(field)))?;
        }
    }
    e.delete(Key::data(owner, packed.old()))
}

fn pack(e: &mut Edit<'_>, owner: u64, bake: &SimzoneBake) -> Result<u64> {
    let packed = e.add(owner, "NodesModifierPackedBake", 1)?;
    for (field, count, files) in [
        ("meta_files", "meta_files_num", &bake.meta),
        ("blob_files", "blob_files_num", &bake.blobs),
    ] {
        if files.is_empty() {
            continue;
        }
        let array = e.add(owner, "NodesModifierBakeFile", files.len())?;
        e.ptr(packed, field, array.old)?;
        e.int(packed, count, files.len() as i64)?;
        for (i, (name, bytes)) in files.iter().enumerate() {
            let name = e.raw(owner, &[name.as_bytes(), &[0]].concat())?;
            let file = e.add(owner, "PackedFile", 1)?;
            let data = e.raw(owner, bytes)?;
            e.int(file, "size", bytes.len() as i64)?;
            e.ptr(file, "data", data.old)?;
            write_row(
                e,
                array,
                i,
                "NodesModifierBakeFile",
                "name",
                name.old as i64,
            )?;
            write_row(
                e,
                array,
                i,
                "NodesModifierBakeFile",
                "packed_file",
                file.old as i64,
            )?;
        }
    }
    Ok(packed.old)
}

fn count_bakes(modifier: Value<'_>) -> usize {
    modifier.int("bakes_num").clamp(0, MAX_NODES as i64) as usize
}

fn escape(name: &str) -> String {
    name.bytes()
        .map(|c| {
            if c.is_ascii_alphabetic() {
                char::from(c).to_string()
            } else {
                (c as i8).to_string()
            }
        })
        .collect()
}

fn frame_file(file: &Blend<'_>, frame: i32) -> Result<Blend<'static>> {
    let scene = super::scene(file).ok_or_else(|| bad("missing scene"))?;
    Ok(crate::blend_bridge::with_scene_time(file, scene, frame, 0.0)?)
}

pub(super) fn modifier_option_get(modifier: Value<'_>, path: &str) -> Option<Json> {
    match path {
        "bake_target"=>Some(json!(if modifier.int(path)==2 {"DISK"} else {"PACKED"})),
        "bake_directory"=>Some(json!(modifier.string(MODIFIER_DIRECTORY))),
        "bakes"=>Some(Json::Array(modifier.array("bakes").take(count_bakes(modifier)).map(|row|json!({
            "bake_id":row.int("id"),
            "bake_size":row.int("bake_size"),
            "bake_mode":if row.int("bake_mode")==1 {"STILL"} else {"ANIMATION"},
            "bake_target":match row.int("bake_target") {1=>"PACKED",2=>"DISK",_=>"INHERIT"},
            "frame_start":row.int("frame_start"),
            "frame_end":row.int("frame_end"),
            "use_custom_simulation_frame_range":row.int("flag")&1!=0,
            "use_custom_path":row.int("flag")&2!=0,
            "directory":row.string("directory")
        })).collect())),
        _=>None,
    }
}

fn target_value(value: &Json, inherit: bool) -> Result<i64> {
    match value.as_str() {
        Some("INHERIT") if inherit => Ok(0),
        Some("PACKED") => Ok(1),
        Some("DISK") => Ok(2),
        _ => Err(bad("invalid Geometry Nodes bake target")),
    }
}

fn set_directory(e: &mut Edit<'_>, owner: u64, old: u64, value: &Json) -> Result<u64> {
    let dir = value
        .as_str()
        .filter(|s| !s.contains('\0'))
        .ok_or_else(|| bad("invalid bake directory"))?;
    let ptr = if dir.is_empty() {
        0
    } else {
        e.raw(owner, &[dir.as_bytes(), &[0]].concat())?.old
    };
    if old != 0 {
        e.delete(Key::data(owner, old))?;
    }
    Ok(ptr)
}

impl NativeEngine {
    pub fn simzone_archive_paths(&self, object: Handle, modifier: Handle, id: i32) -> Result<Option<(bool, Option<PathBuf>, String)>> {
        let raw = self.value(modifier)?;
        if raw.ty() != "NodesModifierData" { return Ok(None); }
        let Some(row) = raw.array("bakes").take(count_bakes(raw)).find(|r| r.int("id") == i64::from(id)) else { return Ok(None); };
        let path = self.file_path();
        let root = Path::new(&path);
        let base = root.parent().unwrap_or(Path::new("."));
        let original = blend_bridge::simzone_disk_dir(raw, row, base);
        let local = if let Some(stem) = root.file_stem().and_then(|s| s.to_str()) {
            format!("//blendcache_{stem}/{}_{}/{id}", escape(&self.value(object)?.id_name()), escape(raw.string("modifier.name")))
        } else {
            String::new()
        };
        Ok(Some((row.ptr("packed") != 0, original, local)))
    }

    pub fn simzone_archive_read(&self, modifier: Handle, id: i32) -> Result<[Vec<(String, Vec<u8>)>; 2]> {
        let raw = self.value(modifier)?;
        let row = raw.array("bakes").take(count_bakes(raw)).find(|r| r.int("id") == i64::from(id))
            .and_then(|r| r.follow("packed")).ok_or_else(|| bad("missing packed bake"))?;
        let mut files: [Vec<(String, Vec<u8>)>; 2] = std::array::from_fn(|_| Vec::new());
        let mut size = 0usize;
        for (index, (field, count)) in [("meta_files", "meta_files_num"), ("blob_files", "blob_files_num")].into_iter().enumerate() {
            for entry in row.array(field).take(row.int(count).clamp(0, MAX_NODES as i64) as usize) {
                let packed = entry.follow("packed_file").ok_or_else(|| bad("missing packed bake file"))?;
                let n = usize::try_from(packed.int("size")).map_err(|_| bad("invalid bake file size"))?;
                size = size.saturating_add(n);
                if size > MAX_ARCHIVE { return Err(bad("geometry bake archive size limit")); }
                let bytes = if n == 0 { &[] } else { packed.data("data").and_then(|v| v.get(..n)).ok_or_else(|| bad("truncated packed bake file"))? };
                files[index].push((entry.string("name").to_owned(), bytes.to_vec()));
            }
        }
        Ok(files)
    }

    pub fn simzone_archive_pack(&mut self, modifier: Handle, id: i32, [meta, blobs]: [Vec<(String, Vec<u8>)>; 2]) -> Result<()> {
        let size = meta.iter().chain(&blobs).map(|(_, b)| b.len()).sum::<usize>();
        if size > MAX_ARCHIVE { return Err(bad("geometry bake archive size limit")); }
        let target = SimzoneTarget { modifier, id, first: self.frame(), last: self.frame(), simulation: false, disk: None, packed: false };
        self.simzone_install(&[SimzoneBake { target, meta, blobs, size }])?;
        self.simzone_modifier_option(modifier, &format!("bakes.{id}.bake_target"), &json!("PACKED"))?;
        self.simzone_forget(self.handle(Key::id(modifier.owner()))?);
        Ok(())
    }

    pub fn simzone_archive_unpack(&mut self, modifier: Handle, id: i32, custom: Option<&str>) -> Result<()> {
        self.writable(modifier)?;
        self.edit(|edit| {
            let raw = edit.value(modifier.key)?;
            let (i, row) = raw.array("bakes").take(count_bakes(raw)).enumerate().find(|(_, r)| r.int("id") == i64::from(id))
                .ok_or_else(|| bad("missing modifier bake row"))?;
            let owner = modifier.owner();
            let array = Key::data(owner, raw.ptr("bakes"));
            if let Some(packed) = row.follow("packed") { remove_packed(edit, owner, packed)?; }
            write_row(edit, array, i, "NodesModifierBake", "packed", 0)?;
            write_row(edit, array, i, "NodesModifierBake", "bake_target", 2)?;
            if let Some(directory) = custom {
                let ptr = set_directory(edit, owner, row.ptr("directory"), &json!(directory))?;
                write_row(edit, array, i, "NodesModifierBake", "directory", ptr as i64)?;
                write_row(edit, array, i, "NodesModifierBake", "flag", row.int("flag") | 2)?;
            }
            Ok(())
        })?;
        self.simzone_forget(self.handle(Key::id(modifier.owner()))?);
        Ok(())
    }

    pub(crate) fn simzone_modifier_option(
        &mut self,
        modifier: Handle,
        path: &str,
        value: &Json,
    ) -> Result<bool> {
        if !matches!(path, "bake_directory" | "bake_target") && !path.starts_with("bakes.") {
            return Ok(false);
        }
        self.writable(modifier)?;
        self.edit(|e| {
            let raw = e.value(modifier.key)?;
            let owner = modifier.owner();
            match path {
                "bake_target" => e.int(modifier.key, path, target_value(value, false)?)?,
                "bake_directory" => {
                    let ptr = set_directory(e, owner, raw.ptr(MODIFIER_DIRECTORY), value)?;
                    e.ptr(modifier.key, MODIFIER_DIRECTORY, ptr)?;
                }
                _ => {
                    let (id, field) = path
                        .strip_prefix("bakes.")
                        .and_then(|s| s.split_once('.'))
                        .ok_or_else(|| bad("invalid bake property path"))?;
                    let id = id.parse::<i64>().map_err(|_| bad("invalid bake id"))?;
                    let (i, row) = raw
                        .array("bakes")
                        .take(count_bakes(raw))
                        .enumerate()
                        .find(|(_, r)| r.int("id") == id)
                        .ok_or_else(|| bad("missing modifier bake"))?;
                    let (field, bits) = match field {
                        "bake_target" => (field, target_value(value, true)?),
                        "bake_mode" => (
                            field,
                            match value.as_str() {
                                Some("STILL") => 1,
                                Some("ANIMATION") => 0,
                                _ => return Err(bad("invalid bake mode")),
                            },
                        ),
                        "frame_start" | "frame_end" => (
                            field,
                            value
                                .as_i64()
                                .filter(|&v| i32::try_from(v).is_ok())
                                .ok_or_else(|| bad("invalid bake frame"))?,
                        ),
                        "directory" => (
                            field,
                            set_directory(e, owner, row.ptr(field), value)? as i64,
                        ),
                        "use_custom_path" | "use_custom_simulation_frame_range" => {
                            let mask = if field == "use_custom_path" { 2 } else { 1 };
                            let set = value
                                .as_bool()
                                .ok_or_else(|| bad("expected Boolean bake flag"))?;
                            (
                                "flag",
                                if set {
                                    row.int("flag") | mask
                                } else {
                                    row.int("flag") & !mask
                                },
                            )
                        }
                        _ => return Err(bad("unknown or read-only bake property")),
                    };
                    write_row(
                        e,
                        Key::data(owner, raw.ptr("bakes")),
                        i,
                        "NodesModifierBake",
                        field,
                        bits,
                    )?;
                }
            }
            Ok(true)
        })
    }

    pub fn simzone_forget(&self, object: Handle) {
        blend_bridge::forget_simzone(object.old());
    }

    pub fn simzone_has_bakes(&self, object: Handle) -> Result<bool> {
        let mut seen = HashSet::new();
        let mut groups: Vec<_> = self
            .value(object)?
            .list("modifiers")
            .filter(|m| m.ty() == "NodesModifierData")
            .filter_map(|m| m.follow("node_group"))
            .collect();
        while let Some(tree) = groups.pop() {
            if !seen.insert(tree.old()) {
                continue;
            }
            if seen.len() > MAX_NODES {
                return Err(bad("nested bake group count limit"));
            }
            for node in tree.list("nodes") {
                match node.string("idname") {
                    "GeometryNodeSimulationOutput" | "GeometryNodeBake" => return Ok(true),
                    "GeometryNodeGroup" => groups.extend(node.follow("id")),
                    _ => {}
                }
            }
        }
        Ok(false)
    }

    pub fn simzone_prepare_modifier(&mut self, modifier: Handle) -> Result<()> {
        let raw = self.value(modifier)?;
        if raw.ty() != "NodesModifierData" {
            return Ok(());
        }
        let name = raw.string("modifier.name").to_owned();
        let object = self.handle(Key::id(modifier.owner()))?;
        if self.writable(object).is_ok() {
            self.simzone_targets_impl(object, Some(&name), None, false, None, true)?;
        }
        Ok(())
    }

    pub fn simzone_targets(
        &mut self,
        object: Handle,
        modifier_name: Option<&str>,
        id: Option<i32>,
        simulation_only: bool,
        range: Option<(i32, i32)>,
    ) -> Result<Vec<SimzoneTarget>> {
        self.simzone_targets_impl(object, modifier_name, id, simulation_only, range, false)
    }

    fn simzone_targets_impl(
        &mut self,
        object: Handle,
        modifier_name: Option<&str>,
        id: Option<i32>,
        simulation_only: bool,
        range: Option<(i32, i32)>,
        prepare_only: bool,
    ) -> Result<Vec<SimzoneTarget>> {
        self.writable(object)?;
        let scene_range = blend_bridge::simzone_scene_range(self.document()).map_err(map)?;
        let document_path = self.file_path();
        let base = Path::new(&document_path).parent().unwrap_or(Path::new("."));
        let modifiers = self.modifiers(object)?;
        let object_name = self.value(object)?.id_name().to_owned();
        let mut out = Vec::new();
        for modifier in modifiers {
            let raw = self.value(modifier)?;
            if raw.ty() != "NodesModifierData"
                || modifier_name.is_some_and(|s| s != raw.string("modifier.name"))
            {
                continue;
            }
            let Some(tree) = raw.follow("node_group") else {
                continue;
            };
            let tree_addr = tree.old();
            let original_bakes = raw.ptr("bakes");
            let old: BTreeMap<_, _> = raw
                .array("bakes")
                .take(count_bakes(raw))
                .map(|b| (b.int("id") as i32, b.bytes().to_vec()))
                .collect();
            let mut refs = HashMap::new();
            let mut active = HashSet::new();
            let default_path = if raw.int("bake_target") == 2
                && raw.string(MODIFIER_DIRECTORY).is_empty()
                && !document_path.is_empty()
            {
                Some(format!(
                    "//blendcache_{}/{}_{}",
                    Path::new(&document_path)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .ok_or_else(|| bad("invalid blend file name"))?,
                    escape(&object_name),
                    escape(raw.string("modifier.name"))
                ))
            } else {
                None
            };
            self.edit(|e| {
                let tree = Key::id(tree_addr).value(e.file)?;
                sync_tree(e, tree, &mut refs, &mut active)?;
                let sim = &refs[&tree_addr].sim;
                let register = sim.keys().any(|id| !old.contains_key(id));
                if !sim.is_empty() && (register || range.is_some()) {
                    let mut rows = old.clone();
                    for id in sim.keys() {
                        rows.entry(*id).or_default();
                    }
                    let rows_len = rows.len();
                    let array = e.add(object.old(), "NodesModifierBake", rows_len)?;
                    let (_, _, stride) = field_layout(e, "NodesModifierBake", "id")?;
                    let raw = e.value(modifier.key)?;
                    let row_flag: HashMap<_, _> = raw
                        .array("bakes")
                        .take(count_bakes(raw))
                        .map(|b| (b.int("id") as i32, b.int("flag")))
                        .collect();
                    for (i, (row_id, bytes)) in rows.into_iter().enumerate() {
                        if !bytes.is_empty() {
                            e.bytes_mut(array)?[i * stride..(i + 1) * stride]
                                .copy_from_slice(&bytes);
                        } else {
                            write_row(e, array, i, "NodesModifierBake", "id", i64::from(row_id))?;
                            write_row(e, array, i, "NodesModifierBake", "bake_mode", 1)?;
                            write_row(e, array, i, "NodesModifierBake", "frame_start", 1)?;
                            write_row(e, array, i, "NodesModifierBake", "frame_end", 100)?;
                        }
                        if let Some((first, last)) = range.filter(|_| {
                            sim.contains_key(&row_id) && id.is_none_or(|id| id == row_id)
                        }) {
                            write_row(
                                e,
                                array,
                                i,
                                "NodesModifierBake",
                                "flag",
                                row_flag.get(&row_id).copied().unwrap_or(0) | 1,
                            )?;
                            write_row(
                                e,
                                array,
                                i,
                                "NodesModifierBake",
                                "frame_start",
                                i64::from(first),
                            )?;
                            write_row(
                                e,
                                array,
                                i,
                                "NodesModifierBake",
                                "frame_end",
                                i64::from(last),
                            )?;
                        }
                    }
                    e.ptr(modifier.key, "bakes", array.old)?;
                    e.int(modifier.key, "bakes_num", rows_len as i64)?;
                    if original_bakes != 0 {
                        e.delete(Key::data(object.old(), original_bakes))?;
                    }
                }
                if !sim.is_empty()
                    && let Some(path) = &default_path
                {
                    let bytes = e.raw(object.old(), &[path.as_bytes(), &[0]].concat())?;
                    e.ptr(modifier.key, MODIFIER_DIRECTORY, bytes.old)?;
                }
                Ok(())
            })?;
            if prepare_only {
                continue;
            }
            let raw = self.value(modifier)?;
            for row in raw.array("bakes").take(count_bakes(raw)) {
                let row_id = row.int("id") as i32;
                let Some(&simulation) = refs[&tree_addr].sim.get(&row_id) else {
                    continue;
                };
                if (simulation_only && !simulation) || id.is_some_and(|id| id != row_id) {
                    continue;
                }
                let (first, last) = if !simulation && row.int("bake_mode") == 1 {
                    (self.frame(), self.frame())
                } else if row.int("flag") & 1 != 0 {
                    (row.int("frame_start") as i32, row.int("frame_end") as i32)
                } else {
                    scene_range
                };
                let disk = if mode_bits(raw, row) == 2 {
                    Some(
                        blend_bridge::simzone_disk_dir(raw, row, base).ok_or_else(|| {
                            bad("disk bake requires a valid directory in a saved .blend")
                        })?,
                    )
                } else {
                    None
                };
                out.push(SimzoneTarget {
                    modifier,
                    id: row_id,
                    first,
                    last: last.max(first),
                    simulation,
                    disk,
                    packed: row.ptr("packed") != 0,
                });
            }
        }
        Ok(out)
    }

    pub fn simzone_collect(
        &self,
        object: Handle,
        targets: Vec<SimzoneTarget>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Vec<SimzoneBake>> {
        self.simzone_forget(object);
        let mut out: Vec<_> = targets
            .into_iter()
            .map(|target| SimzoneBake {
                target,
                meta: Vec::new(),
                blobs: Vec::new(),
                size: 0,
            })
            .collect();
        let Some(first) = out.iter().map(|t| t.target.first).min() else {
            return Ok(out);
        };
        let last = out
            .iter()
            .map(|t| t.target.last)
            .max()
            .expect("nonempty targets");
        if i64::from(last) - i64::from(first) >= MAX_NODES as i64 {
            return Err(bad("geometry bake frame limit"));
        }
        let path = self.file_path();
        let base = Path::new(&path).parent().unwrap_or(Path::new("."));
        let document = self.document();
        let mut total = 0usize;
        for frame in first..=last {
            if cancelled() {
                return Err(bad("geometry nodes bake cancelled"));
            }
            let mut modifiers = HashMap::<u64, HashSet<i32>>::new();
            for t in out
                .iter()
                .filter(|t| (t.target.first..=t.target.last).contains(&frame))
            {
                modifiers
                    .entry(t.target.modifier.old())
                    .or_default()
                    .insert(t.target.id);
            }
            if modifiers.is_empty() {
                continue;
            }
            let file = frame_file(document, frame)?;
            for (modifier, ids) in modifiers {
                let mut warnings = Vec::new();
                let result = blend_bridge::capture_simzone_frame(
                    object.old(),
                    modifier,
                    ids.clone(),
                    || {
                        let _ = blend_bridge::evaluate_polygon_mesh(
                            &file,
                            base,
                            object.old(),
                            &mut warnings,
                        );
                    },
                );
                let mut files = result.map_err(|err| {
                    bad(format!("frame {frame}: {err:#} {}", warnings.join("; ")))
                })?;
                for bake in out
                    .iter_mut()
                    .filter(|t| t.target.modifier.old() == modifier && ids.contains(&t.target.id))
                {
                    let SimzoneFiles {
                        mut meta,
                        mut blobs,
                    } = files.remove(&bake.target.id).ok_or_else(|| {
                        bad(format!(
                            "bake node {} is not evaluated at frame {frame}",
                            bake.target.id
                        ))
                    })?;
                    let size = meta
                        .iter()
                        .chain(&blobs)
                        .map(|(_, b)| b.len())
                        .sum::<usize>();
                    bake.size = bake.size.saturating_add(size);
                    total = total.saturating_add(size);
                    if total > MAX_ARCHIVE {
                        return Err(bad("geometry bake archive size limit"));
                    }
                    bake.meta.append(&mut meta);
                    bake.blobs.append(&mut blobs);
                }
            }
        }
        Ok(out)
    }

    pub fn simzone_install(&mut self, bakes: &[SimzoneBake]) -> Result<()> {
        self.simzone_patch(bakes.iter().map(|b| (&b.target, Some(b))).collect())
    }

    pub fn simzone_clear_packed(&mut self, targets: &[SimzoneTarget]) -> Result<()> {
        self.simzone_patch(targets.iter().map(|target| (target, None)).collect())
    }

    fn simzone_patch(
        &mut self,
        changes: Vec<(&SimzoneTarget, Option<&SimzoneBake>)>,
    ) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        self.edit(|e| {
            for (target, bake) in changes {
                let raw = target.modifier.key.value(e.file)?;
                let owner = target.modifier.owner();
                let Some((i, row)) = raw
                    .array("bakes")
                    .take(count_bakes(raw))
                    .enumerate()
                    .find(|(_, r)| r.int("id") == i64::from(target.id))
                else {
                    return Err(bad("missing modifier bake row"));
                };
                if let Some(old) = row.follow("packed") {
                    remove_packed(e, owner, old)?;
                }
                let len = bake.map_or(0, |b| b.size);
                let ptr = match bake {
                    Some(b) if target.disk.is_none() => pack(e, owner, b)?,
                    _ => 0,
                };
                let array = Key::data(owner, raw.ptr("bakes"));
                write_row(e, array, i, "NodesModifierBake", "packed", ptr as i64)?;
                write_row(e, array, i, "NodesModifierBake", "bake_size", len as i64)?;
            }
            Ok(())
        })
    }
}
