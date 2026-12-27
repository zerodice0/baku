use super::{Edit, Handle, Key, NativeEngine, Result, ShimError};
use crate::dom::{BA_ERR_NOT_FOUND, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
use ba_blend::{Dna, Endian, Value as Record};
use std::collections::HashMap;

const ACTIVE: i64 = 1 << 2;
const PIN_LAST: i64 = 1 << 4;
const LOCAL_OVERRIDE: i64 = 1;

pub(super) fn deform_only(kind: &str) -> bool {
    matches!(
        kind,
        "ARMATURE"
            | "CAST"
            | "CLOTH"
            | "COLLISION"
            | "CORRECTIVE_SMOOTH"
            | "CURVE"
            | "DISPLACE"
            | "HOOK"
            | "LAPLACIAN_DEFORM"
            | "LAPLACIAN_SMOOTH"
            | "LATTICE"
            | "MESH_CACHE"
            | "MESH_DEFORM"
            | "PARTICLE_SYSTEM"
            | "SHAPEKEY"
            | "SHRINKWRAP"
            | "SIMPLE_DEFORM"
            | "SMOOTH"
            | "SOFT_BODY"
            | "SURFACE"
            | "SURFACE_DEFORM"
            | "WARP"
            | "WAVE"
    )
}

fn needs_original(kind: &str) -> bool {
    matches!(kind, "MULTIRES" | "SOFT_BODY")
}

fn single(kind: &str) -> bool {
    matches!(
        kind,
        "CLOTH"
            | "COLLISION"
            | "DYNAMIC_PAINT"
            | "FLUID"
            | "SOFT_BODY"
    )
}

fn canonical(kind: &str) -> &str {
    match kind {
        "LAPLACIANDEFORM" => "LAPLACIAN_DEFORM",
        "LAPLACIANSMOOTH" => "LAPLACIAN_SMOOTH",
        "WEIGHT_VG_EDIT" => "VERTEX_WEIGHT_EDIT",
        "WEIGHT_VG_MIX" => "VERTEX_WEIGHT_MIX",
        "WEIGHT_VG_PROXIMITY" => "VERTEX_WEIGHT_PROXIMITY",
        _ => kind,
    }
}

fn modifier_label(kind: &str) -> String {
    match kind {
        "SUBSURF" => "Subdivision".into(),
        "NODES" => "GeometryNodes".into(),
        "LAPLACIAN_DEFORM" => "LaplacianDeform".into(),
        "LAPLACIAN_SMOOTH" => "LaplacianSmooth".into(),
        "SOFT_BODY" => "Softbody".into(),
        "DYNAMIC_PAINT" => "Dynamic Paint".into(),
        "VOLUME_TO_MESH" => "Volume to Mesh".into(),
        "VERTEX_WEIGHT_EDIT" => "VertexWeightEdit".into(),
        "VERTEX_WEIGHT_MIX" => "VertexWeightMix".into(),
        "VERTEX_WEIGHT_PROXIMITY" => "VertexWeightProximity".into(),
        _ => kind
            .split('_')
            .map(|word| {
                let mut chars = word.chars();
                let Some(first) = chars.next() else {
                    return String::new();
                };
                if word == "UV" {
                    return word.to_owned();
                }
                format!(
                    "{}{part}",
                    first.to_ascii_uppercase(),
                    part = chars.as_str().to_ascii_lowercase()
                )
            })
            .collect(),
    }
}

fn flags(value: Record<'_>) -> i64 {
    value.int("modifier.flag")
}

fn pointer_offsets<'a>(dna: &'a Dna, sdna: usize, base: usize, out: &mut Vec<(usize, &'a str, bool)>) {
    let Some(ty) = dna.structure(sdna) else {
        return;
    };
    for field in &ty.fields {
        let offset = base + field.offset;
        if field.pointer {
            let name = dna.field_name(field).trim_start_matches('*');
            let runtime = matches!(
                name,
                "runtime" | "error" | "_pad1" | "_pad2" | "fluid_mutex" | "scratch"
            ) || name.ends_with("_sharing_info")
                || ty.name == "CurveProfile" && matches!(name, "table" | "segments");
            out.extend((0..field.count).map(|i| (offset + i * dna.pointer_size(), name, runtime)));
        } else if let Some(child) = dna.find(dna.type_name(field.ty)) {
            let stride = dna.type_size(field.ty);
            for i in 0..field.count {
                pointer_offsets(dna, child, offset + i * stride, out);
            }
        }
    }
}

struct OwnedDataCopy<'file> {
    source: Record<'file>,
    owner: u64,
    addresses: HashMap<u64, u64>,
}

impl OwnedDataCopy<'_> {
    fn write(
        &mut self,
        e: &mut Edit<'_>,
        target: Key,
        sdna: usize,
        count: usize,
        payload: &[u8],
        depth: usize,
    ) -> Result<()> {
        if depth > 128 {
            return Err(ShimError::unsupported(
                "owned data is nested too deeply",
            ));
        }
        let file = e.file;
        let dna = file.dna();
        let endian = file.header().endian;
        let size = dna.pointer_size();
        let stride = dna.structure(sdna).map_or(0, |ty| ty.size);
        let mut pointers = Vec::new();
        for i in 0..count {
            pointer_offsets(dna, sdna, i * stride, &mut pointers);
        }
        let dst = e.bytes_mut(target)?;
        if dst.len() != payload.len() {
            return Err(ShimError::invalid("invalid owned data block size"));
        }
        dst.copy_from_slice(payload);
        for (offset, name, runtime) in pointers {
            // Top-level list items get fresh ListBase links from their caller.
            if depth == 0 && offset < 2 * size {
                continue;
            }
            let bytes = payload
                .get(offset..offset + size)
                .ok_or_else(|| ShimError::invalid("truncated owned data pointer"))?;
            let old = match size {
                8 => endian.u64(bytes.try_into().unwrap()),
                4 => u64::from(endian.u32(bytes.try_into().unwrap())),
                _ => return Err(ShimError::invalid("unsupported owned data pointer width")),
            };
            if old == 0 {
                continue;
            }
            let new = if runtime {
                0
            } else if let Some(&known) = self.addresses.get(&old) {
                known
            } else if let Some(block) = self.source.block(old) {
                let data = file.payload(block);
                let copy = if block.sdna == 0 {
                    let copy = e.raw(self.owner, data)?;
                    self.addresses.insert(old, copy.old());
                    copy
                } else {
                    let structure = dna
                        .structure(block.sdna)
                        .ok_or_else(|| ShimError::invalid("unknown owned data type"))?;
                    let copy = e.add(self.owner, &structure.name, block.count)?;
                    self.addresses.insert(old, copy.old());
                    self.write(e, copy, block.sdna, block.count, data, depth + 1)?;
                    copy
                };
                copy.old()
            } else if file
                .get(old)
                .is_some_and(|id| id.field("id.name").is_some())
            {
                // Referenced data-blocks are shared, never deep-copied.
                old
            } else {
                let ty = dna.structure(sdna).map_or("", |ty| ty.name.as_str());
                return Err(ShimError::unsupported(format!("{ty}.{name} has unresolved owned data")));
            };
            let bytes = match endian {
                Endian::Little => new.to_le_bytes(),
                Endian::Big => new.to_be_bytes(),
            };
            let packed = match endian {
                Endian::Little => &bytes[..size],
                Endian::Big => &bytes[8 - size..],
            };
            e.bytes_mut(target)?[offset..offset + size].copy_from_slice(packed);
        }
        Ok(())
    }
}

impl NativeEngine {
    /// Add a Catmull-Clark subdivision level while the grid has no sculpt displacement.
    pub fn multires_subdivide(&mut self, object: Handle, modifier: Handle) -> Result<()> {
        use crate::dom::bulk::{put_i32, put_ptr};

        self.writable(modifier)?;
        let ob = self.value(object)?;
        let mesh = ob
            .follow("data")
            .filter(|v| v.ty() == "Mesh")
            .ok_or_else(|| ShimError::value("Multires needs a mesh"))?;
        let mesh_key = Key::id(mesh.old());
        self.writable(self.handle(mesh_key)?)?;
        let record = self.value(modifier)?;
        if record.ty() != "MultiresModifierData" || modifier.owner() != object.old() {
            return Err(ShimError::value(
                "expected a Multires modifier of the object",
            ));
        }
        let corners = mesh.int("corners_num").max(mesh.int("totloop")) as usize;
        if corners == 0 {
            return Ok(());
        }
        let level = record.int("totlvl") + 1;
        let side = ba_blend::multires::DisplacementGrids::side_for_level(level as u32)
            .filter(|_| level <= 11)
            .ok_or_else(|| ShimError::range("Multires already has the maximum number of levels"))?;
        let samples = side * side;
        let grid_bytes = samples * 12;
        if corners
            .checked_mul(grid_bytes)
            .is_none_or(|n| n > 256 * 1024 * 1024)
        {
            return Err(ShimError::range(
                "Multires displacement grids exceed the mesh edit limit",
            ));
        }
        let sculpt = ob.int("mode") & 2 != 0;
        let (layers_path, count_path, max_path) = if mesh.field("corner_data").is_some() {
            (
                "corner_data.layers",
                "corner_data.totlayer",
                "corner_data.maxlayer",
            )
        } else {
            ("ldata.layers", "ldata.totlayer", "ldata.maxlayer")
        };
        let layers = mesh.ptr(layers_path);
        let count = mesh.int(count_path).max(0) as usize;
        let existing = mesh.array(layers_path).position(|v| v.int("type") == 19);
        let old_grid = existing
            .and_then(|i| mesh.array(layers_path).nth(i))
            .map(|layer| layer.ptr("data"))
            .unwrap_or(0);
        let mut old_disps = Vec::new();
        if let Some(layer) = existing.and_then(|i| mesh.array(layers_path).nth(i)) {
            if layer.int("flag") & (1 << 3) != 0 {
                return Err(ShimError::unsupported(
                    "subdividing external Multires displacement grids",
                ));
            }
            for grid in layer.array("data").take(corners) {
                if grid.ptr("hidden") != 0
                    || grid.data("disps").is_some_and(|raw| {
                        raw.chunks_exact(4).any(|v| {
                            grid.header().endian.u32(v.try_into().unwrap()) & 0x7fff_ffff != 0
                        })
                    })
                {
                    return Err(ShimError::unsupported(
                        "subdividing sculpted Multires grids requires displacement reshape",
                    ));
                }
                if grid.ptr("disps") != 0 {
                    old_disps.push(Key::data(mesh.old(), grid.ptr("disps")));
                }
            }
        }
        let at = existing.unwrap_or_else(|| {
            mesh.array(layers_path)
                .take(count)
                .position(|v| v.int("type") > 19)
                .unwrap_or(count)
        });
        let dna = mesh.file().dna();
        let layout = |ty, names: &[&str]| -> Result<(usize, Vec<usize>)> {
            let id = dna.find(ty).ok_or_else(|| ShimError::missing(ty))?;
            let size = dna.structure(id).unwrap().size;
            let fields = names
                .iter()
                .map(|name| {
                    dna.field(id, name)
                        .map(|field| field.offset)
                        .ok_or_else(|| ShimError::missing(*name))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((size, fields))
        };
        let (grid_size, grid_fields) = layout("MDisps", &["totdisp", "disps"])?;
        let (layer_size, layer_fields) = layout("CustomDataLayer", &["type", "data"])?;
        let header = mesh.header();
        let new_count = count + usize::from(existing.is_none());

        self.edit(|e| {
            let grids = e.add(mesh_key.old, "MDisps", corners)?;
            let zero = vec![0; grid_bytes];
            for i in 0..corners {
                let payload = e.raw(mesh_key.old, &zero)?;
                let record = &mut e.bytes_mut(grids)?[i * grid_size..][..grid_size];
                put_i32(header.endian, &mut record[grid_fields[0]..], samples as i32);
                put_ptr(
                    header.endian,
                    header.pointer_size,
                    &mut record[grid_fields[1]..],
                    payload.old,
                )?;
            }
            let table = if existing.is_some() {
                Key::data(mesh_key.old, layers)
            } else {
                let table = e.add(mesh_key.old, "CustomDataLayer", new_count)?;
                if count != 0 {
                    let saved =
                        e.bytes(Key::data(mesh_key.old, layers))?[..count * layer_size].to_vec();
                    let bytes = e.bytes_mut(table)?;
                    let split = at * layer_size;
                    bytes[..split].copy_from_slice(&saved[..split]);
                    bytes[split + layer_size..].copy_from_slice(&saved[split..]);
                    e.delete(Key::data(mesh_key.old, layers))?;
                }
                e.ptr(mesh_key, layers_path, table.old)?;
                e.int(mesh_key, count_path, new_count as i64)?;
                e.int(mesh_key, max_path, new_count as i64)?;
                table
            };
            let data = &mut e.bytes_mut(table)?[at * layer_size..][..layer_size];
            put_i32(header.endian, &mut data[layer_fields[0]..], 19);
            put_ptr(
                header.endian,
                header.pointer_size,
                &mut data[layer_fields[1]..],
                grids.old,
            )?;
            if old_grid != 0 {
                e.delete(Key::data(mesh_key.old, old_grid))?;
            }
            old_disps.sort_unstable_by_key(|k| k.old);
            old_disps.dedup();
            for old in old_disps {
                e.delete(old)?;
            }
            for field in ["totlvl", "sculptlvl", "renderlvl"] {
                e.int(modifier.key, field, level)?;
            }
            if !sculpt {
                e.int(modifier.key, "lvl", level)?;
            }
            Ok(())
        })
    }

    /// Check whether a modifier can be authored on this object's data type.
    pub fn accepts_object_modifier(&self, object: Handle, kind: &str) -> bool {
        use ba_blend::scene::ObjectType::*;
        let kind = canonical(kind);
        self.value(object).is_ok_and(|o| {
            o.ty() == "Object"
                && match ba_blend::scene::ObjectType::from_raw(o.int("type") as i16) {
                    Empty => kind == "NODES",
                    Mesh => {
                        !kind.starts_with("GREASE_PENCIL_")
                            && !matches!(kind, "LINEART" | "MESH_TO_VOLUME" | "VOLUME_DISPLACE")
                    }
                    Curve | Surface | Font => {
                        matches!(
                            kind,
                            "ARMATURE" | "ARRAY" | "BEVEL" | "BUILD" | "CAST" | "CURVE"
                                | "DECIMATE" | "EDGE_SPLIT" | "HOOK" | "LATTICE" | "MESH_CACHE"
                                | "MESH_DEFORM" | "MIRROR" | "REMESH" | "SCREW" | "SHRINKWRAP"
                                | "SIMPLE_DEFORM" | "SMOOTH" | "SOFT_BODY" | "SOLIDIFY" | "SUBSURF"
                                | "SURFACE" | "TRIANGULATE" | "WARP" | "WAVE" | "WELD"
                        ) || (!matches!(ba_blend::scene::ObjectType::from_raw(o.int("type") as i16), Surface)
                            && matches!(kind, "NODES" | "MESH_SEQUENCE_CACHE"))
                    }
                    Lattice => matches!(
                        kind,
                        "ARMATURE"
                            | "CAST"
                            | "CURVE"
                            | "HOOK"
                            | "LATTICE"
                            | "MESH_CACHE"
                            | "MESH_DEFORM"
                            | "SHRINKWRAP"
                            | "SIMPLE_DEFORM"
                            | "SOFT_BODY"
                            | "WARP"
                            | "WAVE"
                    ),
                    Curves | PointCloud => matches!(kind, "NODES" | "MESH_SEQUENCE_CACHE"),
                    Volume => matches!(kind, "NODES" | "MESH_TO_VOLUME" | "VOLUME_DISPLACE" | "MESH_SEQUENCE_CACHE" | "LINEART")
                        || kind.starts_with("GREASE_PENCIL_"),
                    GreasePencil => {
                        matches!(kind, "NODES" | "LINEART") || kind.starts_with("GREASE_PENCIL_")
                    }
                    _ => false,
                }
        })
    }

    pub fn active_modifier(&self, object: Handle) -> Result<Option<Handle>> {
        for h in self.modifiers(object)? {
            if flags(self.value(h)?) & ACTIVE != 0 {
                return Ok(Some(h));
            }
        }
        Ok(None)
    }

    pub fn set_active_modifier(&mut self, object: Handle, modifier: Option<Handle>) -> Result<()> {
        self.writable(object)?;
        let stack = self.modifiers(object)?;
        if modifier.is_some_and(|h| !stack.contains(&h)) {
            return Err(ShimError::missing("modifier is not on this object"));
        }
        let mut changes = Vec::new();
        for h in stack {
            let old = flags(self.value(h)?);
            let new = if Some(h) == modifier {
                old | ACTIVE
            } else {
                old & !ACTIVE
            };
            if new != old {
                changes.push((h.key, new));
            }
        }
        if changes.is_empty() {
            return Ok(());
        }
        self.edit(|edit| {
            for (key, new) in changes {
                edit.int(key, "modifier.flag", new)?;
            }
            Ok(())
        })
    }

    /// Create a modifier with Blender's editor initialization and mark it active.
    pub fn add_object_modifier(
        &mut self,
        object: Handle,
        kind: &str,
        name: Option<&str>,
    ) -> Result<Handle> {
        let kind = kind.to_ascii_uppercase();
        let kind = canonical(&kind);
        self.check_modifier_add(object, kind)?;
        let uid = self.next_modifier_uid(object)?;
        let default_name;
        let name = match name.filter(|name| !name.is_empty()) {
            Some(name) => name,
            None => {
                default_name = modifier_label(kind);
                &default_name
            }
        };
        self.transaction(|engine| {
            let h = engine.create_modifier(object, kind, name)?;
            if kind == "DISPLACE" {
                engine.set_f64(h, "strength", 1.0)?;
                engine.set_f64(h, "mid_level", 0.5)?;
                engine.set_str(h, "direction", "NORMAL")?;
            }
            let stack = engine.modifiers(object)?;
            let last = stack.len() - 1;
            let to = engine.modifier_insertion_index(&stack[..last], kind, false)?;
            engine.relink_modifier_range(object, stack, last, to)?;
            engine.edit(|e| {
                if e.value(h.key)?.field("modifier.persistent_uid").is_some() {
                    e.int(h.key, "modifier.persistent_uid", uid)?;
                }
                let flag = flags(e.value(h.key)?);
                if e.value(h.key)?.field("modifier.ui_expand_flag").is_some() {
                    e.int(h.key, "modifier.ui_expand_flag", 1)?;
                }
                e.int(h.key, "modifier.flag", flag | LOCAL_OVERRIDE)
            })?;
            engine.set_active_modifier(object, Some(h))?;
            if kind == "SKIN" {
                engine.ensure_skin_attributes(object)?;
            }
            if kind.starts_with("GREASE_PENCIL_") {
                engine.warn_stored_rna(object, &format!("{kind} modifier"))?;
            }
            Ok(h)
        })
    }

    pub fn ensure_skin_attributes(&mut self, object: Handle) -> Result<()> {
        let Some(mesh) = self.ptr(object, "data")? else { return Ok(()); };
        let attrs = self.mesh_attributes(mesh)?;
        let count = self.mesh_attribute_domain_count(mesh, MeshAttributeDomain::Point)?;
        if !attrs.iter().any(|a| a.name == "skin_modifier_radius") {
            self.mesh_attribute_set(mesh, "skin_modifier_radius", MeshAttributeDomain::Point,
                MeshAttributeType::Float2, MeshAttributeValues::Floats(&vec![0.25; 2 * count]))?;
        }
        if !attrs.iter().any(|a| a.name == "skin_modifier_root") {
            let mut roots = vec![0; count];
            if let Some(root) = roots.first_mut() { *root = 1; }
            self.mesh_attribute_set(mesh, "skin_modifier_root", MeshAttributeDomain::Point,
                MeshAttributeType::Bool, MeshAttributeValues::Ints(&roots))?;
        }
        Ok(())
    }

    /// Remove a modifier through the editor, keeping a neighboring modifier active.
    pub fn remove_object_modifier(&mut self, object: Handle, modifier: Handle) -> Result<()> {
        self.writable(object)?;
        self.check_local_modifier(object, modifier)?;
        let active = flags(self.value(modifier)?) & ACTIVE != 0;
        if !active {
            return self.remove_modifier(object, modifier);
        }
        let stack = self.modifiers(object)?;
        let index = stack
            .iter()
            .position(|h| *h == modifier)
            .ok_or_else(|| ShimError::missing("modifier is not on this object"))?;
        let replacement = stack
            .get(index + 1)
            .copied()
            .or_else(|| index.checked_sub(1).map(|i| stack[i]));
        self.transaction(|engine| {
            engine.set_active_modifier(object, replacement)?;
            engine.remove_modifier(object, modifier)
        })
    }

    /// Read the persistent pin-last flag of a modifier.
    pub fn modifier_pin_last(&self, modifier: Handle) -> Result<bool> {
        self.modifier_kind(modifier)?;
        Ok(flags(self.value(modifier)?) & PIN_LAST != 0)
    }

    /// Preserve Blender's list rules when setting the pin-last flag.
    pub fn set_modifier_pin_last(&mut self, modifier: Handle, pinned: bool) -> Result<()> {
        let object = self.handle(Key::id(modifier.owner()))?;
        self.writable(object)?;
        self.check_local_modifier(object, modifier)?;
        let stack = self.modifiers(object)?;
        let index = stack
            .iter()
            .position(|h| *h == modifier)
            .ok_or_else(|| ShimError::missing("modifier is not on this object"))?;
        let flag = flags(self.value(modifier)?);
        if (flag & PIN_LAST != 0) == pinned {
            return Ok(());
        }
        let mut insert = stack.len();
        while insert > 0 && flags(self.value(stack[insert - 1])?) & PIN_LAST != 0 {
            insert -= 1;
        }
        if index < insert {
            insert -= 1;
        }
        self.transaction(|engine| {
            engine.edit(|edit| {
                edit.int(
                    modifier.key,
                    "modifier.flag",
                    if pinned {
                        flag | PIN_LAST
                    } else {
                        flag & !PIN_LAST
                    },
                )
            })?;
            engine.relink_modifier_range(object, stack, index, insert)
        })
    }

    fn check_local_modifier(&self, object: Handle, modifier: Handle) -> Result<()> {
        if self.value(object)?.ptr("id.override_library") != 0
            && flags(self.value(modifier)?) & LOCAL_OVERRIDE == 0
        {
            return Err(ShimError::linked(
                "Cannot edit modifiers coming from linked data in a library override",
            ));
        }
        Ok(())
    }

    fn check_modifier_add(&self, object: Handle, kind: &str) -> Result<()> {
        self.writable(object)?;
        if !self.accepts_object_modifier(object, kind) {
            return Err(ShimError::unsupported(format!(
                "Modifiers of type {kind} cannot be added to object '{}'",
                self.value(object)?.id_name()
            )));
        }
        if self.modifier_limit_reached(object, kind)? {
            return Err(ShimError::invalid("Only one modifier of this type is allowed"));
        }
        Ok(())
    }

    pub fn modifier_limit_reached(&self, object: Handle, kind: &str) -> Result<bool> {
        let kind = canonical(kind);
        if single(kind) {
            for h in self.modifiers(object)? {
                if self.modifier_kind(h)? == kind { return Ok(true); }
            }
        }
        Ok(false)
    }

    fn next_modifier_uid(&self, object: Handle) -> Result<i64> {
        let modifiers = self.modifiers(object)?;
        let mut used = std::collections::HashSet::with_capacity(modifiers.len());
        for h in modifiers {
            used.insert(self.value(h)?.int("modifier.persistent_uid"));
        }
        (1..=i64::from(i32::MAX))
            .find(|uid| !used.contains(uid))
            .ok_or_else(|| ShimError::range("modifier identifiers exhausted"))
    }

    fn modifier_insertion_index(
        &self,
        stack: &[Handle],
        kind: &str,
        pinned: bool,
    ) -> Result<usize> {
        let mut index = stack.len();
        if !pinned {
            while index > 0 && flags(self.value(stack[index - 1])?) & PIN_LAST != 0 {
                index -= 1;
            }
        }
        if needs_original(kind) || kind == "HOOK" {
            let mut i = 0;
            while let Some(&h) = stack.get(i) {
                if !deform_only(self.modifier_kind(h)?)
                    || stack.get(i + 1).map(|&next| self.value(next).map(flags)).transpose()?.is_some_and(|flag| flag & PIN_LAST != 0)
                {
                    break;
                }
                i += 1;
            }
            return Ok(i);
        }
        Ok(index)
    }

    fn relink_modifier_range(
        &mut self,
        object: Handle,
        mut stack: Vec<Handle>,
        from: usize,
        to: usize,
    ) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let first = from.min(to);
        let last = from.max(to);
        if from < to {
            stack[first..=last].rotate_left(1);
        } else {
            stack[first..=last].rotate_right(1);
        }
        self.edit(|edit| {
            if first == 0 {
                edit.ptr(object.key, "modifiers.first", stack[0].old())?;
            } else {
                edit.ptr(stack[first - 1].key, "modifier.next", stack[first].old())?;
            }
            for i in first..=last {
                let previous = if i == 0 { 0 } else { stack[i - 1].old() };
                let next = stack.get(i + 1).map_or(0, |h| h.old());
                edit.ptr(stack[i].key, "modifier.prev", previous)?;
                edit.ptr(stack[i].key, "modifier.next", next)?;
            }
            if last + 1 == stack.len() {
                edit.ptr(object.key, "modifiers.last", stack[last].old())?;
            } else {
                edit.ptr(stack[last + 1].key, "modifier.prev", stack[last].old())?;
            }
            Ok(())
        })
    }

    fn move_modifier_impl(
        &mut self,
        object: Handle,
        from: usize,
        to: usize,
        partial: bool,
    ) -> Result<Option<&'static str>> {
        self.writable(object)?;
        let stack = self.modifiers(object)?;
        let &h = stack
            .get(from)
            .ok_or_else(|| ShimError::range(format!("Invalid original modifier index '{from}'")))?;
        self.check_local_modifier(object, h)?;
        if to >= stack.len() {
            return Err(ShimError::range(
                "Cannot move modifier beyond the end of the stack",
            ));
        }
        let kind = self.modifier_kind(h)?;
        let pinned = flags(self.value(h)?) & PIN_LAST != 0;
        let mut at = from;
        let mut warning = None;
        while at != to {
            let next = if to > at { at + 1 } else { at - 1 };
            let other = stack[next];
            let other_kind = self.modifier_kind(other)?;
            let other_pinned = flags(self.value(other)?) & PIN_LAST != 0;
            warning = match (to > at, pinned, other_pinned) {
                (true, false, true) | (false, true, false) => {
                    Some("Cannot move past a pinned modifier")
                }
                (true, _, _) if needs_original(kind) && !deform_only(other_kind) => {
                    Some("Cannot move beyond a non-deforming modifier")
                }
                (false, _, _) if !deform_only(kind) && needs_original(other_kind) => {
                    Some("Cannot move above a modifier requiring original data")
                }
                _ => None,
            };
            if let Some(message) = warning {
                if !partial {
                    return Ok(warning);
                }
                if at == from {
                    return Err(ShimError::invalid(message));
                }
                break;
            }
            at = next;
        }
        self.relink_modifier_range(object, stack, from, at)?;
        Ok(warning)
    }

    /// Reorder an object's modifiers without replacing any modifier records.
    pub fn move_modifier(&mut self, object: Handle, from: usize, to: usize) -> Result<()> {
        self.move_modifier_impl(object, from, to, false).map(|_| ())
    }

    /// As the move-to-index operator, stop at the last legal slot when partially blocked.
    pub fn move_modifier_partial(
        &mut self,
        object: Handle,
        from: usize,
        to: usize,
    ) -> Result<Option<&'static str>> {
        self.move_modifier_impl(object, from, to, true)
    }

    fn copy_modifier_particle_system(
        &mut self,
        source: Handle,
        target: Handle,
        address: u64,
    ) -> Result<u64> {
        let source_object = self.value(source)?;
        let system = source_object
            .get(address)
            .filter(|v| v.ty() == "ParticleSystem")
            .ok_or_else(|| ShimError::missing("modifier particle system"))?;
        let part = system.ptr("part");
        if let Some(existing) = self
            .value(target)?
            .list("particlesystem")
            .find(|v| v.ptr("part") == part)
        {
            return Ok(existing.old());
        }
        let source_modifier = source_object
            .list("modifiers")
            .find(|v| v.ty() == "ParticleSystemModifierData" && v.ptr("psys") == address)
            .ok_or_else(|| ShimError::missing("particle system modifier"))?;
        let source_modifier_key = Key::data(source.old(), source_modifier.old());
        let name = source_modifier.string("modifier.name").to_owned();
        let flags = flags(source_modifier);
        let uid = self.next_modifier_uid(target)?;
        let target_modifier =
            self.create_modifier_record(target, "PARTICLE_SYSTEM", &name, false)?;
        self.edit(|e| {
            let source_modifier = e.value(source_modifier_key)?;
            let owner = e.value(source.key)?;
            let system = owner
                .get(address)
                .ok_or_else(|| ShimError::missing("particle system"))?;
            let output = e.add(target.old(), "ParticleSystem", 1)?;
            let tail = e.value(target_modifier.key)?.ptr("modifier.prev");
            let name = e
                .value(target_modifier.key)?
                .string("modifier.name")
                .to_owned();
            let mut copy = OwnedDataCopy {
                source: owner,
                owner: target.old(),
                addresses: HashMap::from([
                    (address, output.old()),
                    (source_modifier.old(), target_modifier.old()),
                ]),
            };
            let dna = e.file.dna();
            copy.write(
                e,
                output,
                dna.find(system.ty()).unwrap(),
                1,
                system.bytes(),
                0,
            )?;
            copy.write(
                e,
                target_modifier.key,
                dna.find(source_modifier.ty()).unwrap(),
                1,
                source_modifier.bytes(),
                0,
            )?;
            e.ptr(output, "next", 0)?;
            e.ptr(output, "prev", 0)?;
            e.push(target.key, "particlesystem", output)?;
            e.ptr(target_modifier.key, "modifier.next", 0)?;
            e.ptr(target_modifier.key, "modifier.prev", tail)?;
            e.string(target_modifier.key, "modifier.name", &name)?;
            e.int(target_modifier.key, "modifier.persistent_uid", uid)?;
            e.int(
                target_modifier.key,
                "modifier.flag",
                (flags & PIN_LAST) | LOCAL_OVERRIDE,
            )?;
            if let Some(settings) = system.follow("part") {
                e.int(Key::id(part), "id.us", settings.int("id.us") + 1)?;
            }
            Ok(output.old())
        })
    }

    /// Copy the settings of a modifier to a different object, retaining ID references.
    pub fn copy_modifier_to_object(
        &mut self,
        source: Handle,
        modifier: Handle,
        target: Handle,
    ) -> Result<Handle> {
        let record = self.value(modifier)?;
        let name = record.string("modifier.name").to_owned();
        if self.find_modifier(source, &name)? != modifier {
            return Err(ShimError::invalid(
                "expected a modifier on the source object",
            ));
        }
        let kind = self.modifier_kind(modifier)?;
        if kind == "PARTICLE_SYSTEM" || source != target && matches!(kind, "COLLISION" | "HOOK") {
            return Err(ShimError::unsupported(format!(
                "Copying {kind} modifiers in this context is not supported"
            )));
        }
        if source != target { self.check_modifier_add(target, kind)?; }
        else { self.writable(target)?; }
        let src_flags = flags(record);
        let particle = match kind {
            "FLUID" => record.follow("flow"),
            "DYNAMIC_PAINT" => record.follow("brush"),
            _ => None,
        }
        .map_or(0, |data| data.ptr("psys"));
        self.transaction(|engine| {
            let mapped = if particle == 0 {
                None
            } else {
                Some(engine.copy_modifier_particle_system(source, target, particle)?)
            };
            let uid = engine.next_modifier_uid(target)?;
            let existing = engine.modifiers(target)?;
            let mut to = if source == target {
                existing.iter().position(|&h| h == modifier).ok_or_else(|| ShimError::missing("source modifier"))? + 1
            } else {
                engine.modifier_insertion_index(&existing, kind, src_flags & PIN_LAST != 0)?
            };
            if let Some(mapped) = mapped {
                if let Some(index) = existing.iter().position(|&h| {
                    engine.value(h).is_ok_and(|m| {
                        m.ty() == "ParticleSystemModifierData" && m.ptr("psys") == mapped
                    })
                }) {
                    to = to.max(index + 1);
                }
            }
            let h = engine.create_modifier_record(target, kind, &name, false)?;
            let unique = engine.value(h)?.string("modifier.name").to_owned();
            engine.edit(|e| {
                let tail = existing.last().map_or(0, |h| h.old());
                let src = e.value(modifier.key)?;
                let owner = e.value(source.key)?;
                let sdna = e
                    .file
                    .dna()
                    .find(src.ty())
                    .ok_or_else(|| ShimError::invalid("missing modifier SDNA"))?;
                let mut copy = OwnedDataCopy {
                    source: owner,
                    owner: target.old(),
                    addresses: HashMap::from([(modifier.old(), h.old())]),
                };
                if let Some(mapped) = mapped {
                    copy.addresses.insert(particle, mapped);
                }
                copy.write(e, h.key, sdna, 1, src.bytes(), 0)?;
                if kind == "SOFT_BODY"
                    && let Some(soft) = owner.follow("soft")
                {
                    crate::dom::nested::physics_modifiers::free(e, target.key, h.key)?;
                    let key = e.add(target.old(), soft.ty(), 1)?;
                    let sdna = e
                        .file
                        .dna()
                        .find(soft.ty())
                        .ok_or_else(|| ShimError::missing("SoftBody SDNA"))?;
                    copy.addresses.insert(soft.old(), key.old());
                    copy.write(e, key, sdna, 1, soft.bytes(), 1)?;
                    e.ptr(target.key, "soft", key.old())?;
                    e.int(target.key, "softflag", owner.int("softflag"))?;
                }
                e.ptr(h.key, "modifier.next", 0)?;
                e.ptr(h.key, "modifier.prev", tail)?;
                e.string(h.key, "modifier.name", &unique)?;
                if e.value(h.key)?.field("modifier.persistent_uid").is_some() {
                    e.int(h.key, "modifier.persistent_uid", uid)?;
                }
                e.int(
                    h.key,
                    "modifier.flag",
                    (src_flags & PIN_LAST) | LOCAL_OVERRIDE,
                )?;
                e.floats(h.key, "modifier.execution_time", &[0.0])?;
                Ok(())
            })?;
            let stack = engine.modifiers(target)?;
            let from = stack.len() - 1;
            engine.relink_modifier_range(target, stack, from, to)?;
            engine.set_active_modifier(target, Some(h))?;
            Ok(h)
        })
    }

    /// Duplicate a scene's settings but not its scene data, collections or view layers.
    pub fn copy_empty_scene(&mut self, source: Handle, name: &str) -> Result<Handle> {
        use crate::dom::{Kind, ids::init_scene, unique_name};
        if self.kind(source)? != Kind::Scene { return Err(ShimError::value("expected a Scene")); }
        let key = self.edit(|e| {
            let owner = e.value(source.key)?;
            let key = e.add_id(Kind::Scene, &unique_name(e.file, Kind::Scene, name)?)?;
            let mut copy = OwnedDataCopy { source: owner, owner: key.old, addresses: HashMap::new() };
            for field in ["r", "unit", "physics_settings", "audio", "eevee", "display_settings",
                          "view_settings", "sequencer_colorspace_settings", "display"] {
                let Some(record) = owner.field(field) else { continue; };
                let sdna = e.file.dna().find(record.ty()).ok_or_else(|| ShimError::missing(field))?;
                let staged = e.add(key.old, record.ty(), 1)?;
                copy.write(e, staged, sdna, 1, record.bytes(), 1)?;
                let bytes = e.bytes(staged)?.to_vec();
                e.field(key, field)?.copy_from_slice(&bytes);
                e.delete(staged)?;
            }
            if owner.field("lay").is_some() { e.int(key, "lay", owner.int("lay"))?; }
            let new_tools = init_scene(e, key)?;
            if let Some(tools) = owner.follow("toolsettings") {
                let sdna = e.file.dna().find("ToolSettings").ok_or_else(|| ShimError::missing("ToolSettings SDNA"))?;
                copy.addresses.insert(tools.old(), new_tools.old());
                copy.write(e, new_tools, sdna, 1, tools.bytes(), 1)?;
            }
            Ok(key)
        })?;
        self.handle(key)
    }

    pub(in crate::dom) fn copy_view_layer(&mut self, scene: Handle, source: Handle, name: &str) -> Result<Handle> {
        let key = self.edit(|e| {
            let owner = e.value(scene.key)?;
            let layer = e.value(source.key)?;
            let key = e.add(scene.owner(), "ViewLayer", 1)?;
            let sdna = e.file.dna().find("ViewLayer").ok_or_else(|| ShimError::missing("ViewLayer SDNA"))?;
            let master = owner.ptr("master_collection");
            let mut copy = OwnedDataCopy { source: owner, owner: scene.owner(), addresses: HashMap::from([
                (source.old(), key.old()), (master, master),
            ]) };
            copy.write(e, key, sdna, 1, layer.bytes(), 0)?;
            e.ptr(key, "next", 0)?;
            e.ptr(key, "prev", 0)?;
            e.string(key, "name", name)?;
            e.push(scene.key, "view_layers", key)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    /// Share actions while giving each ID independent drivers and NLA.
    pub fn replace_animation_data_batch(&mut self, pairs: &[(Handle, Handle)]) -> Result<()> {
        let mut seen = std::collections::HashSet::new();
        let mut changes = Vec::new();
        for &(source, target) in pairs {
            if source == target || !seen.insert((source, target)) { continue; }
            let from = self.value(source)?;
            let to = self.value(target)?;
            if from.ty() != to.ty() || to.field("adt").is_none() { continue; }
            let old = to.ptr("adt");
            if old == 0 && from.ptr("adt") == 0 { continue; }
            self.writable(target)?;
            let remove = if old == 0 { Vec::new() } else {
                ba_blend::linker::apidata_owned_subtree(self.document(), target.owner(), old)?
            };
            changes.push((source, target, remove));
        }
        if changes.is_empty() { return Ok(()); }
        self.edit(|e| {
            for (source, target, remove) in &changes {
                let from = e.value(source.key)?;
                let new = if let Some(adt) = from.follow("adt") {
                    let key = e.add(target.owner(), "AnimData", 1)?;
                    let sdna = e.file.dna().find("AnimData").ok_or_else(|| ShimError::missing("AnimData SDNA"))?;
                    let mut copy = OwnedDataCopy { source: from, owner: target.owner(), addresses: HashMap::from([(adt.old(), key.old())]) };
                    copy.write(e, key, sdna, 1, adt.bytes(), 1)?;
                    key.old()
                } else { 0 };
                e.ptr(target.key, "adt", new)?;
                for &old in remove { e.delete(Key::data(target.owner(), old))?; }
            }
            Ok(())
        })
    }

    /// Replace the destination lists with independent copies of the source constraints.
    pub fn replace_object_constraint_lists(&mut self, source: Handle, targets: &[Handle]) -> Result<()> {
        self.transaction(|engine| {
            let mut seen = std::collections::HashSet::new();
            let mut destinations = Vec::new();
            for &target in targets {
                if source == target || !seen.insert(target) { continue; }
                engine.writable(target)?;
                for old in engine.constraints(target)? { engine.remove_constraint(target, old)?; }
                destinations.push(target);
            }
            if destinations.is_empty() { return Ok(()); }
            engine.edit(|e| {
                let owner = e.value(source.key)?;
                let sdna = e.file.dna().find("bConstraint").ok_or_else(|| ShimError::missing("bConstraint SDNA"))?;
                for target in destinations {
                    let mut copy = OwnedDataCopy { source: owner, owner: target.old(), addresses: HashMap::new() };
                    for constraint in owner.list("constraints") {
                        let item = e.add(target.old(), "bConstraint", 1)?;
                        copy.addresses.insert(constraint.old(), item.old());
                        copy.write(e, item, sdna, 1, constraint.bytes(), 0)?;
                        e.ptr(item, "next", 0)?;
                        e.ptr(item, "prev", 0)?;
                        e.push(target.key, "constraints", item)?;
                    }
                }
                Ok(())
            })
        })
    }

    /// Resolve an optional operator name without hiding invalid/removed objects.
    pub fn modifier_named(&self, object: Handle, name: &str) -> Result<Option<Handle>> {
        match self.find_modifier(object, name) {
            Ok(h) => Ok(Some(h)),
            Err(error) if error.code == BA_ERR_NOT_FOUND => Ok(None),
            Err(error) => Err(error),
        }
    }
}
