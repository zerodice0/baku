//! Authoring operations on `NativeEngine`: timeline markers, shape keys, hair curves,
//! empty vertex groups, world & compositor default trees, active node selection,
//! object bounds/raycast, dirty image tracking/scaling, datablock copy and orphan purge.

use super::edit::{Edit, Key};
use super::{Handle, Kind, NativeEngine, Result, ShimError, unique_name};
use ba_blend::{Endian, Value as Record};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

fn write_f32_bytes(endian: Endian, floats: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(floats.len() * 4);
    for &v in floats {
        match endian {
            Endian::Little => out.extend_from_slice(&v.to_le_bytes()),
            Endian::Big => out.extend_from_slice(&v.to_be_bytes()),
        }
    }
    out
}

fn write_i32_bytes(endian: Endian, ints: &[i32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ints.len() * 4);
    for &v in ints {
        match endian {
            Endian::Little => out.extend_from_slice(&v.to_le_bytes()),
            Endian::Big => out.extend_from_slice(&v.to_be_bytes()),
        }
    }
    out
}

fn read_f32s(endian: Endian, bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&b| match endian {
            Endian::Little => f32::from_le_bytes(b),
            Endian::Big => f32::from_be_bytes(b),
        })
        .collect()
}

pub(super) fn write_uint_slice(endian: Endian, dst: &mut [u8], value: u64) -> Result<()> {
    if dst.is_empty() || dst.len() > 8 || (dst.len() < 8 && value >= (1u64 << (8 * dst.len()))) {
        return Err(ShimError::range("value does not fit SDNA field"));
    }
    match endian {
        Endian::Little => dst.copy_from_slice(&value.to_le_bytes()[..dst.len()]),
        Endian::Big => dst.copy_from_slice(&value.to_be_bytes()[8 - dst.len()..]),
    }
    Ok(())
}

pub(super) fn read_uint_slice(endian: Endian, src: &[u8]) -> u64 {
    match (endian, src.len()) {
        (Endian::Little, 4) => u64::from(u32::from_le_bytes(src.try_into().unwrap())),
        (Endian::Big, 4) => u64::from(u32::from_be_bytes(src.try_into().unwrap())),
        (Endian::Little, 8) => u64::from_le_bytes(src.try_into().unwrap()),
        (Endian::Big, 8) => u64::from_be_bytes(src.try_into().unwrap()),
        _ => 0,
    }
}

pub(super) fn walk_pointer_offsets(
    dna: &ba_blend::Dna,
    sdna: usize,
    count: usize,
    ptr_size: usize,
    mut visit: impl FnMut(usize, bool),
) {
    fn walk(
        dna: &ba_blend::Dna,
        sdna: usize,
        base: usize,
        ptr_size: usize,
        visit: &mut impl FnMut(usize, bool),
    ) {
        let Some(st) = dna.structure(sdna) else { return };
        for f in &st.fields {
            if f.pointer {
                let array = dna.field_name(f).starts_with("**");
                for k in 0..f.count {
                    visit(base + f.offset + k * ptr_size, array);
                }
            } else if let Some(sub) = dna.find(dna.type_name(f.ty)) {
                let size = dna.structure(sub).map_or(0, |s| s.size);
                if size != 0 {
                    for k in 0..f.count {
                        walk(dna, sub, base + f.offset + k * size, ptr_size, visit);
                    }
                }
            }
        }
    }

    let stride = dna.structure(sdna).map_or(0, |s| s.size);
    for i in 0..count {
        walk(dna, sdna, i * stride, ptr_size, &mut visit);
    }
}

pub(super) fn write_array_elem_uint(
    e: &mut Edit<'_>,
    key: Key,
    ty: &str,
    index: usize,
    field: &str,
    value: u64,
) -> Result<()> {
    let (endian, stride, offset, size) = {
        let dna = e.file.dna();
        let sdna = dna
            .find(ty)
            .ok_or_else(|| ShimError::unsupported(format!("missing SDNA type {ty}")))?;
        let stride = dna
            .structure(sdna)
            .ok_or_else(|| ShimError::unsupported(format!("missing SDNA struct {ty}")))?
            .size;
        let f = dna
            .field(sdna, field)
            .ok_or_else(|| ShimError::missing(format!("missing {ty}.{field}")))?;
        (e.file.header().endian, stride, f.offset, f.size)
    };
    let start = index
        .checked_mul(stride)
        .and_then(|v| v.checked_add(offset))
        .ok_or_else(|| ShimError::range("struct array offset overflow"))?;
    let end = start
        .checked_add(size)
        .ok_or_else(|| ShimError::range("struct array offset overflow"))?;
    let dst = e.bytes_mut(key)?;
    let slice = dst
        .get_mut(start..end)
        .ok_or_else(|| ShimError::range("struct array field outside block"))?;
    write_uint_slice(endian, slice, value)
}

fn unique_child_name_in(base: &str, max_len: usize, existing: &[String]) -> String {
    let trimmed = if base.len() > max_len {
        let mut end = max_len;
        while !base.is_char_boundary(end) {
            end -= 1;
        }
        &base[..end]
    } else {
        base
    };
    if !existing.iter().any(|s| s == trimmed) {
        return trimmed.to_owned();
    }
    let (stem, mut number) = trimmed
        .rsplit_once('.')
        .filter(|(_, suffix)| suffix.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|(stem, suffix)| suffix.parse::<i32>().ok().map(|n| (stem, i64::from(n))))
        .unwrap_or((trimmed, 0));
    loop {
        number += 1;
        let suffix = format!(".{number:03}");
        let keep = max_len.saturating_sub(suffix.len());
        let mut end = stem.len().min(keep);
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        let cand = format!("{}{suffix}", &stem[..end]);
        if !existing.iter().any(|s| s == &cand) {
            return cand;
        }
    }
}

impl NativeEngine {
    /// Update an FCurve's `data_path` (`rna_path` string allocation).
    pub fn set_fcurve_data_path(&mut self, curve: Handle, path: &str) -> Result<()> {
        if self.value(curve)?.ty() != "FCurve" {
            return Err(ShimError::invalid("expected an FCurve"));
        }
        if path.is_empty() || path.contains('\0') || path.len() > 4096 {
            return Err(ShimError::value("invalid animation data path"));
        }
        let owner = curve.owner();
        if let Some(owner_val) = self.document().get(owner)
            && owner_val.ptr("id.lib") != 0
        {
            return Err(ShimError::linked("cannot edit linked data"));
        }
        let mut raw = path.as_bytes().to_vec();
        raw.push(0);
        let curve_old = curve.old();
        self.edit(move |e| {
            let curve_key = Key::data(owner, curve_old);
            let old_path = e.value(curve_key)?.ptr("rna_path");
            let key = e.raw(owner, &raw)?;
            e.ptr(curve_key, "rna_path", key.old)?;
            if old_path != 0 && old_path != key.old {
                let _ = e.delete(Key::data(owner, old_path));
            }
            Ok(())
        })
    }

    // ---- Timeline markers ----

    pub fn timeline_marker_new(&mut self, scene: Handle, name: &str, frame: i32) -> Result<Handle> {
        if !matches!(self.value(scene)?.ty(), "Scene" | "bAction") {
            return Err(ShimError::invalid("expected a Scene or Action"));
        }
        if name.contains('\0') || name.len() >= 64 {
            return Err(ShimError::value("marker name must be < 64 UTF-8 bytes without NUL"));
        }
        self.writable(scene)?;
        let scene_key = scene.key;
        let name = name.to_owned();
        let key = self.edit(move |e| {
            let item = e.add(scene_key.owner, "TimeMarker", 1)?;
            e.string(item, "name", &name)?;
            e.int(item, "frame", i64::from(frame))?;
            e.int(item, "flag", 1)?;
            e.push(scene_key, "markers", item)?;
            Ok(item)
        })?;
        self.handle(key)
    }

    /// Copy either to the head of the current marker list, or to the tail of another scene.
    pub fn timeline_marker_copy(
        &mut self,
        destination: Handle,
        source: Handle,
        frame: i32,
        prepend: bool,
    ) -> Result<Handle> {
        let record = self.value(source)?;
        if record.ty() != "TimeMarker" || !matches!(self.value(destination)?.ty(), "Scene" | "bAction") {
            return Err(ShimError::value("expected a marker and a scene or action"));
        }
        if record.ptr("prop") != 0 {
            return Err(ShimError::unsupported("copying marker custom properties is not supported"));
        }
        self.writable(destination)?;
        let name = record.string("name").to_owned();
        let camera = record.ptr("camera");
        let flag = if prepend { 1 } else { record.int("flag") };
        let key = self.edit(|e| {
            let item = e.add(destination.owner(), "TimeMarker", 1)?;
            e.string(item, "name", &name)?;
            e.int(item, "frame", frame.into())?;
            e.int(item, "flag", flag)?;
            e.ptr(item, "camera", camera)?;
            if prepend {
                e.prepend(destination.key, "markers", item)?;
            } else {
                e.push(destination.key, "markers", item)?;
            }
            Ok(item)
        })?;
        self.handle(key)
    }

    pub fn timeline_marker_offset(&mut self, marker: Handle, offset: i32) -> Result<()> {
        let record = self.value(marker)?;
        if record.ty() != "TimeMarker" {
            return Err(ShimError::value("expected a TimelineMarker"));
        }
        self.writable(marker)?;
        let frame = (record.int("frame") as i32)
            .checked_add(offset)
            .ok_or_else(|| ShimError::range("marker frame overflow"))?;
        self.edit(|e| e.int(marker.key, "frame", frame.into()))
    }

    pub fn timeline_marker_switch_camera(&mut self, scene: Handle, frame: i32) -> Result<()> {
        let record = self.value(scene)?;
        if record.ty() != "Scene" {
            return Err(ShimError::value("expected a Scene"));
        }
        if record.int("r.mode") & (1 << 12) != 0 { // R_NO_CAMERA_SWITCH
            return Ok(());
        }
        let mut past = None;
        let mut earliest = None;
        for marker in record.list("markers") {
            let Some(camera) = marker.follow("camera") else { continue; };
            if camera.int("visibility_flag") & (1 << 2) != 0 { // OB_HIDE_RENDER
                continue;
            }
            let position = marker.int("frame");
            if position <= i64::from(frame) && past.is_none_or(|(prev, _)| position > prev) {
                past = Some((position, camera.old()));
            }
            if earliest.is_none_or(|(prev, _)| position < prev) {
                earliest = Some((position, camera.old()));
            }
        }
        if let Some((_, camera)) = past.or(earliest)
            && record.ptr("camera") != camera
        {
            self.set_ptr(scene, "camera", Some(self.handle(Key::id(camera))?))?;
        }
        Ok(())
    }

    pub fn timeline_marker_remove(&mut self, scene: Handle, marker: Handle) -> Result<()> {
        let collection = match self.value(scene)?.ty() {
            "Scene" => "timeline_markers",
            "bAction" => "pose_markers",
            _ => return Err(ShimError::invalid("expected a Scene or Action")),
        };
        if self.value(marker)?.ty() != "TimeMarker" {
            return Err(ShimError::invalid("expected a TimelineMarker"));
        }
        self.writable(scene)?;
        if !self.collection_items(scene, collection)?.contains(&marker) {
            return Err(ShimError::missing("marker does not belong to this data-block"));
        }
        let scene_key = scene.key;
        let marker_key = marker.key;
        let custom = self.value(marker)?.ptr("prop");
        self.edit(move |e| {
            e.unlink(scene_key, "markers", marker_key)?;
            if custom != 0 {
                super::custom::delete_property_tree(e, Key::data(scene_key.owner, custom))?;
            }
            e.delete(marker_key)
        })
    }

    pub fn timeline_markers_clear(&mut self, scene: Handle) -> Result<()> {
        let markers = self.collection_items(scene, "timeline_markers")?;
        for m in markers.into_iter().rev() {
            self.timeline_marker_remove(scene, m)?;
        }
        Ok(())
    }

    // ---- Empty vertex group creation ----

    pub fn vertex_group_new(&mut self, h: Handle, name: &str) -> Result<Handle> {
        let base = if name.is_empty() { "Group" } else { name };
        if base.contains('\0') || base.len() >= 64 {
            return Err(ShimError::value("vertex group name must be 1..63 bytes without NUL"));
        }
        let obj_v = self.value(h)?;
        let (target_owner, target_key, list_field, act_field) = if obj_v.ty() == "Object" {
            self.writable(h)?;
            if !matches!(obj_v.int("type"),1|22|30) {
                return Err(ShimError::invalid("object type does not support vertex groups"));
            }
            let defbase_nonempty = obj_v.list("defbase").next().is_some();
            if !defbase_nonempty
                && let Some(mesh_v) = obj_v.follow("data").filter(|d| matches!(d.ty(),"Mesh"|"Lattice"|"GreasePencil"))
                && mesh_v.field("vertex_group_names").is_some()
            {
                let mesh_h = self.handle(Key::id(mesh_v.old()))?;
                self.writable(mesh_h)?;
                (
                    mesh_h.owner(),
                    mesh_h.key,
                    "vertex_group_names",
                    Some((mesh_h.key, "vertex_group_active_index")),
                )
            } else {
                (h.owner(), h.key, "defbase", Some((h.key, "actdef")))
            }
        } else if obj_v.ty() == "Mesh" && obj_v.field("vertex_group_names").is_some() {
            self.writable(h)?;
            (
                h.owner(),
                h.key,
                "vertex_group_names",
                Some((h.key, "vertex_group_active_index")),
            )
        } else {
            return Err(ShimError::invalid("expected a mesh Object"));
        };
        let existing: Vec<String> = self
            .value(target_key.value(self.document()).ok().map_or(h, |_| {
                self.handle(target_key).unwrap_or(h)
            }))?
            .list(list_field)
            .map(|g| g.string("name").to_owned())
            .collect();
        let unique = unique_child_name_in(base, 63, &existing);
        let new_count = (existing.len() + 1) as i64;
        let group_key = self.edit(move |e| {
            let item = e.add(target_owner, "bDeformGroup", 1)?;
            e.string(item, "name", &unique)?;
            e.push(target_key, list_field, item)?;
            if let Some((ak, af)) = act_field
                && e.value(ak)?.field(af).is_some()
            {
                e.int(ak, af, new_count)?;
            }
            Ok(item)
        })?;
        self.handle(group_key)
    }

    pub fn vertex_group_active_index(&self, object: Handle) -> Result<i32> {
        let v = self.value(object)?;
        if v.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        let groups = self.collection_items(object, "vertex_groups")?;
        if groups.is_empty() {
            return Ok(-1);
        }
        let raw = if v.list("defbase").next().is_none()
            && let Some(mesh_v) = v.follow("data").filter(|d| matches!(d.ty(),"Mesh"|"Lattice"|"GreasePencil"))
            && mesh_v.field("vertex_group_active_index").is_some()
        {
            mesh_v.int("vertex_group_active_index")
        } else {
            v.int("actdef")
        };
        let idx = (raw - 1).clamp(0, groups.len() as i64 - 1);
        Ok(idx as i32)
    }

    pub fn set_vertex_group_active_index(&mut self, object: Handle, index: i32) -> Result<()> {
        let v = self.value(object)?;
        if v.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        self.writable(object)?;
        let groups = self.collection_items(object, "vertex_groups")?;
        if groups.is_empty() {
            return Err(ShimError::range("object has no vertex groups"));
        }
        if index < 0 || (index as usize) >= groups.len() {
            return Err(ShimError::range("vertex group active_index out of range"));
        }
        let one_based = i64::from(index) + 1;
        let mesh_key = if v.list("defbase").next().is_none()
            && let Some(mesh_v) = v.follow("data").filter(|d| matches!(d.ty(),"Mesh"|"Lattice"|"GreasePencil"))
            && mesh_v.field("vertex_group_active_index").is_some()
        {
            let mh = self.handle(Key::id(mesh_v.old()))?;
            self.writable(mh)?;
            Some(mh.key)
        } else {
            None
        };
        let ob_key = object.key;
        self.edit(move |e| {
            if let Some(mk) = mesh_key {
                e.int(mk, "vertex_group_active_index", one_based)?;
            }
            if e.value(ob_key)?.field("actdef").is_some() {
                e.int(ob_key, "actdef", one_based)?;
            }
            Ok(())
        })
    }

    // ---- Shape keys (`Key` + `KeyBlock`) ----

    pub fn shape_key_add(
        &mut self,
        object: Handle,
        name: &str,
        from_mix: bool,
    ) -> Result<Handle> {
        let ob = self.value(object)?;
        if ob.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        self.writable(object)?;
        let mesh_old = ob
            .follow("data")
            .filter(|d| d.ty() == "Mesh")
            .map(Record::old)
            .ok_or_else(|| ShimError::invalid("shape keys require a Mesh object"))?;
        let mesh_h = self.handle(Key::id(mesh_old))?;
        self.writable(mesh_h)?;
        let existing_key_old = self.value(mesh_h)?.ptr("key");
        let points = if from_mix && existing_key_old != 0 {
            self.mesh_shape_key_mix(object, mesh_h)?
        } else {
            self.mesh_read(mesh_h)?.positions.into_vec()
        };
        let endian = self.document().header().endian;
        let raw_bytes = write_f32_bytes(endian, points.as_flattened());
        let totelem = points.len() as i64;
        let requested = if name.is_empty() { "Key" } else { name }.to_owned();
        let ob_key = object.key;
        let mesh_key = mesh_h.key;

        let kb_key = self.edit(move |e| {
            let (key_id, existing_names, totkey, uid) = if existing_key_old != 0 {
                let kid = Key::id(existing_key_old);
                let kv = e.value(kid)?;
                let names: Vec<String> = kv
                    .list("block")
                    .map(|b| b.string("name").to_owned())
                    .collect();
                let tot = names.len();
                let uid = kv.int("uidgen").max(1);
                (kid, names, tot, uid)
            } else {
                let kname = unique_name(e.file, Kind::ShapeKey, "Key")?;
                let k = e.add_id(Kind::ShapeKey, &kname)?;
                e.int(k, "elemsize", 12)?;
                e.ptr(k, "from", mesh_old)?;
                e.int(k, "type", 1)?; // KEY_RELATIVE
                e.int(k, "uidgen", 1)?;
                if e.file
                    .dna()
                    .find("Key")
                    .and_then(|s| e.file.dna().field(s, "elemstr"))
                    .is_some()
                {
                    let dst = e.field(k, "elemstr")?;
                    if dst.len() >= 3 {
                        dst[0] = 3;
                        dst[1] = 4;
                        dst[2] = 0;
                    }
                }
                e.ptr(mesh_key, "key", k.old)?;
                (k, Vec::new(), 0, 1)
            };
            let unique_kb = unique_child_name_in(requested.as_str(), 63, &existing_names);
            let kb = e.add(key_id.old, "KeyBlock", 1)?;
            e.string(kb, "name", &unique_kb)?;
            e.floats(kb, "pos", &[0.1 * (totkey as f32)])?;
            e.floats(kb, "curval", &[1.0])?;
            e.int(kb, "type", 0)?; // KEY_LINEAR
            e.int(kb, "relative", 0)?;
            e.int(kb, "totelem", totelem)?;
            e.int(kb, "uid", uid)?;
            e.floats(kb, "slidermin", &[0.0])?;
            e.floats(kb, "slidermax", &[1.0])?;
            if !raw_bytes.is_empty() {
                let data = e.raw(key_id.old, &raw_bytes)?;
                e.ptr(kb, "data", data.old)?;
            }
            e.push(key_id, "block", kb)?;
            if totkey == 0 {
                e.ptr(key_id, "refkey", kb.old)?;
            }
            e.int(key_id, "totkey", (totkey + 1) as i64)?;
            e.int(key_id, "uidgen", uid + 1)?;
            if e.value(ob_key)?.field("shapenr").is_some() {
                e.int(ob_key, "shapenr", (totkey + 1) as i64)?;
            }
            Ok(kb)
        })?;
        self.handle(kb_key)
    }

    pub fn shape_key_remove(&mut self, object: Handle, key_block: Handle) -> Result<()> {
        let ob = self.value(object)?;
        if ob.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        if self.value(key_block)?.ty() != "KeyBlock" {
            return Err(ShimError::invalid("expected a ShapeKey"));
        }
        self.writable(object)?;
        let mesh_old = ob
            .follow("data")
            .filter(|d| d.ty() == "Mesh")
            .map(Record::old)
            .ok_or_else(|| ShimError::invalid("Object has no Mesh"))?;
        let mesh_h = self.handle(Key::id(mesh_old))?;
        self.writable(mesh_h)?;
        let key_old = self.value(mesh_h)?.ptr("key");
        if key_old == 0 || key_block.owner() != key_old {
            return Err(ShimError::missing("ShapeKey does not belong to this object"));
        }
        let key_id = Key::id(key_old);
        let kb_key = key_block.key;
        let mesh_key = mesh_h.key;
        let ob_key = object.key;
        self.edit(move |e| {
            let blocks: Vec<(u64, u64)> = e
                .value(key_id)?
                .list("block")
                .map(|b| (b.old(), b.ptr("data")))
                .collect();
            let Some(pos) = blocks.iter().position(|(old, _)| *old == kb_key.old) else {
                return Err(ShimError::missing("ShapeKey not found"));
            };
            let data_old = blocks[pos].1;
            if blocks.len() <= 1 {
                e.ptr(mesh_key, "key", 0)?;
                e.delete(key_id)?;
                if e.value(ob_key)?.field("shapenr").is_some() {
                    e.int(ob_key, "shapenr", 0)?;
                }
                return Ok(());
            }
            e.unlink(key_id, "block", kb_key)?;
            if data_old != 0 {
                let dk = Key::data(key_old, data_old);
                if e.bytes(dk).is_ok() {
                    e.delete(dk)?;
                }
            }
            e.delete(kb_key)?;
            let remaining: Vec<u64> = blocks
                .iter()
                .filter(|(old, _)| *old != kb_key.old)
                .map(|(old, _)| *old)
                .collect();
            e.ptr(key_id, "refkey", remaining[0])?;
            e.int(key_id, "totkey", remaining.len() as i64)?;
            for &other in &remaining {
                let ok = Key::data(key_old, other);
                let rel = e.value(ok)?.int("relative");
                if rel as usize == pos {
                    e.int(ok, "relative", 0)?;
                } else if (rel as usize) > pos {
                    e.int(ok, "relative", rel - 1)?;
                }
            }
            if e.value(ob_key)?.field("shapenr").is_some() {
                let cur = e.value(ob_key)?.int("shapenr");
                e.int(ob_key, "shapenr", cur.clamp(1, remaining.len() as i64))?;
            }
            Ok(())
        })
    }

    pub fn shape_key_clear(&mut self, object: Handle) -> Result<()> {
        let ob = self.value(object)?;
        if ob.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        self.writable(object)?;
        let Some(mesh_old) = ob.follow("data").filter(|d| d.ty() == "Mesh").map(Record::old) else {
            return Ok(());
        };
        let mesh_h = self.handle(Key::id(mesh_old))?;
        self.writable(mesh_h)?;
        let key_old = self.value(mesh_h)?.ptr("key");
        if key_old == 0 {
            return Ok(());
        }
        let mesh_key = mesh_h.key;
        let ob_key = object.key;
        self.edit(move |e| {
            e.ptr(mesh_key, "key", 0)?;
            e.delete(Key::id(key_old))?;
            if e.value(ob_key)?.field("shapenr").is_some() {
                e.int(ob_key, "shapenr", 0)?;
            }
            Ok(())
        })
    }

    pub(super) fn mesh_shape_key_mix(&self, object: Handle, mesh: Handle) -> Result<Vec<[f32; 3]>> {
        let mut shape = ba_blend::shape::shape_keys(self.value(mesh)?)?
            .ok_or_else(|| ShimError::missing("mesh has no shape keys"))?;
        let ob = self.value(object)?;
        let active = (ob.int("shapenr") - 1).max(0) as usize;
        if ob.int("shapeflag") & 1 != 0 && let Some(block) = shape.blocks.get_mut(active) {
            return Ok(std::mem::take(&mut block.positions));
        }
            let Some(basis) = shape.blocks.get(shape.basis) else { return Ok(self.mesh_read(mesh)?.positions.into_vec()); };
        if !shape.relative {
            let coefficients=ba_anim::shape::coefficients(&shape,&[],shape.time)?;
            let mut points=vec![[0.;3];basis.positions.len()];
            for (block,weight) in shape.blocks.iter().zip(coefficients) {
                if weight==0. {continue;}
                if block.positions.len()!=points.len(){
                    return Err(ShimError::value("absolute shape key vertex count mismatch"));
                }
                for (point,row) in points.iter_mut().zip(&block.positions) {
                    for axis in 0..3 {point[axis]+=row[axis]*weight;}
                }
            }
            return Ok(points);
        }
        let mut points = basis.positions.clone();
        let group_names = self.mesh_vertex_group_names(object)?;
        for (index,block) in shape.blocks.iter().enumerate() {
            if index==shape.basis || block.muted || block.value == 0.0 { continue; }
            let reference = shape.blocks.get(block.relative).unwrap_or(basis);
            if points.len() != block.positions.len() || points.len() != reference.positions.len() { continue; }
            let weights = (!block.vertex_group.is_empty() && group_names.contains(&block.vertex_group))
                .then(|| self.vertex_group_weights(object, &block.vertex_group, points.len())).transpose()?;
            for i in 0..points.len() {
                let weight = block.value * weights.as_ref().map_or(1.0, |w| w[i]);
                for axis in 0..3 {
                    points[i][axis] += weight * (block.positions[i][axis] - reference.positions[i][axis]);
                }
            }
        }
        Ok(points)
    }

    pub fn apply_mesh_shape_key_mix(&mut self, object: Handle, keep_basis: bool) -> Result<()> {
        let mesh = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("mesh data"))?;
        let points = self.mesh_shape_key_mix(object, mesh)?;
        self.foreach_set_floats(mesh, "vertices", "co", points.as_flattened())?;
        if keep_basis {
            let key = self.ptr(mesh, "shape_keys")?.ok_or_else(|| ShimError::missing("mesh shape keys"))?;
            let blocks = self.collection_items(key, "key_blocks")?;
            if let Some(&basis) = blocks.first() {
                self.key_block_set_points_flat(basis, points.as_flattened())?;
                for &block in blocks.iter().skip(1).rev() { self.shape_key_remove(object, block)?; }
                self.set_i32(object, "active_shape_key_index", 0)?;
            }
        } else {
            self.clear_mesh_shape_keys_operator(object)?;
        }
        Ok(())
    }

    pub fn clear_mesh_shape_keys_operator(&mut self, object: Handle) -> Result<()> {
        let active = self.value(object)?.int("shapenr");
        self.shape_key_clear(object)?;
        self.edit(|e| e.int(object.key, "shapenr", active))
    }

    pub fn copy_mesh_shape_key(&mut self, object: Handle, block: Handle) -> Result<Handle> {
        let source = self.value(block)?;
        let name = source.string("name").to_owned();
        let copied = self.shape_key_add(object, &name, false)?;
        let key = self.handle(Key::id(block.owner()))?;
        let mut blocks = self.collection_items(key, "key_blocks")?;
        let insertion = blocks.iter().position(|&h| h == block).ok_or_else(|| ShimError::missing("shape key"))? + 1;
        self.edit(|e| {
            let source = e.value(block.key)?;
            let prev = e.value(copied.key)?.ptr("prev");
            let next = e.value(copied.key)?.ptr("next");
            let uid = e.value(copied.key)?.int("uid");
            let name = e.value(copied.key)?.string("name").to_owned();
            let data = e.value(copied.key)?.ptr("data");
            if let Some(points) = source.data("data") {
                let dst = e.bytes_mut(Key::data(copied.owner(), data))?;
                if dst.len() != points.len() { return Err(ShimError::invalid("shape key and mesh point counts differ")); }
                dst.copy_from_slice(points);
            }
            e.bytes_mut(copied.key)?.copy_from_slice(source.bytes());
            e.ptr(copied.key, "prev", prev)?;
            e.ptr(copied.key, "next", next)?;
            e.ptr(copied.key, "data", data)?;
            e.int(copied.key, "uid", uid)?;
            e.string(copied.key, "name", &name)?;
            if insertion < blocks.len() - 1 {
                for item in &blocks[insertion..] { e.unlink(key.key, "block", item.key)?; }
                blocks[insertion..].rotate_right(1);
                for item in &blocks {
                    let relative = e.value(item.key)?.int("relative");
                    if relative >= insertion as i64 { e.int(item.key, "relative", relative + 1)?; }
                }
                for item in &blocks[insertion..] { e.push(key.key, "block", item.key)?; }
            }
            e.int(object.key, "shapenr", insertion as i64 + 1)
        })?;
        Ok(copied)
    }

    /// Relink non-basis shapes, preserving their UID and relative reference.
    pub fn move_mesh_shape_key(&mut self, object: Handle, blocks: &[Handle], from: usize, to: usize) -> Result<()> {
        if from == 0 || to == 0 || from >= blocks.len() || to >= blocks.len() {
            return Err(ShimError::range("shape key movement must stay after the basis"));
        }
        if from == to { return Ok(()); }
        let key = self.handle(Key::id(blocks[0].owner()))?;
        self.writable(key)?;
        self.writable(object)?;
        let active = self.value(object)?.int("shapenr");
        let remap = |i| {
            if i == from { to }
            else if from < to && i > from && i <= to { i - 1 }
            else if from > to && i >= to && i < from { i + 1 }
            else { i }
        };
        self.edit(|e| {
            for (i, item) in blocks.iter().enumerate() {
                let value = e.value(item.key)?;
                let relative = value.int("relative").max(0) as usize;
                let next = remap(i);
                if next != i {
                    let pos = e.value(blocks[next].key)?.float("pos");
                    e.floats(item.key, "pos", &[pos])?;
                }
                if relative != remap(relative) { e.int(item.key, "relative", remap(relative) as i64)?; }
                if i != 0 { e.unlink(key.key, "block", item.key)?; }
            }
            for i in 1..blocks.len() {
                let source = if i == to { from }
                    else if from < to && i >= from && i < to { i + 1 }
                    else if from > to && i > to && i <= from { i - 1 }
                    else { i };
                e.push(key.key, "block", blocks[source].key)?;
            }
            if active > 0 {
                e.int(object.key, "shapenr", remap((active - 1) as usize) as i64 + 1)?;
            }
            Ok(())
        })
    }

    pub fn move_mesh_shape_key_to_basis(&mut self, object: Handle, block: Handle) -> Result<()> {
        let mesh = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("mesh data"))?;
        let key = self.ptr(mesh, "shape_keys")?.ok_or_else(|| ShimError::missing("mesh shape keys"))?;
        let blocks = self.collection_items(key, "key_blocks")?;
        let pos = blocks.iter().position(|&h| h == block).ok_or_else(|| ShimError::missing("shape key"))?;
        if pos == 0 { return Ok(()); }
        self.writable(key)?;
        self.writable(object)?;
        let points = self.key_block_points(block)?;
        self.foreach_set_floats(mesh, "vertices", "co", points.as_flattened())?;
        self.edit(|e| {
            for item in &blocks { e.unlink(key.key, "block", item.key)?; }
            e.push(key.key, "block", block.key)?;
            for (i, item) in blocks.iter().enumerate() {
                let relative = e.value(item.key)?.int("relative") as usize;
                let relative = if i == 0 || i == pos || relative == pos { 0 } else if relative < pos { relative + 1 } else { relative };
                e.int(item.key, "relative", relative as i64)?;
                if i <= pos {
                    let next = if i == pos { 0 } else { i + 1 };
                    let frame = e.value(blocks[next].key)?.float("pos");
                    e.floats(item.key, "pos", &[frame])?;
                }
                if i != pos { e.push(key.key, "block", item.key)?; }
            }
            e.ptr(key.key, "refkey", block.old())?;
            e.int(object.key, "shapenr", 1)
        })
    }

    pub fn remove_mesh_shape_key_operator(&mut self, object: Handle, block: Handle) -> Result<()> {
        let mesh = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("mesh data"))?;
        let key = self.ptr(mesh, "shape_keys")?.ok_or_else(|| ShimError::missing("mesh shape keys"))?;
        let blocks = self.collection_items(key, "key_blocks")?;
        if blocks.first() == Some(&block) && let Some(&next) = blocks.get(1) {
            let points = self.key_block_points(next)?;
            self.foreach_set_floats(mesh, "vertices", "co", points.as_flattened())?;
        }
        let index = self.value(object)?.int("shapenr");
        self.shape_key_remove(object, block)?;
        if blocks.len() > 1 { self.edit(|e| e.int(object.key, "shapenr", (index - 1).max(1)))?; }
        Ok(())
    }

    pub fn key_block_copy_join_settings(&mut self, source: Handle, target: Handle, relative: usize) -> Result<()> {
        if self.value(source)?.ty() != "KeyBlock" || self.value(target)?.ty() != "KeyBlock" {
            return Err(ShimError::value("expected shape key blocks"));
        }
        self.writable(target)?;
        self.edit(|edit| {
            let source = edit.value(source.key)?;
            let values = ["pos", "curval", "slidermin", "slidermax"].map(|field| source.float(field) as f32);
            let interpolation = source.int("type");
            let group = source.string("vgroup").to_owned();
            for (field, value) in ["pos", "curval", "slidermin", "slidermax"].into_iter().zip(values) {
                edit.floats(target.key, field, &[value])?;
            }
            edit.int(target.key, "type", interpolation)?;
            edit.int(target.key, "relative", relative as i64)?;
            edit.string(target.key, "vgroup", &group)
        })
    }

    pub fn key_block_points(&self, kb: Handle) -> Result<Vec<[f32; 3]>> {
        let v = self.value(kb)?;
        if v.ty() != "KeyBlock" {
            return Err(ShimError::invalid("expected a KeyBlock"));
        }
        let count = usize::try_from(v.int("totelem").max(0)).unwrap_or(0);
        if count == 0 {
            return Ok(Vec::new());
        }
        let bytes = v.data("data").ok_or_else(|| ShimError::missing("KeyBlock data"))?;
        let floats = read_f32s(self.document().header().endian, bytes);
        Ok(floats.as_chunks::<3>().0.iter().take(count).copied().collect())
    }

    pub fn key_block_set_point(&mut self, kb: Handle, index: usize, co: [f32; 3]) -> Result<()> {
        if !co.iter().all(|c| c.is_finite()) {
            return Err(ShimError::value("non-finite shape key coordinate"));
        }
        let mut pts = self.key_block_points(kb)?;
        if index >= pts.len() {
            return Err(ShimError::range("shape key vertex index out of range"));
        }
        pts[index] = co;
        let flat: Vec<f32> = pts.iter().flatten().copied().collect();
        self.key_block_set_points_flat(kb, &flat)
    }

    pub fn key_block_set_points_flat(&mut self, kb: Handle, flat: &[f32]) -> Result<()> {
        if !flat.iter().all(|c| c.is_finite()) {
            return Err(ShimError::value("non-finite shape key coordinate"));
        }
        let v = self.value(kb)?;
        if v.ty() != "KeyBlock" {
            return Err(ShimError::invalid("expected a KeyBlock"));
        }
        let count = usize::try_from(v.int("totelem").max(0)).unwrap_or(0);
        if flat.len() != count * 3 {
            return Err(ShimError::value(format!(
                "expected {} floats for shape key, got {}",
                count * 3,
                flat.len()
            )));
        }
        let owner_h = self.handle(Key::id(kb.owner()))?;
        self.writable(owner_h)?;
        let data_old = v.ptr("data");
        let raw = write_f32_bytes(self.document().header().endian, flat);
        let kb_key = kb.key;
        let key_owner = kb.owner();
        self.edit(move |e| {
            if raw.is_empty() {
                return Ok(());
            }
            if data_old != 0 {
                let dk = Key::data(key_owner, data_old);
                if let Ok(dst) = e.bytes_mut(dk)
                    && dst.len() >= raw.len()
                {
                    dst[..raw.len()].copy_from_slice(&raw);
                    return Ok(());
                }
            }
            let fresh = e.raw(key_owner, &raw)?;
            e.ptr(kb_key, "data", fresh.old)
        })
    }

    // ---- Hair Curves (`CV` / `Curves`) ----

    pub fn curves_add(&mut self, curves: Handle, sizes: &[i32]) -> Result<()> {
        let v = self.value(curves)?;
        if v.ty() != "Curves" {
            return Err(ShimError::invalid("expected Curves"));
        }
        self.writable(curves)?;
        if sizes.iter().any(|&s| s < 1) {
            return Err(ShimError::value("each curve requires at least 1 control point"));
        }
        let mut offsets = Vec::with_capacity(sizes.len() + 1);
        let mut total = 0i32;
        offsets.push(0);
        for &s in sizes {
            total = total
                .checked_add(s)
                .ok_or_else(|| ShimError::range("curve points overflow"))?;
            offsets.push(total);
        }
        let curve_num = sizes.len() as i64;
        let point_num = i64::from(total);
        let endian = self.document().header().endian;
        let off_bytes = write_i32_bytes(endian, &offsets);
        let pos_len = (total as usize).checked_mul(12).ok_or_else(|| ShimError::range("curve positions size overflow"))?;
        let mut pos_bytes = Vec::new();
        pos_bytes.try_reserve_exact(pos_len).map_err(|_| ShimError::range("out of memory allocating curve positions"))?;
        pos_bytes.resize(pos_len, 0);
        let cv_key = curves.key;
        let owner = curves.old();
        self.edit(move |e| {
            let off_k = e.raw(owner, &off_bytes)?;
            let has_point_size = e.value(cv_key)?.field("geometry.point_size").is_some();
            let has_point_num = e.value(cv_key)?.field("geometry.point_num").is_some();
            let has_curve_size = e.value(cv_key)?.field("geometry.curve_size").is_some();
            let has_curve_num = e.value(cv_key)?.field("geometry.curve_num").is_some();
            if has_point_size {
                e.int(cv_key, "geometry.point_size", point_num)?;
            }
            if has_point_num {
                e.int(cv_key, "geometry.point_num", point_num)?;
            }
            if has_curve_size {
                e.int(cv_key, "geometry.curve_size", curve_num)?;
            }
            if has_curve_num {
                e.int(cv_key, "geometry.curve_num", curve_num)?;
            }
            e.ptr(cv_key, "geometry.curve_offsets", off_k.old)?;

            let name_k = e.raw(owner, b"position\0")?;
            let data_k = if pos_bytes.is_empty() {
                None
            } else {
                Some(e.raw(owner, &pos_bytes)?)
            };
            let arr_k = e.add(owner, "AttributeArray", 1)?;
            e.ptr(arr_k, "data", data_k.map_or(0, |k| k.old))?;
            e.int(arr_k, "size", point_num)?;
            e.int(arr_k, "is_single", 0)?;

            let attrs_k = e.add(owner, "Attribute", 1)?;
            write_array_elem_uint(e, attrs_k, "Attribute", 0, "name", name_k.old)?;
            write_array_elem_uint(e, attrs_k, "Attribute", 0, "data_type", 7)?; // DT_FLOAT3
            write_array_elem_uint(e, attrs_k, "Attribute", 0, "domain", 0)?; // DOMAIN_POINT
            write_array_elem_uint(e, attrs_k, "Attribute", 0, "storage_type", 0)?;
            write_array_elem_uint(e, attrs_k, "Attribute", 0, "data", arr_k.old)?;
            e.ptr(cv_key, "geometry.attribute_storage.dna_attributes", attrs_k.old)?;
            e.int(cv_key, "geometry.attribute_storage.dna_attributes_num", 1)?;
            Ok(())
        })
    }

    pub fn curves_point_count(&self, curves: Handle) -> Result<usize> {
        let v = self.value(curves)?;
        if v.ty() != "Curves" {
            return Err(ShimError::invalid("expected Curves"));
        }
        let n = if v.field("geometry.point_size").is_some() {
            v.int("geometry.point_size")
        } else {
            v.int("geometry.point_num")
        };
        Ok(usize::try_from(n.max(0)).unwrap_or(0))
    }

    pub fn curves_curve_count(&self, curves: Handle) -> Result<usize> {
        let v = self.value(curves)?;
        if v.ty() != "Curves" {
            return Err(ShimError::invalid("expected Curves"));
        }
        let n = if v.field("geometry.curve_size").is_some() {
            v.int("geometry.curve_size")
        } else {
            v.int("geometry.curve_num")
        };
        Ok(usize::try_from(n.max(0)).unwrap_or(0))
    }

    pub fn curves_attribute_set_floats(
        &mut self,
        curves: Handle,
        attr_name: &str,
        domain: &str,
        width: usize,
        values: &[f32],
    ) -> Result<()> {
        if !values.iter().all(|x| x.is_finite()) {
            return Err(ShimError::value("non-finite curves attribute float"));
        }
        let elem_count = match domain {
            "POINT" => self.curves_point_count(curves)?,
            "CURVE" => self.curves_curve_count(curves)?,
            _ => return Err(ShimError::value("Curves domain must be POINT or CURVE")),
        };
        let expected = elem_count.checked_mul(width).ok_or_else(|| ShimError::range("curves attribute size overflow"))?;
        if values.len() != expected {
            return Err(ShimError::value(format!(
                "Curves attribute '{attr_name}' expected {expected} floats, got {}",
                values.len()
            )));
        }
        let dtype: u64 = match width {
            1 => 5,  // DT_FLOAT
            2 => 6,  // DT_FLOAT2
            3 => 7,  // DT_FLOAT3
            4 => 10, // DT_COLOR_FLOAT
            _ => return Err(ShimError::unsupported("unsupported Curves float width")),
        };
        let dom_id: u64 = if domain == "CURVE" { 4 } else { 0 };
        let endian = self.document().header().endian;
        let raw_bytes = write_f32_bytes(endian, values);
        self.curves_attribute_write(curves, attr_name, dtype, dom_id, elem_count, raw_bytes)
    }

    /// Make every curve a polyline, closed or open.
    pub fn curves_set_polyline_shape(&mut self, curves: Handle, cyclic: bool) -> Result<()> {
        self.curves_set_kind(curves, 1, cyclic)
    }

    pub fn curves_set_kind(&mut self, curves: Handle, kind: u8, cyclic: bool) -> Result<()> {
        let count = self.curves_curve_count(curves)?;
        self.curves_attribute_set_i8(curves, "curve_type", true, vec![kind; count])?;
        self.curves_attribute_write(curves, "cyclic", 0, 4, count, vec![u8::from(cyclic); count])
    }

    pub fn curves_attribute_set_i8(
        &mut self, curves: Handle, name: &str, per_curve: bool, values: Vec<u8>,
    ) -> Result<()> {
        let (domain, count) = if per_curve { (4, self.curves_curve_count(curves)?) }
            else { (0, self.curves_point_count(curves)?) };
        if values.len() != count {
            return Err(ShimError::value(format!("Curves attribute '{name}' has the wrong length")));
        }
        self.curves_attribute_write(curves, name, 1, domain, count, values)
    }

    /// Write Blender's flattened custom NURBS knot data.
    pub fn curves_set_custom_knots(&mut self, curves: Handle, knots: &[f32]) -> Result<()> {
        self.writable(curves)?;
        let value = self.value(curves)?;
        if value.ty() != "Curves" || knots.is_empty() || knots.len() > i32::MAX as usize
            || knots.iter().any(|v| !v.is_finite()) {
            return Err(ShimError::value("invalid Curves custom knot array"));
        }
        let existing = value.ptr("geometry.custom_knots");
        let bytes = write_f32_bytes(self.document().header().endian, knots);
        self.edit(|e| {
            let data = e.raw(curves.old(), &bytes)?;
            e.ptr(curves.key, "geometry.custom_knots", data.old)?;
            e.int(curves.key, "geometry.custom_knot_num", knots.len() as i64)?;
            if existing != 0 { e.delete(Key::data(curves.old(), existing))?; }
            Ok(())
        })
    }

    pub(super) fn curves_attribute_write(
        &mut self,
        curves: Handle,
        attr_name: &str,
        dtype: u64,
        dom_id: u64,
        elem_count: usize,
        raw_bytes: Vec<u8>,
    ) -> Result<()> {
        self.point_geometry_attribute_write(curves, attr_name, dtype, dom_id, elem_count, raw_bytes)
    }

    pub(super) fn point_geometry_attribute_write(
        &mut self,
        owner_id: Handle,
        attr_name: &str,
        dtype: u64,
        dom_id: u64,
        elem_count: usize,
        raw_bytes: Vec<u8>,
    ) -> Result<()> {
        self.writable(owner_id)?;
        let cv_key = owner_id.key;
        let owner = owner_id.old();
        let name_owned = attr_name.to_owned();
        let (table_field, count_field) = match self.value(owner_id)?.ty() {
            "Curves" => ("geometry.attribute_storage.dna_attributes", "geometry.attribute_storage.dna_attributes_num"),
            "PointCloud" | "GreasePencil" => ("attribute_storage.dna_attributes", "attribute_storage.dna_attributes_num"),
            _ => return Err(ShimError::value("expected Curves, PointCloud or GreasePencil")),
        };

        self.edit(move |e| {
            let (existing_idx, old_ptr, old_num, existing_arr, existing_layout, single) = {
                let cv = e.value(cv_key)?;
                let num = usize::try_from(cv.int(count_field).max(0)).unwrap_or(0);
                let ptr = cv.ptr(table_field);
                let mut found = None;
                let mut arr_ptr = 0;
                let mut layout = None;
                let mut single = false;
                for (i, a) in cv.array(table_field).take(num).enumerate() {
                    if a.string("name") == name_owned {
                        found = Some(i);
                        arr_ptr = a.ptr("data");
                        single = a.int("storage_type") == 1;
                        layout = (a.int("storage_type") == 0)
                            .then(|| (a.int("data_type"), a.int("domain")));
                        break;
                    }
                }
                (found, ptr, num, arr_ptr, layout, single)
            };
            if existing_idx.is_some() && existing_arr != 0 && !single {
                let ak = Key::data(owner, existing_arr);
                let array = e.value(ak)?;
                let same_layout = array.int("size") == elem_count as i64
                    && array.int("is_single") == 0
                    && existing_layout == Some((dtype as i64, dom_id as i64));
                let stored = array.ptr("data");
                if same_layout
                    && stored != 0
                    && let Ok(bytes) = e.bytes_mut(Key::data(owner, stored))
                    && bytes.len() == raw_bytes.len()
                {
                    bytes.copy_from_slice(&raw_bytes);
                    return Ok(());
                }
                if stored != 0 {
                    e.delete(Key::data(owner, stored))?;
                }
            }
            let data_k = if raw_bytes.is_empty() {
                0
            } else if dtype == ba_blend::mesh::ATTR_STRING as u64 {
                let data = e.add(owner, "MStringProperty", elem_count)?;
                e.bytes_mut(data)?.copy_from_slice(&raw_bytes);
                data.old
            } else {
                e.raw(owner, &raw_bytes)?.old
            };
            if let Some(idx) = existing_idx
                && existing_arr != 0
                && old_ptr != 0
            {
                let old = Key::data(owner, existing_arr);
                let ak = if single {e.add(owner, "AttributeArray", 1)?} else {old};
                e.ptr(ak, "data", data_k)?;
                e.int(ak, "size", elem_count as i64)?;
                e.int(ak, "is_single", 0)?;
                let attrs_k = Key::data(owner, old_ptr);
                if single {
                    write_array_elem_uint(e, attrs_k, "Attribute", idx, "storage_type", 0)?;
                    write_array_elem_uint(e, attrs_k, "Attribute", idx, "data", ak.old)?;
                    e.delete(old)?;
                }
                write_array_elem_uint(e, attrs_k, "Attribute", idx, "data_type", dtype)?;
                write_array_elem_uint(e, attrs_k, "Attribute", idx, "domain", dom_id)?;
                return Ok(());
            }

            let arr_k = e.add(owner, "AttributeArray", 1)?;
            e.ptr(arr_k, "data", data_k)?;
            e.int(arr_k, "size", elem_count as i64)?;
            e.int(arr_k, "is_single", 0)?;
            let mut cname = name_owned.into_bytes();
            cname.push(0);
            let name_k = e.raw(owner, &cname)?;

            let stride = {
                let dna = e.file.dna();
                let sdna = dna.find("Attribute").ok_or_else(|| ShimError::missing("Attribute"))?;
                dna.structure(sdna).unwrap().size
            };
            let old_bytes = if old_ptr != 0 && old_num > 0 {
                e.bytes(Key::data(owner, old_ptr))?.to_vec()
            } else {
                Vec::new()
            };
            let new_attrs = e.add(owner, "Attribute", old_num + 1)?;
            if !old_bytes.is_empty() {
                let copy = old_bytes.len().min(old_num * stride);
                e.bytes_mut(new_attrs)?[..copy].copy_from_slice(&old_bytes[..copy]);
            }
            write_array_elem_uint(e, new_attrs, "Attribute", old_num, "name", name_k.old)?;
            write_array_elem_uint(e, new_attrs, "Attribute", old_num, "data_type", dtype)?;
            write_array_elem_uint(e, new_attrs, "Attribute", old_num, "domain", dom_id)?;
            write_array_elem_uint(e, new_attrs, "Attribute", old_num, "storage_type", 0)?;
            write_array_elem_uint(e, new_attrs, "Attribute", old_num, "data", arr_k.old)?;
            e.ptr(cv_key, table_field, new_attrs.old)?;
            e.int(cv_key, count_field, (old_num + 1) as i64)?;
            if old_ptr != 0 {
                e.delete(Key::data(owner, old_ptr))?;
            }
            Ok(())
        })
    }

    pub fn curves_attribute_get_floats(
        &self,
        curves: Handle,
        attr_name: &str,
        width: usize,
    ) -> Result<Vec<f32>> {
        let cv = self.value(curves)?;
        if cv.ty() != "Curves" {
            return Err(ShimError::invalid("expected Curves"));
        }
        let num = usize::try_from(
            cv.int("geometry.attribute_storage.dna_attributes_num")
                .max(0),
        )
        .unwrap_or(0);
        for a in cv
            .array("geometry.attribute_storage.dna_attributes")
            .take(num)
        {
            if a.string("name") == attr_name {
                let arr_ptr = a.ptr("data");
                if let Some(arr) = a.get(arr_ptr) {
                    let size = usize::try_from(arr.int("size").max(0)).unwrap_or(0);
                    if size == 0 {
                        return Ok(Vec::new());
                    }
                    let bytes = arr
                        .data("data")
                        .ok_or_else(|| ShimError::missing("Curves attribute data"))?;
                    let mut out = read_f32s(self.document().header().endian, bytes);
                    out.truncate(size * width);
                    return Ok(out);
                }
            }
        }
        Err(ShimError::missing(format!(
            "Curves has no attribute '{attr_name}'"
        )))
    }

    // ---- World & Scene default node trees + active node ----

    pub fn enable_world_nodes(&mut self, world: Handle) -> Result<()> {
        if self.kind(world)? != Kind::World {
            return Err(ShimError::value("expected a World"));
        }
        self.writable(world)?;
        let has_tree = self.value(world)?.ptr("nodetree") != 0;
        if has_tree {
            if self.value(world)?.field("use_nodes").is_some() {
                let key = world.key;
                self.edit(move |e| e.int(key, "use_nodes", 1))?;
            }
            return Ok(());
        }
        let rgb = {
            let v = self.value(world)?;
            [v.float("horr"), v.float("horg"), v.float("horb"), 1.0]
        };
        let tree = self.ensure_node_tree(world, "World Nodetree")?;
        let bg = self.create_node_at(tree, "ShaderNodeBackground", "Background", [10.0, 300.0])?;
        let col = self.create_input_socket(bg, "NodeSocketColor", "Color", "Color")?;
        self.set_socket_color(col, rgb)?;
        let st = self.create_input_socket(bg, "NodeSocketFloat", "Strength", "Strength")?;
        self.set_socket_float(st, 1.0)?;
        let bg_out = self.create_output_socket(bg, "NodeSocketShader", "Background", "Background")?;

        let out = self.create_node_at(tree, "ShaderNodeOutputWorld", "World Output", [300.0, 300.0])?;
        let surf = self.create_input_socket(out, "NodeSocketShader", "Surface", "Surface")?;
        self.create_input_socket(out, "NodeSocketShader", "Volume", "Volume")?;
        self.create_link(tree, bg, bg_out, out, surf)?;
        Ok(())
    }

    pub fn node_tree_active_get(&self, tree: Handle) -> Result<Option<Handle>> {
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        let nodes = self.nodes(tree)?;
        for &n in &nodes {
            if self.value(n)?.int("flag") & (1 << 4) != 0 {
                return Ok(Some(n));
            }
        }
        Ok(None)
    }

    pub fn node_tree_active_set(&mut self, tree: Handle, active: Option<Handle>) -> Result<()> {
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        let owner_h = self.handle(Key::id(tree.owner()))?;
        self.writable(owner_h)?;
        let nodes = self.nodes(tree)?;
        if let Some(target) = active
            && !nodes.contains(&target)
        {
            return Err(ShimError::value("node does not belong to this node tree"));
        }
        let node_keys: Vec<(Key, bool, bool)> = nodes
            .iter()
            .map(|&n| {
                let is_target = active == Some(n);
                let is_tex = self
                    .value(n)
                    .is_ok_and(|v| v.string("idname").contains("Tex"));
                (n.key, is_target, is_tex)
            })
            .collect();
        self.edit(move |e| {
            let target_is_tex = node_keys.iter().any(|&(_, t, tx)| t && tx);
            for (nk, is_target, _) in node_keys {
                let mut f = e.value(nk)?.int("flag");
                if is_target {
                    f |= (1 << 4) | 1;
                    if target_is_tex {
                        f |= 1 << 14;
                    }
                } else {
                    f &= !(1 << 4);
                    if target_is_tex {
                        f &= !(1 << 14);
                    }
                }
                e.int(nk, "flag", f)?;
            }
            Ok(())
        })
    }

    // ---- EditBone use_deform ----

    pub fn edit_bone_use_deform_get(&self, bone: Handle) -> Result<bool> {
        let v = self.value(bone)?;
        if v.ty() != "Bone" {
            return Err(ShimError::invalid("expected a Bone"));
        }
        Ok(v.int("flag") & (1 << 12) == 0)
    }

    pub fn edit_bone_use_deform_set(&mut self, bone: Handle, use_deform: bool) -> Result<()> {
        let v = self.value(bone)?;
        if v.ty() != "Bone" {
            return Err(ShimError::invalid("expected a Bone"));
        }
        let owner_h = self.handle(Key::id(bone.owner()))?;
        self.writable(owner_h)?;
        let bk = bone.key;
        self.edit(move |e| {
            let old = e.value(bk)?.int("flag");
            let next = if use_deform {
                old & !(1 << 12)
            } else {
                old | (1 << 12)
            };
            e.int(bk, "flag", next)
        })
    }

    // ---- Object bounds, dimensions and local ray_cast ----

    pub(super) fn deferred_subsurf(object: ba_blend::Value<'_>) -> Option<u64> {
        let edit_mode = object.int("mode") & 1 != 0;
        let last = object.list("modifiers").filter(|modifier| {
            let mode = modifier.int("modifier.mode");
            mode & 1 != 0 && (!edit_mode || mode & 4 != 0)
                && match modifier.ty() {
                    "BevelModifierData" => modifier.float("value") != 0.0,
                    "CollisionModifierData" | "ParticleSystemModifierData" => false,
                    "FluidModifierData" => modifier.ptr("domain") != 0,
                    _ => true,
                }
        }).last()?;
        (last.ty() == "SubsurfModifierData" && last.int("levels") > 0).then(|| last.old())
    }

    fn object_local_bounds(&self, object: Handle, evaluated: bool) -> Result<([f32; 3], [f32; 3])> {
        fn bounds(points: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
            if points.is_empty() {
                return ([0.0; 3], [0.0; 3]);
            }
            let mut lo = [f32::INFINITY; 3];
            let mut hi = [f32::NEG_INFINITY; 3];
            for p in points {
                for axis in 0..3 {
                    lo[axis] = lo[axis].min(p[axis]);
                    hi[axis] = hi[axis].max(p[axis]);
                }
            }
            (lo, hi)
        }

        let ob = self.value(object)?;
        if ob.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        let data = ob.follow("data");
        if ob.int("type") == 13 {
            return Ok(([-1.0; 3], [1.0; 3]));
        }
        if let Some(lattice) = data.filter(|d| d.ty() == "Lattice") {
            let lattice = lattice.follow("editlatt").and_then(|edit| edit.follow("latt")).unwrap_or(lattice);
            let mut points = lattice.array("def").map(|p| p.floats::<3>("vec"));
            return Ok(points.next().map_or(([0.0; 3], [0.0; 3]), |first| {
                points.fold((first, first), |(mut lo, mut hi), point| {
                    for axis in 0..3 {
                        lo[axis] = lo[axis].min(point[axis]);
                        hi[axis] = hi[axis].max(point[axis]);
                    }
                    (lo, hi)
                })
            }));
        }
        if let Some(volume)=data.filter(|d|d.ty()=="Volume") {
            let base=self.doc.path.parent().unwrap_or_else(||std::path::Path::new("."));
            return Ok(crate::blend_bridge::volume_bounds(base,volume,self.frame()).unwrap_or(([0.0;3],[0.0;3])));
        }
        let authored_bounds = || data.filter(|mesh| mesh.ty() == "Mesh").map(|mesh| {
            let mut cache = self.doc.cache.position_bounds.lock().unwrap_or_else(|error| error.into_inner());
            cache.bounds(mesh)
        });
        if evaluated {
            if self.doc.stacks.is_empty() && ob.int("type") == 1 && ob.ptr("modifiers.first") == 0
                && data.is_some_and(|mesh| mesh.ty() == "Mesh" && mesh.ptr("key") == 0 && mesh.ptr("id.lib") == 0)
                && (!self.has_deferred_eval() || self.can_defer_graph_render())
                && let Some(bounds) = authored_bounds()
            {
                return bounds;
            }
            if ob.int("type") == 1 {
                // Blender can postpone tessellating the final Subsurf until
                // a mesh consumer requests it. RNA bounds and the lattice
                // operator read the evaluated cage before that request.
                if let Some(last) = Self::deferred_subsurf(ob) {
                    let cage = crate::blend_bridge::mesh_before_modifier(self.document(), ob.old(), last)?;
                    return Ok(bounds(&cage.positions));
                }
                if let Some(mesh) = self.object_polygon_columns(object, true, &mut Vec::new(), None)? {
                    return Ok(bounds(&mesh.mesh.positions));
                }
            }
            if let Ok(mesh) = self.evaluated_mesh_named(ob.id_name()) {
                return Ok(bounds(&mesh.positions));
            }
        }
        if let Some(data) = data {
            if let Some(bounds) = authored_bounds() {
                return bounds;
            }
            if let Some(mesh) = crate::blend_bridge::conversion_mesh(
                self.document(), if ob.int("type")==4 {ob.old()}else{data.old()}, ob.int("type"),self.doc.path.parent(),
            ) {
                return Ok(bounds(&mesh.positions));
            }
        }
        Ok(([0.0; 3], [0.0; 3]))
    }

    pub fn object_bound_box(&self, object: Handle, evaluated: bool) -> Result<[[f32; 3]; 8]> {
        let (min, max) = self.object_local_bounds(object, evaluated)?;
        Ok([
            [min[0], min[1], min[2]],
            [min[0], min[1], max[2]],
            [min[0], max[1], max[2]],
            [min[0], max[1], min[2]],
            [max[0], min[1], min[2]],
            [max[0], min[1], max[2]],
            [max[0], max[1], max[2]],
            [max[0], max[1], min[2]],
        ])
    }

    pub fn object_dimensions(&self, object: Handle, evaluated: bool) -> Result<[f32; 3]> {
        let (min, max) = self.object_local_bounds(object, evaluated)?;
        let local = std::array::from_fn::<_, 3, _>(|i| (max[i] - min[i]).max(0.0));
        let flat = self.world_matrix_columns(object)?.map(|v| if v.is_finite() { v } else { 0.0 });
        // Column-major [c0r0, c0r1, c0r2, c0r3, c1r0, ...].
        let col_len = |c: usize| -> f32 {
            let b = c * 4;
            (flat[b] * flat[b] + flat[b + 1] * flat[b + 1] + flat[b + 2] * flat[b + 2]).sqrt()
        };
        Ok([
            local[0] * col_len(0),
            local[1] * col_len(1),
            local[2] * col_len(2),
        ])
    }


    // ---- Image dirty / ephemeral-packed state & scaling ----

    pub fn image_mark_painted(&mut self, image: Handle, was_unpacked: bool) {
        let old = image.old();
        self.doc.authored_rev = super::next_authored_rev();
        self.doc.plan_rev = super::next_authored_rev();
        let mut dirty = (*self.doc.dirty_images).clone();
        dirty.insert(old);
        self.doc.dirty_images = Arc::new(dirty);
        if was_unpacked {
            let mut eph = (*self.doc.ephemeral_packed).clone();
            eph.insert(old);
            self.doc.ephemeral_packed = Arc::new(eph);
        }
    }

    pub fn image_clear_dirty(&mut self, image: Handle, clear_ephemeral: bool) {
        let old = image.old();
        self.doc.authored_rev = super::next_authored_rev();
        self.doc.plan_rev = super::next_authored_rev();
        if self.doc.dirty_images.contains(&old) {
            let mut dirty = (*self.doc.dirty_images).clone();
            dirty.remove(&old);
            self.doc.dirty_images = Arc::new(dirty);
        }
        if clear_ephemeral && self.doc.ephemeral_packed.contains(&old) {
            let mut eph = (*self.doc.ephemeral_packed).clone();
            eph.remove(&old);
            self.doc.ephemeral_packed = Arc::new(eph);
        }
    }

    pub fn image_is_dirty(&self, image: Handle) -> bool {
        self.doc.dirty_images.contains(&image.old())
    }

    pub fn image_is_ephemeral_packed(&self, image: Handle) -> bool {
        self.doc.ephemeral_packed.contains(&image.old())
    }

    pub fn has_dirty_images(&self) -> bool {
        self.items(Kind::Image)
            .into_iter()
            .any(|h| self.doc.dirty_images.contains(&h.old()))
    }

    pub fn image_scale(
        &mut self,
        image: Handle,
        new_w: u32,
        new_h: u32,
        current: &super::media::ImagePixels,
    ) -> Result<()> {
        if new_w == 0 || new_h == 0 {
            return Err(ShimError::range("invalid image.scale dimensions"));
        }
        let out_len = usize::try_from(new_w)
            .ok()
            .and_then(|w| {
                usize::try_from(new_h)
                    .ok()
                    .and_then(|h| w.checked_mul(h))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| ShimError::range("image.scale dimensions overflow"))?;
        self.writable(image)?;
        let was_unpacked = self.image_packed_bytes(image)?.is_none()
            || self.image_is_ephemeral_packed(image);
        let mut out = vec![0.0_f32; out_len];
        for y in 0..new_h {
            let sy = ((u64::from(y) * u64::from(current.height)) / u64::from(new_h))
                .min(u64::from(current.height.saturating_sub(1))) as usize;
            for x in 0..new_w {
                let sx = ((u64::from(x) * u64::from(current.width)) / u64::from(new_w))
                    .min(u64::from(current.width.saturating_sub(1))) as usize;
                let src_i = (sy * (current.width as usize) + sx) * 4;
                let dst_i = ((y as usize) * (new_w as usize) + (x as usize)) * 4;
                out[dst_i..dst_i + 4].copy_from_slice(&current.rgba[src_i..src_i + 4]);
            }
        }
        let scaled = super::media::ImagePixels::new(new_w, new_h, out)?;
        let is_float = self.value(image)?.int("gen_flag") & 1 != 0
            || scaled.rgba.iter().any(|&v| !(0.0..=1.0).contains(&v));
        let key = image.key;
        self.edit(move |e| {
            if e.value(key)?.field("gen_x").is_some() {
                e.int(key, "gen_x", i64::from(new_w))?;
            }
            if e.value(key)?.field("gen_y").is_some() {
                e.int(key, "gen_y", i64::from(new_h))?;
            }
            Ok(())
        })?;
        self.set_image_pixels_as(image, &scaled, if is_float { "OPEN_EXR" } else { "PNG" })?;
        self.image_mark_painted(image, was_unpacked);
        Ok(())
    }

    // ---- ID.copy() and D.orphans_purge() ----

    pub fn copy_id(&mut self, source: Handle) -> Result<Handle> {
        self.copy_id_into(source, None)
    }

    pub(super) fn copy_id_into(&mut self, source: Handle, target: Option<(Handle, &HashSet<u64>)>) -> Result<Handle> {
        self.copy_id_blocks(source, target, None, None, None)
    }

    pub(super) fn copy_override_reference(
        &mut self, source: Handle, target: Handle, keep: &HashSet<u64>, overrides: &HashMap<u64, u64>,
    ) -> Result<Handle> {
        self.copy_id_blocks(source, Some((target, keep)), None, None, Some(overrides))
    }

    /// Copy an ID without the listed DATA blocks (sorted by address), for a
    /// caller that replaces the data they hold before anything reads the copy.
    pub(super) fn copy_id_without(&mut self, source: Handle, omit: &[u64]) -> Result<Handle> {
        self.copy_id_blocks(source, None, Some(omit), None, None)
    }

    pub fn copy_evaluated_id(&mut self, source: Handle, evaluated: &NativeEngine) -> Result<Handle> {
        self.copy_id_blocks(source, None, None, Some(evaluated), None)
    }

    fn copy_id_blocks(
        &mut self, source: Handle, target: Option<(Handle, &HashSet<u64>)>, omit: Option<&[u64]>,
        evaluated: Option<&NativeEngine>,
        overrides: Option<&HashMap<u64, u64>>,
    ) -> Result<Handle> {
        let src_val = evaluated.unwrap_or(self).value(source)?;
        if src_val.field("id.name").is_none() || source.key.old != source.key.owner {
            return Err(ShimError::invalid("copy() requires a top-level ID data-block"));
        }
        let kind = Kind::from_type(src_val.ty());
        if kind.code().is_empty() {
            return Err(ShimError::unsupported("cannot copy this ID type"));
        }
        let base_name = src_val.id_name().to_owned();
        let src_old = source.old();
        let src_flag = src_val.int("id.flag");
        let src_key_ptr = if matches!(src_val.ty(), "Mesh" | "Curve" | "Lattice") {
            src_val.ptr("key")
        } else {
            0
        };

        if let Some((target, _)) = target {
            self.writable(target)?;
            if self.kind(target)? != kind || target == source {
                return Err(ShimError::invalid("replacement needs a distinct data-block of the same ID type"));
            }
        }
        let source_adt = src_val.ptr("adt");
        let local_adt = if let Some((target, _)) = target
            && let Some(overrides) = overrides
            && let Some(adt) = self.value(target)?.follow("adt")
        {
            let source_action = src_val.follow("adt").map_or(0, |adt| adt.ptr("action"));
            let reference_action = overrides.get(&source_action).copied().unwrap_or(source_action);
            let local_action = adt.ptr("action");
            (source_adt == 0 || (local_action != reference_action
                && adt.follow("action").is_some_and(|action| action.ptr("id.lib") == 0)))
                .then_some(adt.old())
        } else {
            None
        };
        let new_key = self.edit(move |e| {
            let file = e.file;
            let source_file = evaluated.map_or(file, NativeEngine::document);
            let id_block = source_file.id_block_meta(src_old)
                .ok_or_else(|| ShimError::removed("source ID block missing"))?;
            let src_id_bytes = source_file.id_payload(src_old)
                .ok_or_else(|| ShimError::removed("source ID payload missing"))?;
            let (new_id, name, old_header) = if let Some((dest, _)) = target {
                (dest.key, String::new(), Some(e.field(dest.key, "id")?.to_vec()))
            } else {
                let unique = unique_name(file, kind, &base_name)?;
                let name = format!("{}{unique}",kind.code());
                (e.add_id(kind, &unique)?, name, None)
            };
            e.bytes_mut(new_id)?.copy_from_slice(src_id_bytes);

            let mut remap = HashMap::from([(src_old, new_id.old)]);
            let mut cloned_data = Vec::new();
            // Blocks mostly arrive in address order, so try the next omitted one first.
            let mut next_omitted = 0;
            let mut kept = |old| {
                let Some(omit) = omit else { return true };
                let at = if omit.get(next_omitted) == Some(&old) {
                    next_omitted
                } else {
                    match omit.binary_search(&old) {
                        Ok(at) => at,
                        Err(_) => return true,
                    }
                };
                next_omitted = at + 1;
                false
            };
            let superseded_adt: HashSet<_> = if local_adt.is_some() && source_adt != 0 {
                ba_blend::linker::owned_data_subgraph(source_file, src_old, source_adt).collect()
            } else {
                HashSet::new()
            };
            for (b, payload) in source_file.shared_owned_data(src_old, |old| {
                !superseded_adt.contains(&old) && kept(old)
            }) {
                let dk = if b.sdna == 0 && b.len.is_multiple_of(4) {
                    e.add_shared_data(new_id.old, 0, 1, payload)?
                } else if b.sdna == 0 {
                    e.raw(new_id.old, &payload)?
                } else {
                    let structure = file.dna().structure(b.sdna)
                        .ok_or_else(|| ShimError::invalid("unknown SDNA index"))?;
                    if structure.size.checked_mul(b.count) == Some(b.len) && b.count != 0 {
                        e.add_shared_data(new_id.old, b.sdna, b.count, payload)?
                    } else {
                        let k = e.add(new_id.old, &structure.name, b.count)?;
                        let dst = e.bytes_mut(k)?;
                        let n = dst.len().min(payload.len());
                        dst[..n].copy_from_slice(&payload[..n]);
                        k
                    }
                };
                remap.insert(b.old, dk.old);
                cloned_data.push((dk, b));
            }

            let translate = |value: u64| remap.get(&value)
                .or_else(|| overrides.and_then(|ids| ids.get(&value))).copied();
            let ptr_size = e.file.header().pointer_size;
            let endian = e.file.header().endian;
            let mut pointer_layouts = HashMap::new();
            let pointer_layout = |sdna| {
                let mut offsets = Vec::new();
                walk_pointer_offsets(file.dna(), sdna, 1, ptr_size, |off, array| offsets.push((off, array)));
                let stride = file.dna().structure(sdna).map_or(0, |s| s.size);
                (stride, offsets)
            };

            // Track raw (sdna == 0) DATA blocks referenced by pointer-to-pointer (`**`)
            // fields so raw geometry/index/pixel buffers are never rewritten as pointers.
            let mut ptr_array_blocks: HashSet<u64> = HashSet::new();
            let (id_stride, id_fields) = pointer_layout(id_block.sdna);
            let id_offs = (0..id_block.count).flat_map(|i| {
                id_fields.iter().map(move |&(off, array)| (i * id_stride + off, array))
            });
            {
                let buf = e.bytes_mut(new_id)?;
                for (off, is_ptr_array) in id_offs {
                    if let Some(slice) = buf.get_mut(off..off + ptr_size) {
                        let old_ptr = read_uint_slice(endian, slice);
                        if is_ptr_array && old_ptr != 0 {
                            ptr_array_blocks.insert(old_ptr);
                        }
                        if let Some(mapped) = translate(old_ptr) {
                            write_uint_slice(endian, slice, mapped)?;
                        }
                    }
                }
            }

            for &(dk, b) in &cloned_data {
                if b.sdna != 0 {
                    let (stride, fields) = pointer_layouts.entry(b.sdna).or_insert_with(|| pointer_layout(b.sdna));
                    if fields.is_empty() {
                        continue;
                    }
                    let stride = *stride;
                    let offs = (0..b.count).flat_map(|i| {
                        fields.iter().map(move |&(off, array)| (i * stride + off, array))
                    });
                    for (off, is_ptr_array) in offs {
                        if let Some(slice) = e.bytes(dk)?.get(off..off + ptr_size) {
                            let old_ptr = read_uint_slice(endian, slice);
                            if is_ptr_array && old_ptr != 0 {
                                ptr_array_blocks.insert(old_ptr);
                            }
                            if let Some(mapped) = translate(old_ptr) {
                                write_uint_slice(endian, &mut e.bytes_mut(dk)?[off..off + ptr_size], mapped)?;
                            }
                        }
                    }
                }
            }
            for &(dk, b) in &cloned_data {
                if b.sdna == 0 && ptr_array_blocks.contains(&b.old) {
                    let input = e.bytes(dk)?;
                    if input.len().is_multiple_of(ptr_size)
                        && input.chunks_exact(ptr_size).any(|chunk| {
                            let ptr = read_uint_slice(endian, chunk);
                            ptr != 0 && ptr != src_old && translate(ptr).is_some()
                        })
                    {
                        let buf = e.bytes_mut(dk)?;
                        for chunk in buf.chunks_exact_mut(ptr_size) {
                            let old_ptr = read_uint_slice(endian, chunk);
                            if old_ptr != 0
                                && old_ptr != src_old
                                && let Some(mapped) = translate(old_ptr)
                            {
                                write_uint_slice(endian, chunk, mapped)?;
                            }
                        }
                    }
                }
            }

            if let Some(old_header) = old_header {
                let (_, keep) = target.unwrap();
                let properties = ["id.properties", "id.system_properties"].map(|field| {
                    let endian = e.file.header().endian;
                    e.field(new_id, field).ok().map(|data| (field,read_uint_slice(endian,data)))
                });
                e.field(new_id,"id")?.copy_from_slice(&old_header);
                for (field, address) in properties.into_iter().flatten() { e.ptr(new_id,field,address)?; }
                let local_anim_data: HashSet<_> = if let Some(adt) = local_adt {
                    e.ptr(new_id, "adt", adt)?;
                    ba_blend::linker::owned_data_subgraph(file, new_id.old, adt).collect()
                } else {
                    HashSet::new()
                };
                for (block, _) in file.owned_data(new_id.old) {
                    if block.old != 0 && !keep.contains(&block.old) && !local_anim_data.contains(&block.old) {
                        e.delete(Key::data(new_id.old,block.old))?;
                    }
                }
                return Ok(new_id);
            }

            // Reset ID header identity fields on the copy: local, unlinked, no fake user, fresh name.
            e.string(new_id, "id.name", &name)?;
            e.ptr(new_id, "id.next", 0)?;
            e.ptr(new_id, "id.prev", 0)?;
            e.ptr(new_id, "id.lib", 0)?;
            e.int(new_id, "id.flag", src_flag & !(1 << 9))?;
            if let Some(id_sdna) = e.file.dna().find("ID") {
                if e.file.dna().field(id_sdna, "newid").is_some() {
                    e.ptr(new_id, "id.newid", 0)?;
                }
                if e.file.dna().field(id_sdna, "orig_id").is_some() {
                    e.ptr(new_id, "id.orig_id", 0)?;
                }
                if e.file.dna().field(id_sdna, "session_uid").is_some() {
                    e.int(new_id, "id.session_uid", 0)?;
                }
            }
            e.int(new_id, "id.us", 0)?;
            if evaluated.is_some() && src_key_ptr != 0 {
                // Evaluated geometry need not have the shape key's topology.
                e.ptr(new_id, "key", 0)?;
            }
            if evaluated.is_none() && kind == Kind::Mesh
                && file.get(src_old).is_some_and(|raw| raw.ptr("key") == 0 && raw.ptr("id.lib") == 0)
            {
                e.note_mesh_copy(new_id.old, src_old);
                e.note_mesh_row(new_id.old, super::MeshEditKind::UnlinkedCopy, 0..0);
            }
            Ok(new_id)
        })?;
        // Clone owned shape-key (Key) datablock on Mesh/Curve/Lattice so the copy
        // never aliases the source's Key (matching Blender's ID.copy()).
        if overrides.is_none() && evaluated.is_none() && src_key_ptr != 0
            && let Ok(src_key_h) = self.handle(Key::id(src_key_ptr))
        {
            let cloned_key = self.copy_id(src_key_h)?;
            let cloned_key_old = cloned_key.old();
            let cloned_key_k = cloned_key.key;
            self.edit(move |e| {
                e.ptr(new_key, "key", cloned_key_old)?;
                e.ptr(cloned_key_k, "from", new_key.old)?;
                e.int(cloned_key_k, "id.us", 1)?;
                Ok(())
            })?;
        }
        self.handle(new_key)
    }

    pub fn orphans_purge(
        &mut self,
        do_local_ids: bool,
        do_linked_ids: bool,
        do_recursive: bool,
    ) -> Result<usize> {
        let mut total_removed = 0usize;
        loop {
            let to_delete: Vec<u64> = {
                let file = self.document();
                let users = super::users::compute_id_users(file);
                let mut dead = Vec::new();
                for b in file.blocks() {
                    if b.code == *b"DATA"
                        || b.old == 0
                        || b.code[2..] != [0, 0]
                        || matches!(&b.code[..2], b"SC" | b"WM" | b"SR" | b"WS" | b"SN")
                    {
                        continue;
                    }
                    let Some(v) = file.get(b.old) else {
                        continue;
                    };
                    let (linked, fake_user) = if v.ty() == "ID" {
                        (v.ptr("lib") != 0, v.int("flag") & 512 != 0)
                    } else if v.field("id.name").is_some() {
                        (v.ptr("id.lib") != 0, v.int("id.flag") & 512 != 0)
                    } else {
                        continue;
                    };
                    if fake_user || users.get(&b.old).copied().unwrap_or(0) > 0 {
                        continue;
                    }
                    if &b.code[..2] == b"LI" {
                        if do_linked_ids {
                            dead.push(b.old);
                        }
                        continue;
                    }
                    if (linked && do_linked_ids) || (!linked && do_local_ids) {
                        dead.push(b.old);
                    }
                }
                dead
            };

            if to_delete.is_empty() {
                break;
            }
            let count = to_delete.len();
            self.edit(move |e| {
                let gone: HashSet<(u64, u64)> = to_delete.iter().map(|&old| (old, old)).collect();
                for &old in &to_delete {
                    let _ = super::ids::clear_pointers(e, old, &gone)?;
                }
                for old in to_delete {
                    e.delete(Key::id(old))?;
                }
                Ok(())
            })?;
            total_removed += count;
            if !do_recursive {
                break;
            }
        }
        Ok(total_removed)
    }
}