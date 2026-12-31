use super::*;
use crate::handlers::assets::{Journal, SessionFiles};
use crate::native_assets_ops::files::{FileHost, Output};
use ba_core::dom::NativeEngine;
use serde_json::value::RawValue;
use std::{collections::{HashMap, HashSet}, io::Read as _, path::Path, sync::{LazyLock, OnceLock}};

const GEOMETRY_ATTRIBUTE_TYPES: [&str; 14] = ["BOOLEAN", "INT8", "INT16_2D", "INT", "INT32_2D", "FLOAT",
    "FLOAT2", "FLOAT_VECTOR", "FLOAT4X4", "BYTE_COLOR", "FLOAT_COLOR", "QUATERNION", "STRING", "FLOAT4"];

fn geometry_attribute_read(
    attr: ba_blend::Value<'_>, ty: i16, index: Option<usize>, len: usize, srgb: bool,
) -> Rna<HostValue> {
    use ba_blend::mesh::*;
    let stride = attribute_stride(ty).ok_or_else(|| ShimError::value("unknown geometry attribute type"))?;
    if len == 0 { return Ok(HostValue::array([])); }
    let storage = attr.follow("data").ok_or_else(|| ShimError::invalid("missing geometry attribute storage"))?;
    let single = attr.int("storage_type") == 1 || storage.int("is_single") != 0;
    let data = storage.data("data").ok_or_else(|| ShimError::invalid("missing geometry attribute data"))?;
    let row = |index: usize| {
        let start = if single { 0 } else { index * stride };
        data.get(start..start + stride).ok_or_else(|| ShimError::invalid("truncated geometry attribute storage"))
    };
    if ty == ATTR_STRING {
        let bytes = row(index.ok_or_else(|| ShimError::invalid("STRING attributes cannot be read in bulk"))?)?;
        return Ok(HostValue::array(bytes[..usize::from(bytes[255]).min(254)].iter().map(|&n| HostValue::Number(f64::from(n)))));
    }
    let endian = attr.header().endian;
    let width = geometry_attribute_width(ty);
    let component = |bytes: &[u8], i: usize| {
        let read_float = || endian.f32(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        HostValue::Number(match ty {
            ATTR_BOOL => return HostValue::Bool(bytes[0] != 0),
            ATTR_INT8 => f64::from(bytes[0] as i8),
            ATTR_INT16_2D => f64::from(endian.u16(bytes[i * 2..i * 2 + 2].try_into().unwrap()) as i16),
            ATTR_INT32 | ATTR_INT32_2D => f64::from(endian.u32(bytes[i * 4..i * 4 + 4].try_into().unwrap()) as i32),
            ATTR_BYTE_COLOR => {
                let n = f32::from(bytes[i]) / 255.0;
                f64::from(if !srgb && i < 3 { geometry_srgb_to_linear(n) } else { n })
            }
            ATTR_FLOAT_COLOR if srgb && i < 3 => f64::from(geometry_linear_to_srgb(read_float())),
            _ => f64::from(read_float()),
        })
    };
    if let Some(index) = index {
        let bytes = row(index)?;
        return Ok(if width == 1 { component(bytes, 0) }
            else { HostValue::array((0..width).map(|i| component(bytes, i))) });
    }
    let mut values = Vec::with_capacity(len.saturating_mul(width));
    for index in 0..len {
        let bytes = row(index)?;
        values.extend((0..width).map(|i| component(bytes, i)));
    }
    Ok(HostValue::array(values))
}

fn geometry_srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v.max(0.0) / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn geometry_linear_to_srgb(v: f32) -> f32 {
    if v <= 0.0031308 { 12.92 * v.max(0.0) } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

fn geometry_attribute_width(ty: i16) -> usize {
    use ba_blend::mesh::*;
    match ty {
        ATTR_INT16_2D | ATTR_INT32_2D | ATTR_FLOAT2 => 2,
        ATTR_FLOAT3 => 3,
        ATTR_BYTE_COLOR | ATTR_FLOAT_COLOR | ATTR_QUATERNION | ATTR_FLOAT4 => 4,
        ATTR_FLOAT4X4 => 16,
        _ => 1,
    }
}

fn encode_geometry_attribute(
    ty: i16, endian: ba_blend::Endian, input: &HostValue, rows: usize, srgb: bool,
) -> Rna<Vec<u8>> {
    use ba_blend::mesh::*;
    let width = geometry_attribute_width(ty);
    let stride = attribute_stride(ty).ok_or_else(|| ShimError::value("unknown geometry attribute type"))?;
    let len = match input { HostValue::Array(values) => values.len(), _ => 1 };
    let values = (0..len).map(|index| match input {
        HostValue::Array(values) => values[index].as_ref().unwrap_or(&HostValue::Undefined),
        value => value,
    });
    let integer = |v: &HostValue| match v {
        HostValue::Number(n) if n.is_finite() && n.fract() == 0.0 => Ok(*n as i64),
        _ => Err(ShimError::rna_type("expected an integer")),
    };
    if ty == ATTR_STRING {
        let mut data = vec![0; stride];
        let mut length = 0;
        for value in values.take(255) {
            let byte = u8::try_from(integer(value)?).map_err(|_| ShimError::value("expected a byte"))?;
            if byte == 0 { break; }
            data[length] = byte;
            length += 1;
        }
        data[255] = length as u8;
        return Ok(data);
    }
    if len != rows.checked_mul(width).ok_or_else(|| ShimError::range("attribute too large"))? {
        return Err(ShimError::value("wrong attribute buffer length"));
    }
    let mut data = Vec::with_capacity(rows.checked_mul(stride).ok_or_else(|| ShimError::range("attribute too large"))?);
    for (index, value) in values.enumerate() {
        let float = || match value {
            HostValue::Number(n) => Ok(*n as f32),
            _ => Err(ShimError::rna_type("expected a float")),
        };
        let color = |to_srgb: bool| -> Rna<f32> {
            let v = float()?;
            Ok(if index % 4 == 3 { v }
                else if to_srgb { geometry_linear_to_srgb(v) }
                else { geometry_srgb_to_linear(v) })
        };
        match ty {
            ATTR_BOOL => data.push(u8::from(match value {
                HostValue::Bool(b) => *b,
                v => integer(v)? != 0,
            })),
            ATTR_INT8 => data.push(integer(value)?.clamp(-128, 127) as i8 as u8),
            ATTR_INT16_2D => {
                let n = integer(value)?.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
                data.extend(match endian { ba_blend::Endian::Little => n.to_le_bytes(), ba_blend::Endian::Big => n.to_be_bytes() });
            }
            ATTR_INT32 | ATTR_INT32_2D => {
                let n = i32::try_from(integer(value)?).map_err(|_| ShimError::range("integer outside signed 32-bit range"))?;
                data.extend(match endian { ba_blend::Endian::Little => n.to_le_bytes(), ba_blend::Endian::Big => n.to_be_bytes() });
            }
            ATTR_BYTE_COLOR => {
                let v = if srgb { float()? } else { color(true)? };
                data.push((v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            }
            _ => {
                let v = if ty == ATTR_FLOAT_COLOR && srgb { color(false)? } else { float()? };
                data.extend(match endian { ba_blend::Endian::Little => v.to_le_bytes(), ba_blend::Endian::Big => v.to_be_bytes() });
            }
        }
    }
    Ok(data)
}

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("apidata", call),
    ("apidatameta", metadata),
    ("acycles", cycles_member),
];

#[derive(Default)]
pub(in crate::native_script_ops) struct ApiGraphs {
    snapshots: std::collections::HashMap<Handle, ba_core::dom::Checkpoint>,
    tags: std::collections::HashMap<Handle, u8>,
    members: std::collections::HashMap<Handle, GraphMembers>,
    copies: std::collections::HashMap<Handle, GraphCopy>,
    active: Option<(Handle, bool)>,
    relations_dirty: HashSet<Handle>,
    timings: HashMap<Handle, GraphTimings>,
}

#[derive(Default)]
struct GraphTimings {
    evaluate: std::time::Duration,
    synchronize: std::time::Duration,
    compositor_sockets: std::time::Duration,
}

const TRANSFORM: u8 = 1;
const GEOMETRY: u8 = 2;
const SHADING: u8 = 4;
const ANIMATION: u8 = 8;
const SYNC: u8 = 16;
const STAGE_NAMES: [(u8, &str); 5] = [
    (SYNC, "COPY_ON_EVAL"), (ANIMATION, "ANIMATION"), (TRANSFORM, "TRANSFORM"),
    (GEOMETRY, "GEOMETRY_EVAL"), (SHADING, "SHADING"),
];

struct GraphMembers {
    version: u64,
    ordered: Vec<Handle>,
    index: HashSet<Handle>,
    by_owner: Vec<(u64, usize)>,
    relations: Vec<(usize, usize, u8, u8)>,
    stages: Vec<u8>,
}

impl GraphMembers {
    fn owner_indices(&self, owner: u64) -> impl Iterator<Item = usize> + '_ {
        let start = self.by_owner.partition_point(|(id, _)| *id < owner);
        self.by_owner[start..].iter().take_while(move |(id, _)| *id == owner).map(|(_, index)| *index)
    }

    fn operation_masks(&self) -> Vec<u8> {
        let mut masks = self.stages.clone();
        for &(_, target, _, produces) in &self.relations {
            masks[target] |= produces;
        }
        masks
    }

    fn propagate(&self, changed: &mut HashMap<usize, u8>) {
        let mut pending: Vec<_> = changed.iter().map(|(&index, &bits)| (index, bits)).collect();
        while let Some((source, flags)) = pending.pop() {
            let start = self.relations.partition_point(|edge| edge.0 < source);
            for &(_, target, accepts, produces) in self.relations[start..].iter().take_while(|edge| edge.0 == source) {
                if flags & accepts == 0 { continue; }
                let bits = changed.entry(target).or_default();
                let additional = produces & !*bits;
                if additional != 0 {
                    *bits |= additional;
                    pending.push((target, additional));
                }
            }
        }
    }
}

fn evaluation_stages(record: ba_blend::Value<'_>) -> u8 {
    SYNC | match record.ty() {
        "Object" => TRANSFORM | GEOMETRY | SHADING,
        "Mesh" | "Curve" | "Curves" | "MetaBall" | "Lattice" | "PointCloud" | "Volume" | "GreasePencil" | "Armature" | "Key" => GEOMETRY,
        "Material" | "World" | "Light" | "Tex" | "Image" => SHADING,
        "bNodeTree" if record.string("idname") == "GeometryNodeTree" => GEOMETRY,
        "bNodeTree" => SHADING,
        "bAction" => ANIMATION,
        _ => 0,
    } | if record.ptr("adt") == 0 { 0 } else { ANIMATION }
}

fn operation_relations(
    engine: &NativeEngine, ordered: &[Handle], stages: &[u8], references: &[(u64, u64)],
) -> Vec<(usize, usize, u8, u8)> {
    let indices: HashMap<_, _> = ordered.iter().enumerate().map(|(i, id)| (id.old(), i)).collect();
    let mut edges = Vec::new();
    for &(to, from) in references {
        let (Some(&target), Some(&source)) = (indices.get(&to), indices.get(&from)) else { continue; };
        let Ok(record) = engine.value(ordered[target]) else { continue; };
        let Ok(input) = engine.value(ordered[source]) else { continue; };
        let stages = stages[target];
        let add = |edges: &mut Vec<_>, accepts, produces| edges.push((source, target, accepts, produces));
        if input.ty() == "bAction" {
            add(&mut edges, ANIMATION | SYNC, ANIMATION | match record.ty() {
                "Object" => TRANSFORM,
                _ => stages & (GEOMETRY | SHADING),
            });
        } else if record.ty() == "Object" {
            if from == record.ptr("parent") {
                add(&mut edges, TRANSFORM, TRANSFORM);
                if record.int("partype") & 15 != 0 {
                    add(&mut edges, GEOMETRY, TRANSFORM);
                }
                continue;
            }
            if from == record.ptr("data") {
                let domain = evaluation_stages(input) & (GEOMETRY | SHADING);
                add(&mut edges, domain | SYNC, if domain == 0 { GEOMETRY } else { domain });
            } else if input.ty() == "Material" {
                add(&mut edges, SHADING | SYNC, SHADING);
            } else if input.ty() == "Object" && record.ptr("constraints.first") != 0 {
                add(&mut edges, TRANSFORM | GEOMETRY, TRANSFORM);
            }
            if record.ptr("modifiers.first") != 0 || record.ptr("greasepencil_modifiers.first") != 0
                || from == record.ptr("instance_collection")
            {
                if !matches!(input.ty(), "Material" | "Library") {
                    add(&mut edges, TRANSFORM | GEOMETRY | SHADING | SYNC, GEOMETRY);
                }
            }
        } else if input.ty() == "Material" && stages & GEOMETRY != 0 && record.ty() != "Key" {
            add(&mut edges, SHADING, SHADING);
        } else if stages & SHADING != 0 && matches!(input.ty(), "bNodeTree" | "Tex" | "Image" | "Object" | "Material") {
            add(&mut edges, TRANSFORM | SHADING | SYNC, SHADING);
        } else if from == record.ptr("key") || record.ty() == "bNodeTree" && stages & GEOMETRY != 0 {
            add(&mut edges, TRANSFORM | GEOMETRY | SHADING | SYNC, GEOMETRY);
        } else if record.ty() == "Collection" && input.ty() == "Object" {
            add(&mut edges, TRANSFORM | GEOMETRY, GEOMETRY);
        }
    }
    for (target, id) in ordered.iter().enumerate() {
        let Ok(record) = engine.value(*id) else { continue; };
        if let Some(&source) = indices.get(&record.ptr("nodetree")) {
            edges.push((source, target, GEOMETRY | SHADING, stages[target] & (GEOMETRY | SHADING)));
        }
    }
    edges.retain(|edge| edge.3 != 0);
    edges.sort_unstable();
    edges.dedup();
    edges
}

struct GraphCopy {
    engine: Box<NativeEngine>,
    base: ba_blend::Blend<'static>,
    base_generation: u64,
    frame: (i32, u32),
    polygon_batch: ba_core::dom::eval::PolygonReadBatch,
    polygon_readers: Vec<NativeEngine>,
    polygon_counts: Option<(u64, HashMap<Handle, ba_core::dom::eval::PolygonCounts>)>,
}

impl GraphCopy {
    fn new(engine: &NativeEngine, layer: Handle, checkpoint: Option<&ba_core::dom::Checkpoint>) -> Rna<Self> {
        let frame = (engine.frame(), engine.subframe().to_bits());
        let checkpoint = checkpoint.filter(|checkpoint| checkpoint.frame_time() == frame);
        let engine = Box::new(engine.apidata_evaluated_copy(layer, checkpoint)?);
        let base = engine.document().clone_shared();
        let base_generation = engine.doc_generation();
        Ok(Self {
            engine, base, base_generation, frame, polygon_batch: Default::default(),
            polygon_readers: Vec::new(), polygon_counts: None,
        })
    }

    fn has_private_edits(&self) -> bool {
        self.engine.doc_generation() != self.base_generation
    }

    fn refresh(&mut self, engine: &NativeEngine, layer: Handle, tags: &HashSet<u64>) -> Rna<()> {
        let mut next = Self::new(engine, layer, None)?;
        if self.has_private_edits() {
            next.engine.apidata_replay_evaluated_edits(&self.base, &self.engine, tags)?;
        }
        *self = next;
        Ok(())
    }
}

impl ApiGraphs {
    fn version(&self, engine: &NativeEngine, layer: Handle) -> u64 {
        self.snapshots.get(&layer).map_or_else(|| engine.doc_generation(), |cp| cp.doc_generation())
    }

    fn contains(&mut self, engine: &NativeEngine, layer: Handle, id: Handle) -> Rna<bool> {
        if id == layer {
            return Ok(true);
        }
        let version = self.version(engine, layer);
        if let Some(members) = self.members.get(&layer).filter(|members| members.version == version) {
            return Ok(members.index.contains(&id));
        }
        if version == engine.doc_generation() && engine.apidata_graph_object_root(layer, id)? {
            return Ok(true);
        }
        Ok(self.members(engine, layer)?.index.contains(&id))
    }

    fn members(&mut self, engine: &NativeEngine, layer: Handle) -> Rna<&GraphMembers> {
        let version = self.version(engine, layer);
        use std::collections::hash_map::Entry;
        let build = || -> Rna<GraphMembers> {
            let references = ba_blend::linker::apidata_references(engine.document())?;
            let ordered = engine.apidata_graph_ids(layer, &references)?;
            let index = ordered.iter().copied().collect();
            let mut by_owner: Vec<_> = ordered.iter().enumerate().map(|(index, handle)| (handle.owner(), index)).collect();
            by_owner.sort_unstable();
            let stages: Vec<_> = ordered.iter().map(|&id| engine.value(id).map_or(SYNC, evaluation_stages)).collect();
            let relations = operation_relations(engine, &ordered, &stages, &references);
            Ok(GraphMembers { version, ordered, index, by_owner, relations, stages })
        };
        Ok(match self.members.entry(layer) {
            Entry::Occupied(mut entry) => {
                if entry.get().version != version {
                    entry.insert(build()?);
                }
                entry.into_mut()
            }
            Entry::Vacant(entry) => entry.insert(build()?),
        })
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Read a counted mesh from an already active graph or borrow the graph copy
    /// directly. Only geometry materialization needs the general graph switch.
    pub(super) fn polygon_count_read(
        &mut self,
        engine: &NativeEngine,
        layer: Option<Handle>,
        object: Handle,
        bulk: bool,
        read: impl FnOnce(&NativeEngine) -> Rna<Option<ba_core::dom::eval::PolygonCounts>>,
    ) -> Rna<Option<(ba_core::dom::eval::PolygonCounts, usize)>> {
        let (engine, copy) = if let Some(layer) = layer {
            let copy = self.copy_for(layer, engine)?;
            (&*copy.engine, Some((&mut copy.polygon_readers, &mut copy.polygon_counts)))
        } else if let Some(copy) = self.active.and_then(|(layer, _)| self.copies.get_mut(&layer)) {
            (engine, Some((&mut copy.polygon_readers, &mut copy.polygon_counts)))
        } else {
            (engine, None)
        };
        let Some((readers, batch)) = copy else {
            read(engine)?;
            return Ok(None);
        };
        let generation = engine.doc_generation();
        let use_batch = bulk && !engine.has_viewport_polygon_overrides();
        if use_batch && batch.as_ref().is_none_or(|(rev, _)| *rev != generation) {
            *batch = Some((generation, engine.prevalidate_polygon_count_columns()));
        }
        let count = if use_batch {
            batch.as_ref().and_then(|(_, batch)| batch.get(&object)).copied()
        } else {
            None
        };
        let value = match count {
            Some(count) => count,
            None => match read(engine)? {
                Some(count) => count,
                None => return Ok(None),
            },
        };
        if readers.last().is_none_or(|reader| reader.doc_generation() != generation) {
            readers.push(engine.frozen_polygon_reader());
        }
        Ok(Some((value, readers.len() - 1)))
    }

    pub(super) fn polygon_reader(
        &mut self, frozen: Option<usize>,
    ) -> (Option<&NativeEngine>, Option<(Handle, &mut ba_core::dom::eval::PolygonReadBatch)>) {
        let Some((layer, _)) = self.active else { return (None, None); };
        let Some(graph) = self.copies.get_mut(&layer) else { return (None, None); };
        if let Some(i) = frozen {
            (graph.polygon_readers.get(i), None)
        } else {
            (None, Some((layer, &mut graph.polygon_batch)))
        }
    }

    pub(super) fn lattice_bounds_synced(&mut self, engine: &NativeEngine, object: Handle) -> Rna<bool> {
        if self.is_active() || self.snapshots.is_empty() {
            return Ok(false);
        }
        let record = engine.value(object)?;
        if !record.follow("data").is_some_and(|data| data.ty() == "Lattice") {
            return Ok(false);
        }
        let layer = engine.view_layer()?;
        Ok(self.snapshots.contains_key(&layer) && self.members(engine, layer)?.index.contains(&object))
    }

    fn copy_for(&mut self, layer: Handle, engine: &NativeEngine) -> Rna<&mut GraphCopy> {
        use std::collections::hash_map::Entry;
        let frame = (engine.frame(), engine.subframe().to_bits());
        Ok(match self.copies.entry(layer) {
            Entry::Occupied(entry) => {
                let copy = entry.into_mut();
                if copy.frame != frame {
                    copy.refresh(engine, layer, &HashSet::new())?;
                }
                copy
            }
            Entry::Vacant(entry) => entry.insert(GraphCopy::new(engine, layer, self.snapshots.get(&layer))?),
        })
    }

    fn enter(&mut self, layer: Handle, engine: &mut NativeEngine, touched: bool) -> Rna<()> {
        if self.is_active() {
            return Err(ShimError::value("an evaluated graph is already active"));
        }
        let copy = self.copy_for(layer, engine)?;
        std::mem::swap(engine, copy.engine.as_mut());
        self.active = Some((layer, touched));
        Ok(())
    }

    fn leave(&mut self, engine: &mut NativeEngine) -> Option<bool> {
        let (layer, touched) = self.active.take()?;
        let authored = self.copies.get_mut(&layer).expect("active graph slot");
        std::mem::swap(engine, authored.engine.as_mut());
        Some(touched)
    }
}
type MainSlot = (NativeEngine, ba_core::dom::Checkpoint);
/// Switches document ownership only for accesses through an isolated Main wrapper.
#[derive(Default)]
pub(in crate::native_script_ops) struct TempMains {
    mains: Vec<Option<Box<MainSlot>>>,
    active: Vec<usize>,
}
impl TempMains {
    fn start(&mut self, path: &str) -> Rna<usize> {
        Ok(self.insert(NativeEngine::apidata_temporary(path)?))
    }

    fn insert(&mut self, engine: NativeEngine) -> usize {
        let clean = engine.checkpoint();
        let slot = Box::new((engine, clean));
        if let Some(i) = self.mains.iter().position(Option::is_none) {
            self.mains[i] = Some(slot);
            return i;
        }
        self.mains.push(Some(slot));
        self.mains.len() - 1
    }
    fn enter(
        &mut self,
        id: usize,
        engine: &mut NativeEngine,
        clean: &mut ba_core::dom::Checkpoint,
    ) -> Rna<()> {
        if self.active.contains(&id) {
            return Err(ShimError::value("temporary Main is already active"));
        }
        let slot = self
            .mains
            .get_mut(id)
            .and_then(Option::as_deref_mut)
            .ok_or_else(|| ShimError::removed("temporary Main is closed"))?;
        engine.swap_preference_state(&mut slot.0);
        std::mem::swap(engine, &mut slot.0);
        std::mem::swap(clean, &mut slot.1);
        self.active.push(id);
        Ok(())
    }
    fn leave(&mut self, engine: &mut NativeEngine, clean: &mut ba_core::dom::Checkpoint) {
        if let Some(id) = self.active.pop() {
            let slot = self.mains[id].as_mut().expect("active Main slot");
            engine.swap_preference_state(&mut slot.0);
            std::mem::swap(engine, &mut slot.0);
            std::mem::swap(clean, &mut slot.1);
        }
    }
    pub(in crate::native_script_ops) fn restore(
        &mut self,
        engine: &mut NativeEngine,
        clean: &mut ba_core::dom::Checkpoint,
    ) {
        while !self.active.is_empty() {
            self.leave(engine, clean);
        }
    }
    fn close(&mut self, id: usize) -> Rna<()> {
        if self.active.contains(&id) {
            return Err(ShimError::value("cannot close an active Main"));
        }
        self.mains
            .get_mut(id)
            .ok_or_else(|| ShimError::removed("temporary Main is closed"))?
            .take();
        Ok(())
    }
}

static CYCLES_TYPES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("apidata_cycles.json")).expect("Blender Cycles RNA metadata")
});

fn cycles_member(args: Vec<HostValue>) -> Host {
    step("Cycles settings", |run| {
        let owner = run.refs.record(number(&args, 0)?)?;
        let group = text(&args, 1)?;
        let key = text(&args, 2)?;
        let label = match (run.engine.value(owner)?.ty(), group.as_str()) {
            ("Scene", "cycles") => "CyclesRenderSettings",
            ("Scene", "cycles_curves") => "CyclesCurveRenderSettings",
            ("Object", "cycles") => "CyclesObjectSettings",
            ("Mesh" | "Curve" | "MetaBall", "cycles") => "CyclesMeshSettings",
            ("Material", "cycles") => "CyclesMaterialSettings",
            ("Lamp", "cycles") => "CyclesLightSettings",
            ("Camera", "cycles_custom") => "CyclesCustomCameraSettings",
            ("World", "cycles") => "CyclesWorldSettings",
            ("World", "cycles_visibility") => "CyclesVisibilitySettings",
            ("ViewLayer", "cycles") => "CyclesRenderLayerSettings",
            _ => {
                return Err(ShimError::rna_type(
                    "not a registered Cycles settings group",
                ));
            }
        };
        if let Some(mode) = args.get(4) {
            let stored = run.engine.settings_member(owner, &group, &key)?;
            return Ok(if mode.as_str() == Some("raw") {
                stored.as_ref().map_or(HostValue::Undefined, HostValue::from_json)
            } else {
                HostValue::Bool(stored.is_some())
            });
        }
        let property = CYCLES_TYPES[label]["properties"]
            .get(&key)
            .or_else(|| CYCLES_TYPES["PropertyGroup"]["properties"].get(&key));
        let Some(property) = property else {
            return if args.get(3).is_none() {
                Ok(HostValue::Undefined)
            } else {
                Err(ShimError::rna_type(format!(
                    "{label}.{key} is not a property"
                )))
            };
        };
        let kind = property["type"].as_str().unwrap_or_default();
        if kind == "POINTER" && args.get(3).is_none() {
            let id = run.engine.settings_member(owner, &group, &key)?;
            let target = id.as_ref().and_then(|value| value["\0id"].as_str()).and_then(|old| old.parse::<u64>().ok())
                .and_then(|old| run.engine.items(ba_core::dom::Kind::Object).into_iter().find(|object| object.old() == old));
            return Ok(target.map_or(HostValue::Null, |object| wrap_record(run, object)));
        }
        if let Some(arg) = args.get(3) {
            if property["is_readonly"] == true {
                return Err(ShimError::read_only(format!("{label}.{key}")));
            }
            let value = to_json(arg)?;
            let wrong_type = || ShimError::rna_type(format!("{label}.{key}: expected {kind}"));
            let stored = match kind {
                "BOOLEAN" => json!(i64::from(value.as_bool().ok_or_else(wrong_type)?)),
                "INT" => json!(value.as_i64().ok_or_else(wrong_type)?.clamp(
                    property["hard_min"].as_i64().unwrap_or(i32::MIN.into()),
                    property["hard_max"].as_i64().unwrap_or(i32::MAX.into()),
                )),
                "FLOAT" => json!(
                    value.as_f64().ok_or_else(wrong_type)?.clamp(
                        property["hard_min"]
                            .as_f64()
                            .unwrap_or(-f64::from(f32::MAX)),
                        property["hard_max"].as_f64().unwrap_or(f64::from(f32::MAX)),
                    )
                ),
                "STRING" if value.is_string() => value,
                "ENUM" => {
                    let item = value.as_str().ok_or_else(wrong_type)?;
                    json!(
                        property["enum_items"][item]["value"]
                            .as_i64()
                            .ok_or_else(|| ShimError::rna_type(format!(
                                "enum {item:?} not found"
                            )))?
                    )
                }
                _ => return Err(wrong_type()),
            };
            run.engine.set_registered_group_value(owner, &group, &key, stored)?;
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        let raw = run.engine.settings_member(owner, &group, &key)?;
        let raw = raw.as_ref();
        let default = property
            .get("default_array")
            .or_else(|| property.get("default"));
        let value = match (kind, raw) {
            ("BOOLEAN", Some(stored)) => {
                return Ok(HostValue::Bool(
                    stored
                        .as_bool()
                        .unwrap_or_else(|| stored.as_i64().is_some_and(|x| x != 0)),
                ));
            }
            ("ENUM", Some(stored)) => stored
                .as_i64()
                .and_then(|code| {
                    property["enum_items"]
                        .as_object()?
                        .values()
                        .find(|item| item["value"].as_i64() == Some(code))
                        .and_then(|item| item.get("identifier"))
                })
                .or(default),
            _ => raw.or(default),
        };
        Ok(value.map_or(HostValue::Undefined, HostValue::from_json))
    })
}

/// Index the generated metadata without decoding property tables for types
/// the script never uses.
type OutlinerProperty = ba_core::dom::outliner_tree::OutlinerRnaProperty;

#[derive(serde::Deserialize)]
struct OutlinerProperties {
    base: Option<String>,
    #[serde(deserialize_with = "ordered_properties")]
    properties: Vec<OutlinerProperty>,
}

fn ordered_properties<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<OutlinerProperty>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Vec<OutlinerProperty>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("ordered RNA property definitions")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(self, mut input: M) -> Result<Self::Value, M::Error> {
            let mut properties = Vec::new();
            while let Some((_, prop)) = input.next_entry::<serde::de::IgnoredAny, OutlinerProperty>()? {
                if prop.identifier != "rna_type" { properties.push(prop); }
            }
            Ok(properties)
        }
    }
    deserializer.deserialize_map(Visitor)
}

#[derive(Default)]
struct MetadataRow {
    parsed: OnceLock<Value>,
    outliner: OnceLock<Vec<OutlinerProperty>>,
}

/// Packed index generated by `generate_apidata.py`. Searching it does not
/// allocate the full table or inflate any unrequested structs.
struct PackedTypes {
    count: usize,
    index: &'static [u8],
    names: &'static str,
    dictionary: &'static [u8],
    blocks: &'static [u8],
    pages: Box<[OnceLock<Box<[MetadataRow; Self::PAGE_SIZE]>>]>,
}

impl PackedTypes {
    const STRIDE: usize = 16;
    const PUBLIC: usize = 1 << 31;
    const PAGE_SIZE: usize = 32;

    fn int(bytes: &[u8], offset: usize) -> usize {
        u32::from_le_bytes(bytes[offset..][..4].try_into().unwrap()) as usize
    }

    fn new(source: &'static [u8]) -> Self {
        let count = Self::int(source, 0);
        let names_len = Self::int(source, 4);
        let dict_len = Self::int(source, 8);
        let (index, rest) = source[12..].split_at((count + 1) * Self::STRIDE);
        let (names, rest) = rest.split_at(names_len);
        let (dictionary, blocks) = rest.split_at(dict_len);
        let names = std::str::from_utf8(names).expect("generated Blender metadata names");
        let pages = (0..count.div_ceil(Self::PAGE_SIZE)).map(|_| OnceLock::new()).collect();
        Self { count, index, names, dictionary, blocks, pages }
    }

    fn name_offset(&self, i: usize) -> usize {
        Self::int(self.index, i * Self::STRIDE)
    }

    fn name(&self, i: usize) -> &'static str {
        let start = self.name_offset(i) & !Self::PUBLIC;
        let end = (self.name_offset(i + 1) & !Self::PUBLIC) - 1;
        &self.names[start..end]
    }

    fn base(&self, i: usize) -> Option<&'static str> {
        Self::int(self.index, i * Self::STRIDE + 12).checked_sub(1).map(|base| self.name(base))
    }

    fn public_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        (0..self.count).filter(|&i| self.name_offset(i) & Self::PUBLIC != 0)
            .map(|i| self.name(i).trim_start_matches('$'))
    }

    fn find(&self, name: &str) -> Option<usize> {
        let (mut start, mut end) = (0, self.count);
        while start < end {
            let mid = start + (end - start) / 2;
            match self.name(mid).cmp(name) {
                std::cmp::Ordering::Less => start = mid + 1,
                std::cmp::Ordering::Greater => end = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    fn class(&self, name: &str) -> Option<usize> {
        if name.contains("_OT_") {
            if let Some(i) = self.find(&format!("${name}")) {
                return Some(i);
            }
        }
        self.find(name)
    }

    fn decode(&self, i: usize) -> Vec<u8> {
        let entry = i * Self::STRIDE;
        let start = Self::int(self.index, entry + 4);
        let end = Self::int(self.index, entry + 4 + Self::STRIDE);
        let len = Self::int(self.index, entry + 8);
        let mut data = Vec::with_capacity(len);
        let mut decoder = flate2::Decompress::new(false);
        decoder.set_dictionary(self.dictionary).expect("generated Blender metadata dictionary");
        let status = decoder.decompress_vec(&self.blocks[start..end], &mut data, flate2::FlushDecompress::Finish)
            .expect("generated Blender metadata");
        assert_eq!(status, flate2::Status::StreamEnd);
        assert_eq!(data.len(), len);
        data
    }

    fn row(&self, i: usize) -> &MetadataRow {
        let page = self.pages[i / Self::PAGE_SIZE].get_or_init(|| Box::new(std::array::from_fn(|_| MetadataRow::default())));
        &page[i % Self::PAGE_SIZE]
    }

    fn get_index(&self, i: usize) -> &Value {
        self.row(i).parsed.get_or_init(|| {
            serde_json::from_slice(&self.decode(i)).expect("generated Blender metadata")
        })
    }

    fn get(&self, name: &str) -> Option<&Value> {
        self.find(name).map(|i| self.get_index(i))
    }

    fn outliner(&self, name: &str) -> Option<&[OutlinerProperty]> {
        let i = self.find(name)?;
        Some(self.row(i).outliner.get_or_init(|| {
            let OutlinerProperties { base, mut properties } =
                serde_json::from_slice(&self.decode(i)).expect("generated Blender RNA property definitions");
            if let Some(disabled) = OUTLINER_NONANIMATABLE.get(name) {
                for property in &mut properties {
                    if disabled.iter().any(|&id| id == property.identifier) {
                        property.is_animatable = Some(false);
                    }
                }
            }
            if let Some(base) = base.as_deref().and_then(|base| self.outliner(base)) {
                let mut inherited = Vec::with_capacity(base.len() + properties.len());
                inherited.extend_from_slice(base);
                inherited.append(&mut properties);
                inherited
            } else { properties }
        }))
    }
}

// RNA flags recorded from Blender 5.3.1 for writable numeric and enum properties.
static OUTLINER_NONANIMATABLE: LazyLock<HashMap<&'static str, Vec<&'static str>>> =
    LazyLock::new(|| serde_json::from_str(include_str!("apidata_nonanimatable.json"))
        .expect("generated Blender RNA animation flags"));

static TYPES: LazyLock<PackedTypes> =
    LazyLock::new(|| PackedTypes::new(include_bytes!("apidata_rna.bin")));

pub(crate) fn rna_type_metadata(name: &str) -> Option<&'static Value> {
    TYPES.get(name).or_else(|| CYCLES_TYPES.get(name))
}

pub(in crate::native_script_ops) fn animation_property_label(mut ty: &str, property: &str) -> Option<(&'static str, Option<&'static str>)> {
    loop {
        let info = TYPES.get(ty)?;
        if let Some(prop) = info["properties"].get(property) {
            let array = (prop["array_length"].as_u64().unwrap_or_default() != 0).then(|| {
                match prop["subtype"].as_str().unwrap_or("") {
                    "QUATERNION" | "AXISANGLE" => "WXYZ",
                    "TRANSLATION" | "DIRECTION" | "VELOCITY" | "ACCELERATION" | "XYZ" | "XYZ_LENGTH" | "EULER" => "XYZW",
                    "COLOR" | "COLOR_GAMMA" => "RGBA",
                    _ => "",
                }
            });
            return Some((prop["name"].as_str()?, array));
        }
        ty = info["base"].as_str()?;
    }
}

pub(in crate::native_script_ops) fn nla_property_default(sdna: &str, path: &str, index: usize) -> Option<f32> {
    numeric_property_default(&super::type_name(sdna), path, index)
}

pub(in crate::native_script_ops) fn button_property_default(sdna:&str,path:&str)->Option<Value> {
    let name=super::type_name(sdna);
    let mut ty=rna_type_metadata(&name)?;
    loop {
        if let Some(prop)=ty["properties"].get(path) {
            return prop.get("default_array").filter(|array|array.as_array().is_some_and(|v|!v.is_empty()))
                .or_else(||prop.get("default")).cloned();
        }
        ty=rna_type_metadata(ty["base"].as_str()?)?;
    }
}

pub(in crate::native_script_ops) fn outliner_properties(ty: &str) -> Option<&'static [OutlinerProperty]> {
    TYPES.outliner(ty)
}

pub(in crate::native_script_ops) fn numeric_property_default(ty: &str, path: &str, index: usize) -> Option<f32> {
    let mut ty = rna_type_metadata(ty)?;
    loop {
        if let Some(property) = ty["properties"].get(path) {
            if property["type"].as_str() == Some("ENUM") {
                let default = property.get("default")?;
                return default.as_f64().map(|value| value as f32).or_else(|| {
                    property["enum_items"][default.as_str()?]["value"].as_f64().map(|value| value as f32)
                });
            }
            if !matches!(property["type"].as_str(), Some("FLOAT" | "INT" | "BOOLEAN")) { return Some(0.); }
            let value = property.get("default_array").and_then(|v| v.get(index)).or_else(|| property.get("default"))?;
            return value.as_f64().map(|v| v as f32).or_else(|| value.as_bool().map(|v| if v { 1. } else { 0. }));
        }
        ty = rna_type_metadata(ty["base"].as_str()?)?;
    }
}

type NodeMetadata = HashMap<String, (&'static RawValue, OnceLock<Value>)>;

static NODES: LazyLock<NodeMetadata> = LazyLock::new(|| {
    let entries: HashMap<String, &'static RawValue> =
        serde_json::from_str(include_str!("apidata_nodes.json")).expect("generated Blender nodes");
    entries.into_iter().map(|(name, raw)| (name, (raw, OnceLock::new()))).collect()
});

pub(crate) fn node_metadata(name: &str) -> Option<&'static Value> {
    let (source, parsed) = NODES.get(name)?;
    Some(parsed.get_or_init(|| serde_json::from_str(source.get()).expect("generated Blender node")))
}

pub(in crate::native_script_ops) fn builtin_keying_set(index: usize) -> Option<&'static str> {
    node_metadata("$keying_sets")?.get(index)?.get(0)?.as_str()
}

pub(super) fn preference_property(ty: &str, key: &str) -> Option<&'static Value> {
    TYPES.get(ty)?.get("properties")?.get(key)
}

pub(super) fn metadata(args: Vec<HostValue>) -> Host {
    let table = optional_text(&args, 0).unwrap_or_default();
    let key = optional_text(&args, 1).unwrap_or_default();
    if table == "storm" && key == "enabled" {
        return Ok(HostValue::Bool(with_run(|run| run.engine.storm_enabled().unwrap_or(false)).unwrap_or(false)));
    }
    if table == "preferences" && key == "asset_libraries" {
        return Ok(with_run(|run| HostValue::from_json(&serde_json::json!(run.config.filepaths.asset_libraries)))
            .unwrap_or_else(|| HostValue::array(Vec::new())));
    }
    if table == "type_names" {
        return Ok(HostValue::array(TYPES.public_names().map(HostValue::from)));
    }
    if table == "type_exists" {
        return Ok(HostValue::Bool(TYPES.class(&key).is_some() || CYCLES_TYPES.get(&key).is_some()));
    }
    let find_type = rna_type_metadata;
    if table == "property_names" {
        // A typo hint only needs identifiers. Do not marshal enum items,
        // parameter defaults, or complete bl_rna objects to the VM.
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        let mut entry = find_type(&key);
        while let Some(data) = entry {
            if let Some(properties) = data["properties"].as_object() {
                for name in properties.keys() {
                    if seen.insert(name.as_str()) {
                        names.push(HostValue::from(name.as_str()));
                    }
                }
            }
            entry = data["base"].as_str().and_then(find_type);
        }
        return Ok(HostValue::array(names));
    }
    if table == "bpy_type_base" {
        return Ok(if let Some(i) = TYPES.class(&key) {
            TYPES.base(i).map_or(HostValue::Null, HostValue::from)
        } else {
            CYCLES_TYPES.get(&key).map_or(HostValue::Bool(false), |row| HostValue::from_json(&row["base"]))
        });
    }
    let data = match table.as_str() {
        "node" => node_metadata(&key),
        "bpy_type" => TYPES.class(&key).map(|i| TYPES.get_index(i)).or_else(|| CYCLES_TYPES.get(&key)),
        _ => find_type(&key),
    };
    Ok(data.map_or(HostValue::Null, HostValue::from_json))
}
fn handles(run: &mut Run<'_>, v: impl IntoIterator<Item = Handle>) -> HostValue {
    HostValue::array(v.into_iter().map(|h| wrap_record(run, h)))
}
fn pointer(run: &mut Run<'_>, h: Option<Handle>) -> HostValue {
    h.map_or(HostValue::Null, |h| wrap_record(run, h))
}
fn boolean(args: &[HostValue], i: usize) -> bool {
    matches!(args.get(i), Some(HostValue::Bool(true)))
}
pub(super) fn json_arg(args: &[HostValue], i: usize) -> Rna<Value> {
    args.get(i)
        .map(to_json)
        .transpose()
        .map(|x| x.unwrap_or(Value::Null))
}
fn integer(args: &[HostValue], i: usize) -> Rna<i64> {
    let f = number(args, i)?;
    if !f.is_finite() || f.fract() != 0. || f.abs() > i64::MAX as f64 {
        return Err(ShimError::value("expected a whole number"));
    }
    Ok(f as i64)
}
fn file_capability(op: &str) -> Option<(&'static str, &'static str)> {
    Some(match op {
        "text_load" => ("BlendDataTexts", "load"),
        "movieclip_load" => ("BlendDataMovieClips", "load"),
        "sound_load" => ("BlendDataSounds", "load"),
        "text_write" => ("Text", "write"),
        "text_modified" => ("Text", "is_modified"),
        "asset_generate_preview" => ("ID", "asset_generate_preview"),
        "image_save" => ("Image", "save"),
        "image_save_render" => ("Image", "save_render"),
        "clip_fps" => ("MovieClip", "fps"),
        "clip_metadata" => ("MovieClip", "metadata"),
        "clip_reload" => ("MovieClip", "reload"),
        "pack_file" => ("Sound", "pack"),
        "graph_debug_gnuplot" => ("Depsgraph", "debug_stats_gnuplot"),
        _ => return None,
    })
}
fn scene_field(v: ba_blend::Value<'_>, name: &str) -> Value {
    let n = v.int("r.im_format.imtype");
    match name {
        "file_extension" => json!(extension(n)),
        "is_movie_format" => json!(n == 24),
        "has_multiple_engines" => json!(true),
        _ => Value::Null,
    }
}
fn extension(n: i64) -> &'static str {
    match n {
        0 | 14 => ".tga",
        1 => ".rgb",
        4 => ".jpg",
        20 => ".bmp",
        21 => ".hdr",
        22 => ".tif",
        23 | 28 => ".exr",
        24 => ".mp4",
        26 => ".cin",
        27 => ".dpx",
        30 => ".jp2",
        35 => ".webp",
        _ => ".png",
    }
}

/// The Clip Graph plots the weighted residual at each enabled tracked marker, not the
/// bundle's average error. Reuse the solver's calibrated distortion model and inverse
/// reconstructed cameras (one per frame, shared across all tracks).
fn clip_graph_errors(e:&NativeEngine,clip:Handle,only_selected:bool,show_hidden:bool)->Rna<Value> {
    use ba_core::blend_bridge::motion_tracking::{clip_extent,lens};
    use glam::{DMat4,DVec2,DVec3};

    let c=e.value(clip)?;
    let Some(object)=e.tracking_active(clip)? else{return Ok(Value::Null);};
    let object=e.value(object)?;
    let Some(lens)=lens(c).filter(|l|l.focal>0.&&!l.image_size.contains(&0)) else{return Ok(Value::Null);};
    let [w,h]=clip_extent(c);
    let aspect=f64::from(c.float("tracking.camera.pixel_aspect")).max(f64::EPSILON);
    let extent=DVec2::new(w,h/aspect);
    let center=extent*0.5;
    let principal=DVec2::from_array(lens.principal);
    let view_focal=if w>=h {lens.focal}else{lens.focal*h/(w*aspect)};
    let shift=(principal-center)*DVec2::new(1.,aspect)*w.min(h)/w;
    let start=c.int("start_frame")-1;
    let mut cameras=HashMap::new();
    for camera in object.array("reconstruction.cameras") {
        let m=DMat4::from_cols_array(&camera.floats::<16>("mat").map(f64::from));
        if m.is_finite()&&m.determinant()!=0. {
            cameras.insert(camera.int("framenr"),m.inverse());
        }
    }

    let mut weights=HashMap::new();
    if let Some(binding)=e.ptr(clip,"adt")?
        && let Some(action)=e.action_binding_get(binding,false)?
    {
        let slot=e.action_binding_get(binding,true)?.and_then(|s|e.value(s).ok()).map(|s|s.int("handle"));
        let mut curves=e.collection_items(action,"fcurves")?;
        if let Some(slot)=slot {
            for bag in e.collection_items(action,"channelbags")? {
                if e.value(bag)?.int("slot_handle")==slot {
                    curves.extend(e.collection_items(bag,"fcurves")?);
                }
            }
        }
        for curve in curves {
            let v=e.value(curve)?;
            if let Some(data)=v.data("rna_path").or_else(||v.data("rna_path_ptr"))
                && let Ok(path)=std::str::from_utf8(data.split(|&b|b==0).next().unwrap_or_default())
                && path.ends_with("].weight")
            {
                weights.insert(path,curve);
            }
        }
    }
    let object_name=json!(object.string("name"));
    let tracks=object.list("tracks").map(|track|{
        let flag=track.int("flag");
        if flag&2==0 || (!show_hidden&&flag&32!=0)
            || (only_selected&&(flag|track.int("pat_flag")|track.int("search_flag"))&1==0)
        {
            return Vec::new();
        }
        let name=json!(track.string("name"));
        let weight=weights.get(format!("tracking.objects[{object_name}].tracks[{name}].weight").as_str())
            .or_else(||weights.get(format!("tracking.tracks[{name}].weight").as_str())).copied();
        let bundle=DVec3::from_array(track.floats::<3>("bundle_pos").map(f64::from));
        let offset=DVec2::from_array(track.floats::<2>("offset").map(f64::from));
        track.array("markers").map(|marker|{
            if marker.int("flag")&1!=0 {return None;}
            let frame=marker.int("framenr");
            let world=cameras.get(&(frame+start)).map_or(bundle,|m|m.transform_point3(bundle));
            let undistorted=(world.truncate()/(-world.z)*view_focal+center+shift-principal)/lens.focal;
            let observed=(DVec2::from_array(marker.floats::<2>("pos").map(f64::from))+offset)*extent;
            let weight=weight.and_then(|fc|e.fcurve_evaluate(fc,(frame+start) as f32).ok())
                .unwrap_or_else(||track.float("weight"));
            let error=lens.project(undistorted).distance(observed)*f64::from(weight);
            error.is_finite().then_some(error)
        }).collect::<Vec<_>>()
    }).collect::<Vec<_>>();
    Ok(json!(tracks))
}

pub(super) fn get(run: &mut Run<'_>, reference: &RnaRef, k: &str) -> Rna<Option<HostValue>> {
    if matches!(reference, RnaRef::Data) {
        return Ok(Some(match k {
            "is_saved" => HostValue::Bool(!run.engine.file_path().is_empty()),
            "version" | "use_autopack" | "colorspace.working_space" | "colorspace.working_space_interop_id"
            | "colorspace.ocio_config_source" | "colorspace.ocio_config_path"
            | "colorspace.is_failed_opencolorio_config" | "colorspace.is_missing_opencolorio_config" =>
                HostValue::from_json(&run.engine.apidata_global(k)),
            _ => return Ok(None),
        }));
    }
    let RnaRef::Record(h) = *reference else {
        return Ok(None);
    };
    if k=="owner_ids" {
        let v=run.engine.value(h)?;
        if v.ty()=="WorkSpace" {
            let owners:Vec<_>=v.list("owner_ids").map(|owner|json!({"name":owner.string("name")})).collect();
            return Ok(Some(HostValue::from_json(&json!(owners))));
        }
    }
    if matches!(k, "_studio_area_vertices" | "_studio_region_active_win") {
        let area = run.engine.value(h)?;
        if area.ty() == "ScrArea" {
            if k == "_studio_region_active_win" {
                return Ok(Some(HostValue::Number(area.int("region_active_win") as f64)));
            }
            if let (Some(lo), Some(hi)) = (area.follow("v1"), area.follow("v3")) {
                return Ok(Some(HostValue::array([lo.int("vec.x"), lo.int("vec.y"), hi.int("vec.x"), hi.int("vec.y")]
                    .map(|v| HostValue::Number(v as f64)))));
            }
        }
    }
    if matches!(k,"type"|"ui_type") {
        let value = run.engine.value(h)?;
        if value.ty() == "ScrArea" {
            // Global editors are present in Area.type, but not in the selectable UI enum.
            let label = if k == "ui_type" && matches!(value.int("spacetype"), 21 | 22) {
                ""
            } else {
                run.engine.screen_space_type(h, k == "ui_type")?
            };
            return Ok(Some(HostValue::from(label)));
        }
    }
    if k=="type" {
        let v=run.engine.value(h)?;
        let name=match v.ty() {
            "ARegion"=>[
                "WINDOW","HEADER","CHANNELS","TEMPORARY","UI","TOOLS","TOOL_PROPS","PREVIEW",
                "HUD","NAVIGATION_BAR","EXECUTE","FOOTER","TOOL_HEADER","XR","ASSET_SHELF",
                "ASSET_SHELF_HEADER","SCRUBBING",
            ].get(v.int("regiontype") as usize),
            _=>None,
        };
        if let Some(&name)=name {return Ok(Some(HostValue::from(name)));}
    }
    if matches!(k.rsplit('.').next(), Some("brush" | "brush_asset_reference" | "cavity_curve" | "mesh_automasking_settings" | "palette"))
        && let Some(target) = run.engine.apidata_paint_pointer(h, k)?
    {
        return Ok(Some(match target {
            Some(h) => wrap(run, RnaRef::Record(h)),
            None => HostValue::Null,
        }));
    }
    if matches!(k, "unified_paint_settings" | "image_paint.unified_paint_settings")
        && (run.engine.value(h)?.field("paint.unified_paint_settings").is_some()
            || run.engine.value(h)?.field("imapaint.paint.unified_paint_settings").is_some())
    {
        return Ok(Some(HostValue::from_json(&json!({"__rna_subrecord": "UnifiedPaintSettings"}))));
    }
    let json = match k {
        "studio_animation_rows" => {
            if run.engine.value(h)?.ty() != "ScrArea" { return Ok(None); }
            let rows=super::super::ops::studio_animation_rows(run.engine,h)?;
            return Ok(rows.map(|rows|HostValue::array(rows.into_iter().map(|row|{
                let record=wrap(run,RnaRef::Record(row.record));
                let curve=row.curve.map_or(HostValue::Null,|h|wrap(run,RnaRef::Record(h)));
                HostValue::array([record,HostValue::Number(row.depth as f64),curve,
                    HostValue::from_json(&json!(row.transforms)),HostValue::from(row.kind),
                    HostValue::from_json(&json!(row.expanded)),HostValue::from_json(&json!(row.aggregate)),
                    HostValue::from_json(&json!(row.discrete))])
            }))))
        }
        "studio_graph_curves" => {
            if run.engine.value(h)?.ty()!="ScrArea" {return Ok(None);}
            let curves=super::super::ops::studio_graph_curves(run.engine,h)?;
            return Ok(Some(HostValue::array(curves.into_iter().map(|(handle,transform)| {
                let evaluator=run.engine.value(handle).ok().and_then(ba_blend::rig::driver_curve);
                HostValue::array([wrap(run,RnaRef::Record(handle)),HostValue::from_json(&json!(transform)),
                    HostValue::from_json(&json!(evaluator))])
            }))))
        }
        "studio_clip_stabilization" => {
            let space=run.engine.value(h)?;
            if space.ty()!="SpaceClip"{return Ok(None);}
            let matrix=if space.int("flag")&1024!=0 && let Some(clip)=space.follow("clip"){
                let scene=run.engine.value(run.engine.active_scene()?)?;
                let frame=scene.int("r.cfra").saturating_sub(clip.int("start_frame")).saturating_add(1) as i32;
                ba_core::blend_bridge::motion_tracking::stabilization_matrix(clip,frame)
            }else{glam::Mat4::IDENTITY};
            Some(json!([matrix.to_cols_array()]))
        }
        "studio_clip_cursor" => {
            let space=run.engine.value(h)?;
            if space.ty()!="SpaceClip" {return Ok(None);}
            let visible=space.int("overlay.flag")&3==3 && (space.int("mode")==3 || space.int("around")==1);
            Some(if visible {json!(space.floats::<2>("cursor"))} else {Value::Null})
        }
        "studio_clip_lens" => {
            use ba_core::blend_bridge::motion_tracking::lens;
            let clip=run.engine.value(h)?;
            if clip.ty()!="MovieClip" {return Ok(None);}
            Some(lens(clip).filter(|l|l.focal>0.&&!l.image_size.contains(&0)).map_or(Value::Null,|l|{
                use ba_track::Distortion::*;
                let kind=match l.distortion{Polynomial=>0,Division=>1,Nuke=>2,Brown=>3};
                json!([[l.focal,l.aspect],l.principal,l.image_size,[kind],l.radial,l.tangential])
            }))
        }
        "studio_clip_aperture" => {
            let space=run.engine.value(h)?;
            if space.ty()!="SpaceClip" {return Ok(None);}
            let aspect=space.follow("clip").map_or([1.;2],|clip|[clip.float("aspx"),clip.float("aspy")]);
            Some(json!([[space.float("zoom")],[space.float("xof"),space.float("yof")],aspect]))
        }
        "studio_graph_errors" | "studio_graph_errors_selected"
        | "studio_graph_errors_hidden" | "studio_graph_errors_selected_hidden" => {
            if run.engine.value(h)?.ty() != "MovieClip" { return Ok(None); }
            Some(clip_graph_errors(run.engine,h,k.contains("selected"),k.ends_with("hidden"))?)
        }
        "studio_region_size" => {
            let region=run.engine.value(h)?;
            if region.ty()!="ARegion" {return Ok(None);}
            let dim=[("winx","winrct.xmin","winrct.xmax"),("winy","winrct.ymin","winrct.ymax")].map(|(n,a,b)|{
                let size=region.int(n);
                if size>0{size}else{(region.int(b)-region.int(a)+1).max(1)}
            });
            Some(json!([dim]))
        }
        "v2d.cur.xmin" | "v2d.cur.xmax" | "v2d.cur.ymin" | "v2d.cur.ymax"
        | "v2d.tot.xmin" | "v2d.tot.xmax" | "v2d.tot.ymin" | "v2d.tot.ymax"
        | "v2d.mask.xmin" | "v2d.mask.xmax" | "v2d.mask.ymin" | "v2d.mask.ymax"
        | "v2d.hor.xmin" | "v2d.hor.xmax" | "v2d.hor.ymin" | "v2d.hor.ymax"
        | "v2d.vert.xmin" | "v2d.vert.xmax" | "v2d.vert.ymin" | "v2d.vert.ymax"
        | "v2d.scroll" | "v2d.keepzoom" | "v2d.alpha_hor" | "v2d.alpha_vert" => {
            let region = run.engine.value(h)?;
            if region.ty()!="ARegion" { return Ok(None); }
            Some(if k.starts_with("v2d.cur.") || k.starts_with("v2d.tot.") {
                json!(region.float(k))
            } else { json!(region.int(k)) })
        }
        "studio_sequence_annotations" => {
            let space = run.engine.value(h)?;
            if space.ty() != "SpaceSeq" { return Ok(None); }
            let scene = run.engine.value(run.engine.active_scene()?)?;
            let number = scene.int("r.cfra");
            let mut strokes = Vec::new();
            if let Some(data) = space.follow("gpd") {
                for layer in data.list("layers").filter(|l| l.int("flag") & 1 == 0) {
                    let Some(frame) = layer.list("frames").take_while(|f| f.int("framenum") <= number).last() else { continue; };
                    let mut color: [f32; 4] = layer.floats("color");
                    color[3] *= layer.float("opacity");
                    for stroke in frame.list("strokes") {
                        let points: Vec<_> = stroke.array("points").take(stroke.int("totpoints").max(0) as usize)
                            .map(|p| [p.float("x"), p.float("y")]).collect();
                        if !points.is_empty() {
                            strokes.push(json!([stroke.int("flag"), stroke.int("thickness"), color, points]));
                        }
                    }
                }
            }
            Some(json!(strokes))
        }
        "studio_mask_splines" => {
            let mask=run.engine.value(h)?;
            if mask.ty()!="Mask" {return Ok(None);}
            let scene=run.engine.value(run.engine.active_scene()?)?;
            let frame=scene.int("r.cfra") as f32+scene.float("r.subframe");
            let mut splines=Vec::new();
            for layer in mask.list("masklayers").filter(|l|(l.int("visibility_flag")|l.int("restrictflag"))&1==0) {
                use ba_core::blend_bridge::mask_pose::MaskShape;
                let count=layer.list("splines").map(|s|s.int("tot_point").max(0) as usize).sum();
                let shape=MaskShape::evaluate(layer,frame,count);
                let mut base=0;
                for s in layer.list("splines") {
                    let count=s.int("tot_point").max(0) as usize;
                    let points=MaskShape::spline(shape.as_ref(),base,s,frame).into_iter().map(|(vertex,p)|{
                        let feather:Vec<_>=p.array("uw").take(p.int("tot_uw").max(0) as usize).map(|u|
                            json!([u.float("u"),u.float("w"),u.int("flag")&1!=0])).collect();
                        json!([vertex.handles,(["bezt.f1","bezt.f2","bezt.f3"].map(|f|p.int(f)&1!=0)),vertex.weight,feather])
                    }).collect::<Vec<_>>();
                    splines.push(json!([s.int("flag")&2!=0,points,s.int("weight_interp")==2]));
                    base+=count;
                }
            }
            Some(Value::Array(splines))
        }
        "shape_key_frames" => {
            let layer = run.engine.value(h)?;
            if layer.ty() != "MaskLayer" { return Ok(None); }
            Some(Value::Array(layer.list("splines_shapes").map(|shape|
                json!([shape.int("frame"), shape.int("flag") & 1 != 0])
            ).collect()))
        }
        "users" => return Ok(None),
        "name_full"
        | "is_embedded_data"
        | "is_library_indirect"
        | "is_missing"
        | "is_linked_packed"
        | "is_runtime_data"
        | "use_extra_user"
        | "tag"
        | "deep_hash" => run.engine.apidata_id_get(h, k)?,
        "render.file_extension" | "render.is_movie_format" | "render.has_multiple_engines"
            if run.engine.kind(h)? == Kind::Scene =>
        {
            Some(scene_field(
                run.engine.value(h)?,
                k.trim_start_matches("render."),
            ))
        }
        _ => None,
    };
    Ok(json.as_ref().map(HostValue::from_json))
}

pub(super) fn create_meta_element(
    run: &mut Run<'_>,
    owner: Handle,
    args: &[HostValue],
) -> Rna<Handle> {
    let ty = optional_text(args, 1).or_else(|| {
        args.get(1)
            .and_then(|v| v.get("type"))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    });
    run.engine
        .apidata_mball_element(owner, ty.as_deref().unwrap_or("BALL"))
}
pub(super) fn creates(k: Kind) -> bool {
    matches!(k, Kind::LightProbe | Kind::Brush)
}
pub(super) fn create(run: &mut Run<'_>, k: Kind, args: &[HostValue]) -> Rna<Handle> {
    let n = text(args, 1)?;
    let opt = args.get(2);
    let property = if k == Kind::Brush { "mode" } else { "type" };
    let mode = optional_text(args, 2).or_else(|| {
        opt.and_then(|v| v.get(property))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    });
    run.engine.transaction(|e| {
        let h = e.create(k, &n)?;
        if let Some(mode) = mode {
            if k == Kind::Brush {
                e.apidata_brush_mode(h, &mode)?;
            } else {
                e.set_json(h, "type", json!(mode))?;
            }
        }
        Ok(h)
    })
}

fn guarded_step(
    capability: Option<(&str, &str)>,
    f: impl FnOnce(&mut Run<'_>) -> Rna<HostValue>,
) -> Host {
    with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        if let Some((ty, name)) = capability
            && let Some(error) = run.policy.function_refusal(ty, name)
        {
            return Err(refused(run, error));
        }
        f(run).map_err(|error| thrown(&error))
    })
    .unwrap_or_else(|| Err(not_serving("bpy RNA")))
}

pub(super) fn graph_contains<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm_publish(cx, Some(super::super::host::Boundary::Document), |_, run| {
        let layer = run.refs.record(vm_number(&args, 0)?)?;
        let id = run.refs.record(vm_number(&args, 1)?)?;
        Ok(Val::bool(run.apidata_graphs.contains(run.engine, layer, id)?))
    })
}

pub(super) fn graph_enter<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm_publish(cx, Some(super::super::host::Boundary::Document), |_, run| {
        let layer = run.refs.record(vm_number(&args, 0)?)?;
        run.apidata_graphs.enter(layer, run.engine, run.touched)?;
        Ok(Val::undefined())
    })
}

pub(super) fn graph_leave<'a>(cx: &mut HostCtx<'a>, _: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    step_vm_publish(cx, Some(super::super::host::Boundary::Document), |_, run| {
        if let Some(touched) = run.apidata_graphs.leave(run.engine) {
            run.touched = touched;
        }
        Ok(Val::undefined())
    })
}

pub(super) fn call(args: Vec<HostValue>) -> Host {
    let op = text(&args, 0).map_err(|error| thrown(&error))?;
    let capability = file_capability(&op).or_else(|| {
        (op == "image_meta"
            && matches!(args.get(2), Some(HostValue::String(key)) if key == "frame_duration"))
        .then_some(("Image", "frame_duration"))
    }).or_else(|| {
        // Without a path the graph comes back as text.
        (op == "graph_debug_relations" && optional_text(&args, 2).is_some())
            .then_some(("Depsgraph", "debug_relations_graphviz"))
    });
    guarded_step(capability, |run| {
        if op.starts_with("pref_") { return super::preferences::dispatch(run,&op,&args); }
        if op.starts_with("project_") { return super::project::dispatch(run,&op,&args); }
        if op == "background" {
            return Ok(HostValue::Bool(run.background));
        }
        if op == "debug_value" {
            if args.len() == 1 {
                return Ok(HostValue::Number(f64::from(run.engine.screen_debug_value())));
            }
            if run.policy.confined() {
                return Err(ShimError::read_only("debug_value is not editable by a file program"));
            }
            let value = number(&args, 1)?;
            if value.fract() != 0.0 || value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
                return Err(ShimError::rna_type("debug_value expects an integer"));
            }
            run.engine.screen_set_debug_value(value as i32);
            run.touched = true;
            return Ok(HostValue::Undefined);
        }
        if op=="keyconfigs" {
            if run.policy.confined() { return Ok(HostValue::Undefined); }
            let keymap = crate::native_script_ops::ops::files_presets::keyconfig::read_for_rna(
                run.engine, &text(&args,1)?, run.background,
            )?;
            return Ok(HostValue::from_json(&keymap));
        }
        if op=="keyconfig_preference_metadata" {
            return Ok(HostValue::from_json(&crate::native_script_ops::ops::files_presets::keyconfig::preference_metadata(&text(&args,1)?)));
        }
        if op=="keyconfig_preference" {
            if run.policy.confined(){return Ok(HostValue::Undefined);}
            let name=text(&args,1)?;
            let key=text(&args,2)?;
            let set=match args.get(3) {
                None=>None,
                Some(HostValue::Bool(value))=>Some(Value::Bool(*value)),
                _=>Some(Value::String(text(&args,3)?)),
            };
            let editing=set.is_some();
            if editing&&run.policy.rollback{return Err(ShimError::read_only("key configuration preferences are not editable in this script"));}
            let value=crate::native_script_ops::ops::files_presets::keyconfig::preference(run.engine,&name,&key,set)?;
            run.touched|=editing;
            return Ok(HostValue::from_json(&value));
        }
        if matches!(op.as_str(), "local_view_get" | "local_view_set") {
            let object = run.refs.record(number(&args,1)?)?;
            let space = run.refs.record(number(&args,2)?)?;
            let set = (op == "local_view_set").then(|| boolean(&args,3));
            let value = run.engine.object_local_view(object, space, set)?;
            run.touched |= set.is_some();
            return Ok(HostValue::Bool(value));
        }
        if matches!(op.as_str(), "curve_mapping_evaluate" | "curve_mapping_reset_view") {
            let record = run.refs.record(number(&args,1)?)?;
            let field = optional_text(&args,2);
            if op == "curve_mapping_reset_view" {
                run.engine.reset_curve_mapping_view(record, field.as_deref())?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            let value = run.engine.evaluate_curve_mapping(record, field.as_deref(), integer(&args,3)? as usize, number(&args,4)? as f32)?;
            return Ok(HostValue::Number(f64::from(value)));
        }
        if op=="keyconfig_restore" {
            if run.policy.confined() || run.policy.rollback { return Err(ShimError::read_only("keymap editing is not available in this script")); }
            let item = match args.get(4) {
                None | Some(HostValue::Undefined | HostValue::Null) => None,
                _ => Some(integer(&args,4)?),
            };
            crate::native_script_ops::ops::files_presets::keyconfig::restore(
                run.engine,(&text(&args,1)?,&text(&args,2)?,&text(&args,3)?),item,
            )?;
            return Ok(HostValue::Undefined);
        }
        if op=="keyconfig_item_set" {
            if run.policy.confined() || run.policy.rollback { return Err(ShimError::read_only("keymap editing is not available in this script")); }
            let index = number(&args,4)?;
            if !index.is_finite() || index.fract()!=0.0 || index<0.0 || index>=usize::MAX as f64 {
                return Err(ShimError::value("invalid keymap item index"));
            }
            let value = crate::native_script_ops::ops::files_presets::keyconfig::edit_item(
                run.engine,(&text(&args,1)?,&text(&args,2)?,&text(&args,3)?),index as usize,&json_arg(&args,5)?,
                &text(&args,6)?,json_arg(&args,7)?,
            )?;
            return Ok(HostValue::from_json(&value));
        }
        match op.as_str() {
            "temp_start" => {
                let path = optional_text(&args, 1).unwrap_or_else(|| run.engine.file_path());
                return Ok(HostValue::Number(run.apidata_mains.start(&path)? as f64));
            }
            "temp_enter" => {
                run.apidata_mains
                    .enter(integer(&args, 1)? as usize, run.engine, &mut run.clean)?;
                return Ok(HostValue::Undefined);
            }
            "temp_leave" => {
                run.apidata_mains.leave(run.engine, &mut run.clean);
                return Ok(HostValue::Undefined);
            }
            "temp_close" => {
                run.apidata_mains.close(integer(&args, 1)? as usize)?;
                return Ok(HostValue::Undefined);
            }
            "all" => {
                let ids = run.engine.apidata_ids();
                return Ok(handles(run, ids));
            }
            "autopack" => {
                run.engine.apidata_set_autopack(boolean(&args, 1))?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "user_map" => {
                let rows = run.engine.apidata_user_graph()?;
                return Ok(HostValue::array(rows.into_iter().map(|(a, b)| {
                    HostValue::array([wrap_record(run, a), wrap_record(run, b)])
                })));
            }
            "batch_remove" => {
                let Some(HostValue::Array(refs)) = args.get(1) else {
                    return Err(ShimError::value("batch_remove expects IDs"));
                };
                let ids = refs
                    .iter()
                    .map(|r| record_of(run, r.as_ref()))
                    .collect::<Rna<HashSet<_>>>()?;
                run.engine.transaction(|e| {
                    let mut ids: Vec<_> = ids.into_iter().collect();
                    ids.sort_by_key(|&h| e.kind(h).ok() != Some(Kind::Object));
                    for h in ids {
                        if e.kind(h)? == Kind::Object {
                            e.remove_object_unlinking(h)?;
                        } else {
                            e.remove(h)?;
                        }
                    }
                    Ok(())
                })?;
                run.touched = true;
                return Ok(HostValue::Undefined);
            }
            "text_load" | "movieclip_load" | "sound_load" => return load(run, &op, &args),
            "file_generation" => return Ok(HostValue::Number(run.engine.file_generation() as f64)),
            "context_records" => {
                let list = match text(&args, 1)?.as_str() {
                    "screens" => Kind::Screen,
                    "workspaces" => Kind::WorkSpace,
                    "window_managers" => Kind::WindowManager,
                    _ => return Err(ShimError::value("unknown context record set")),
                };
                let v = run.engine.items(list);
                return Ok(handles(run, v));
            }
            _ => {}
        }
        let h = run.refs.record(number(&args, 1)?)?;
        let out = match op.as_str() {
            "studio_outliner_page" | "studio_outliner_row" | "studio_outliner_length" => {
                let scene=run.engine.active_scene()?;
                let view=run.engine.outliner_studio_page(h,scene,outliner_properties)?;
                match op.as_str() {
                    "studio_outliner_length"=>HostValue::Number(view.tree.rows.len() as f64),
                    "studio_outliner_row"=>{
                        let index=usize::try_from(integer(&args,2)?).map_err(|_|ShimError::range("outliner row"))?;
                        let row=view.tree.rows.get(index).map_or(HostValue::Null,|_|super::outliner_row_value(run,&view.tree,index,view.visible.binary_search(&index).is_ok()));
                        row
                    }
                    _=>{
                        let length=view.visible.len();
                        let start=usize::try_from(integer(&args,2)?).unwrap_or(0).min(length);
                        let end=usize::try_from(integer(&args,3)?).unwrap_or(start).clamp(start,length);
                        let rows=HostValue::array(view.visible[start..end].iter().map(|&index|super::outliner_row_value(run,&view.tree,index,true)));
                        if matches!(args.get(4),Some(HostValue::Bool(true))) {
                            let labels=HostValue::array(view.visible.iter().map(|&index|{
                                let row=&view.tree.rows[index];
                                let icon=row.depth()==0||row.kind()==30&&row.target.is_some_and(|id|id.old()==id.owner());
                                HostValue::array([HostValue::from(row.label.as_str()),HostValue::Number(row.depth() as f64),HostValue::Bool(icon)])
                            }));
                            HostValue::array([HostValue::Number(length as f64),rows,labels])
                        } else {
                            HostValue::array([HostValue::Number(length as f64),rows])
                        }
                    }
                }
            }
            "studio_clip_pixels" => {
                use base64::{Engine,engine::general_purpose::STANDARD};
                if run.policy.confined(){return Err(ShimError::unsupported("file access denied in confined script"));}
                let frame=i32::try_from(integer(&args,2)?).map_err(|_|ShimError::range("clip frame"))?;
                let limit=[integer(&args,3)?,integer(&args,4)?].map(|x|x.max(1) as usize);
                let clip=run.engine.ptr(h,"clip")?.ok_or_else(||ShimError::missing("no clip in the editor"))?;
                let record=run.engine.value(clip)?;
                let pixels=super::super::clip_preview_frame(run.engine,h,frame)?;
                let input=Some((record.string("colorspace_settings.name"),
                    run.engine.apidata_movieclip_filepath(clip)?, pixels.depth>32));
                let source=run.engine.ocio_image_color_transform(input,true)?;
                let display=source.is_some().then(||image_scope_display(run)).transpose()?;
                let (w,h)=(pixels.width as usize,pixels.height as usize);
                // Preserve the viewport raster unless the encoded payload would exceed RPC framing.
                let max_pixels=(ba_protocol::framing::MAX_FRAME_BYTES-4096)/16*3;
                let scale=(limit[0] as f64/w as f64).min(limit[1] as f64/h as f64)
                    .min((max_pixels as f64/(w as f64*h as f64)).sqrt()).min(1.);
                let [width,height]=[w,h].map(|n|(n as f64*scale).round().max(1.) as usize);
                let mut bytes=Vec::with_capacity(width*height*4);
                for y in (0..height).rev() {
                    for x in 0..width {
                        let i=(y*h/height*w+x*w/width)*4;
                        let mut rgba:[f32;4]=pixels.rgba[i..i+4].try_into().expect("RGBA pixel");
                        if let (Some(source),Some(display))=(&source,&display) {
                            let rgb=source.apply([rgba[0],rgba[1],rgba[2]]);
                            rgba[..3].copy_from_slice(&display.apply(rgb));
                        }
                        bytes.extend(rgba.map(|v|(v.clamp(0.,1.)*255.).round() as u8));
                    }
                }
                HostValue::from_json(&json!([width,height,STANDARD.encode(bytes)]))
            }
            "studio_animation_shift" => {
                let delta=i32::try_from(integer(&args,2)?).map_err(|_|ShimError::range("animation frame offset"))?;
                super::super::ops::studio_animation_shift(run.engine,h,delta)?;
                run.touched|=delta!=0;
                HostValue::Undefined
            }
            "studio_animation_expand" => {
                let index=usize::try_from(integer(&args,2)?).map_err(|_|ShimError::range("animation channel row"))?;
                super::super::ops::studio_animation_expand(run.engine,h,index,boolean(&args,3))?;
                run.touched=true;
                HostValue::Undefined
            }
            "view2d_to_view" | "view2d_to_region" => {
                let position = [number(&args, 2)? as f32, number(&args, 3)? as f32];
                if op == "view2d_to_view" {
                    HostValue::array(run.engine.screen_view2d_region_to_view(h, position)?
                        .into_iter().map(|n| HostValue::Number(f64::from(n))))
                } else {
                    HostValue::array(run.engine.screen_view2d_view_to_region(h, position, boolean(&args, 4))?
                        .into_iter().map(|n| HostValue::Number(f64::from(n))))
                }
            }
            "view2d_bounds" => HostValue::from_json(&run.engine.screen_view2d_bounds(h, &text(&args, 2)?)?),
            "node_editor_view_bounds" => {
                let set = if args.len()>=6 {
                    Some([number(&args,2)? as f32,number(&args,3)? as f32,
                        number(&args,4)? as f32,number(&args,5)? as f32])
                } else { None };
                let size=if args.len()==8 {
                    Some([number(&args,6)?.round().clamp(1., i32::MAX as f64) as i32,
                          number(&args,7)?.round().clamp(1., i32::MAX as f64) as i32])
                } else {None};
                HostValue::from_json(&json!(run.engine.screen_node_view_bounds(h,set,size)?))
            }
            "image_editor_brush_assets" => HostValue::array(
                crate::native_script_ops::ops::sculpt_paint::image_brush_assets()?.iter().map(|brush| {
                    let image=brush.preview.as_ref().map_or(HostValue::Null,|([w,h],rgba)|HostValue::array([
                        HostValue::Number(*w as f64),HostValue::Number(*h as f64),HostValue::String(rgba.as_str().into()),
                    ]));
                    HostValue::array([HostValue::String(brush.name.into()),HostValue::String(brush.category.into()),
                        HostValue::String(brush.path.as_str().into()),image])
                })),
            "image_editor_view_transform" => {
                if args.len()==9 {
                    let zoom=number(&args,2)? as f32;
                    let offset=[number(&args,3)? as f32,number(&args,4)? as f32];
                    let dimensions=[number(&args,5)? as f32,number(&args,6)? as f32];
                    let size=[number(&args,7)?.round() as i64,number(&args,8)?.round() as i64];
                    run.engine.image_editor_set_canvas_view(h,zoom,offset,dimensions,size)?;
                }
                HostValue::array(run.engine.image_editor_view_transform(h)?.into_iter().map(|v|HostValue::Number(f64::from(v))))
            }
            "image_editor_scopes" => image_editor_scopes(run, h)?,
            "image_editor_display" => image_editor_display(run,h,&args)?,
            "image_editor_sample_line" => image_editor_line(run,h,&args)?,
            "node_editor_geometry_viewer" => {
                if run.policy.confined() {
                    return Err(ShimError::unsupported("Viewer evaluation requires a caller-authorized session"));
                }
                let start = usize::try_from(integer(&args, 2)?).map_err(|_| ShimError::range("negative Viewer row"))?;
                let count = usize::try_from(integer(&args, 3)?).map_err(|_| ShimError::range("negative Viewer row count"))?;
                HostValue::from_json(&run.engine.editor_geometry_viewer(h, start, count)?)
            }
            "node_editor_viewer_image" => {
                if run.policy.confined() {
                    return Err(ShimError::unsupported("compositor evaluation requires a caller-authorized session"));
                }
                let tree = run.engine.ptr(h, "edit_tree")?.ok_or_else(|| ShimError::missing("node editor has no edit tree"))?;
                if run.engine.value(tree)?.string("idname") != "CompositorNodeTree" {
                    return Err(ShimError::rna_type("expected a compositor node editor"));
                }
                let (image, created) = run.engine.image_editor_compositor_viewer()?;
                run.touched |= created;
                if run.engine.editor_viewer_pixels(tree).is_none() {
                    let result = crate::handlers::render::render_node_editor_viewer(run.engine, tree)
                        .map_err(|error| ShimError::value(error.message))?;
                    let Some(result) = result else { return Ok(HostValue::Null); };
                    run.engine.editor_set_viewer_pixels(tree, result);
                }
                wrap_record(run, image)
            }
            "node_ensure_panel_state" => {
                let id=i32::try_from(integer(&args,2)?).map_err(|_|ShimError::range("node panel identifier"))?;
                run.engine.editor_ensure_node_panel_state(h,id,boolean(&args,3))?;
                run.touched=true;
                HostValue::Null
            }
            "node_editor_zones" => HostValue::from_json(&run.engine.editor_node_zones(run.refs.record(number(&args,2)?)?)?),
            "node_editor_wire_styles" => HostValue::from_json(&run.engine.editor_node_wire_styles(run.refs.record(number(&args,2)?)?)?),
            "node_editor_preview" => {
                use base64::Engine as _;
                if run.policy.confined() {
                    return Err(ShimError::unsupported("node previews require a caller-authorized session"));
                }
                let tree=run.engine.ptr(h,"edit_tree")?.ok_or_else(||ShimError::missing("node editor has no edit tree"))?;
                let node=run.refs.record(number(&args,2)?)?;
                let side=integer(&args,3)?.clamp(16,128) as u32;
                if run.engine.value(tree)?.string("idname")=="ShaderNodeTree" {
                    let Some(image)=crate::handlers::render::node_preview::shader(run.engine,tree,node,side)?
                        else{return Ok(HostValue::Null);};
                    return Ok(HostValue::from_json(&json!({"width":image.width,"height":image.height,
                        "rgba":base64::engine::general_purpose::STANDARD.encode(image.rgba)})));
                }
                let preview=crate::handlers::render::render_node_editor_preview(run.engine,tree,node,side)
                    .map_err(|error|ShimError::value(error.message))?;
                let Some((width,height,pixels))=preview else{return Ok(HostValue::Null);};
                let (display,_) = crate::handlers::render::scene_display_view(run.engine)?;
                let bytes=pixels.into_iter().flat_map(|mut p|{
                    display.apply_rgba(&mut p,true);
                    p.map(|c|(c.clamp(0.,1.)*255.).round() as u8)
                }).collect::<Vec<_>>();
                HostValue::from_json(&json!({"width":width,"height":height,
                    "rgba":base64::engine::general_purpose::STANDARD.encode(bytes)}))
            }
            "node_execution_time" => run.engine.editor_node_execution(h)?
                .map_or(HostValue::Null, |execution| HostValue::Number(execution.elapsed.as_secs_f64())),
            "node_warnings" => HostValue::array(run.engine.editor_node_execution(h)?.into_iter()
                .flat_map(|execution| execution.warnings.iter())
                .map(|message| HostValue::object([("message", HostValue::String(message.as_str().into()))]))),
            "nodes_modifier_input_used" | "nodes_modifier_input_visible" => {
                let (used, visible) = run.engine.geometry_modifier_input_usage(h, &text(&args, 2)?)?;
                HostValue::Bool(if op == "nodes_modifier_input_used" { used } else { visible })
            }
            "nodes_modifier_warnings" => HostValue::array(run.engine.editor_nodes_modifier_warnings(h)?
                .into_iter().map(|message| HostValue::object([
                    ("message", HostValue::from(message)), ("type", HostValue::from("ERROR")),
                ]))),
            "multires_filepath" => {
                if args.len() > 2 {
                    let generation = run.engine.doc_generation();
                    run.engine.set_multires_modifier_filepath(h, &text(&args, 2)?)?;
                    run.touched |= run.engine.doc_generation() != generation;
                    HostValue::Undefined
                } else {
                    HostValue::from(run.engine.multires_modifier_filepath(h)?)
                }
            }
            "multires_is_external" => HostValue::Bool(run.engine.multires_modifier_is_external(h)?),
            "node_is_active_viewer" => HostValue::Bool(run.engine.editor_node_is_active_viewer(h)?),
            "node_paired_output" => pointer(run, run.engine.geometry_paired_output(h)?),
            "space_project_section" => {
                let section = args.get(2).map(|_| text(&args, 2)).transpose()?;
                let before = run.engine.doc_generation();
                let value = run.engine.screen_project_section(h, section.as_deref())?;
                run.touched |= run.engine.doc_generation() != before;
                HostValue::from(value)
            }
            "node_editor_cursor" => {
                let set = if args.len() > 2 {
                    Some([number(&args, 2)? as f32, number(&args, 3)? as f32])
                } else {
                    None
                };
                let value = run.engine.screen_node_cursor(h, set)?;
                run.touched |= set.is_some();
                HostValue::from_json(&json!(value))
            }
            "node_editor_cursor_from_region" => {
                let region = match args.get(4) {
                    None | Some(HostValue::Null | HostValue::Undefined) => run.engine.screen_space_window_region(h)?
                        .ok_or_else(|| ShimError::missing("node editor window region"))?,
                    _ => run.refs.record(number(&args, 4)?)?,
                };
                let xy = [integer(&args, 2)? as f32, integer(&args, 3)? as f32];
                let value = run.engine.screen_view2d_region_to_view(region, xy)?;
                run.engine.screen_node_cursor(h, Some(value))?;
                run.touched = true;
                HostValue::Undefined
            }
            "node_editor_path_start" => {
                let tree = match args.get(2) {
                    None | Some(HostValue::Null | HostValue::Undefined) => None,
                    _ => Some(run.refs.record(number(&args, 2)?)?),
                };
                run.engine.screen_node_tree_path_start(h, tree)?;
                run.touched = true;
                HostValue::Undefined
            }
            "node_editor_path_append" => {
                let tree = run.refs.record(number(&args, 2)?)?;
                let node = run.refs.record(number(&args, 3)?)?;
                let current = run.engine.ptr(h, "edit_tree")?.ok_or_else(|| ShimError::missing("node editor edit tree"))?;
                if node.owner() != current.owner() || run.engine.ptr(node, "node_tree")? != Some(tree) {
                    return Err(ShimError::value("node is not an instance of that group in the edit tree"));
                }
                let region = run.engine.screen_space_window_region(h)?;
                run.engine.editor_node_path_push(h, region, current, node)?;
                run.touched = true;
                HostValue::Undefined
            }
            "node_editor_path_pop" => {
                let count = run.engine.value(h)?.list("treepath").count();
                if count >= 2 {
                    let region = run.engine.screen_space_window_region(h)?;
                    run.touched |= run.engine.editor_node_path_pop(h, region, count - 2)?;
                }
                HostValue::Undefined
            }
            "profile_point_add" => {
                let x = number(&args, 2)?.clamp(-(f32::MAX as f64), f32::MAX as f64) as f32;
                let y = number(&args, 3)?.clamp(-(f32::MAX as f64), f32::MAX as f64) as f32;
                if x.is_nan() || y.is_nan() {
                    return Err(ShimError::value("expected finite coordinates"));
                }
                let point = run.engine.curve_profile_add_point(h, x, y)?;
                run.touched |= point.is_some();
                pointer(run, point)
            }
            "profile_point_remove" => {
                let item = record_of(run, args.get(2))?;
                run.engine.curve_profile_remove_point(h, item)?;
                run.touched = true;
                HostValue::Undefined
            }
            "profile_initialize" | "profile_update" => {
                let segments = (op == "profile_initialize").then(|| integer(&args, 2)).transpose()?;
                let update = op == "profile_update";
                run.engine.curve_profile_update(h, segments, None, update, update)?;
                run.touched = true;
                HostValue::Undefined
            }
            "profile_evaluate" => {
                let portion = number(&args, 2)?;
                if portion.is_nan() {
                    return Err(ShimError::value("expected a finite length portion"));
                }
                HostValue::from_json(&json!(run.engine.curve_profile_evaluate(h, portion as f32)?))
            }
            "profile_segments" => HostValue::from_json(&run.engine.curve_profile_segments(h)?),
            "profile_reset_view" => {
                run.engine.curve_profile_reset_view(h)?;
                run.touched = true;
                HostValue::Undefined
            }
            "idflags" => {
                let prop = text(&args, 2)?;
                if args.len() > 3 {
                    run.engine.apidata_id_tag(h, &prop, boolean(&args, 3))?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    run.engine
                        .apidata_id_get(h, &prop)?
                        .as_ref()
                        .map_or(HostValue::Undefined, HostValue::from_json)
                }
            }
            "preview" | "preview_ensure" => {
                let result = run.engine.apidata_preview(h, op == "preview_ensure")?;
                run.touched |= op == "preview_ensure" && result.is_some();
                pointer(run, result)
            }
            "asset_generate_preview" => {
                let v = run.engine.value(h)?;
                match v.ty() {
                    "Image" => {
                        let pixels = render::image_pixels_for_run(run, h)?;
                        run.engine.apidata_generate_image_preview(h, &pixels)?;
                        run.touched = true;
                    }
                    "Tex" => {
                        texture_preview(run, h)?;
                        run.touched = true;
                    }
                    "Material" | "World" | "Light" | "bAction" | "Collection" | "Object"
                    | "Scene" => {
                        run.warnings.push(format!(
                            "{}: automatic {} asset preview is not evaluated",
                            v.id_name(),
                            v.ty()
                        ));
                    }
                    _ => {}
                }
                HostValue::Undefined
            }
            "id_pointer" => {
                let value = run.engine.apidata_id_pointer(h, &text(&args, 2)?)?;
                pointer(run, value)
            }
            "id_type" => {
                let v = run.engine.value(h)?;
                HostValue::from(if v.ty() == "ID" {
                    v.string("name").get(..2).unwrap_or("")
                } else {
                    run.engine.kind(h)?.code()
                })
            }
            "rename" => {
                run.touched = true;
                HostValue::from(run.engine.apidata_rename(
                    h,
                    &text(&args, 2)?,
                    optional_text(&args, 3).as_deref().unwrap_or("NEVER"),
                )?)
            }
            "user_clear" => {
                run.engine.apidata_user_clear(h)?;
                run.touched = true;
                HostValue::Undefined
            }
            "user_remap" => {
                let target = record_of(run, args.get(2))?;
                run.engine.apidata_user_remap(h, target)?;
                run.touched = true;
                HostValue::Undefined
            }
            "user_of_id" => {
                let target = record_of(run, args.get(2))?;
                HostValue::Number(
                    run.engine
                        .apidata_user_graph()?
                        .into_iter()
                        .filter(|&(s, t)| s == h && t == target)
                        .count() as f64,
                )
            }
            "animation_data_clear" => {
                run.engine.apidata_animation_clear(h)?;
                run.touched = true;
                HostValue::Undefined
            }
            "inline_shader_nodes" => {
                let (engine, tree) = run.engine.apidata_inline_shader(h)?;
                let temp = run.apidata_mains.insert(engine);
                HostValue::array([HostValue::Number(temp as f64), wrap_record(run, tree)])
            }
            "update_tag" => {
                let kind = run.engine.kind(h)?;
                let refresh = json_arg(&args, 2)?;
                let flags = refresh.as_array();
                if flags.is_some_and(|a| {
                    a.iter().any(|v| match v.as_str() {
                        Some("TIME") => kind == Kind::Other,
                        Some("OBJECT" | "DATA") => kind != Kind::Object,
                        _ => true,
                    })
                }) {
                    return Err(ShimError::value(
                        "ID is not compatible with the specified 'refresh' options",
                    ));
                }
                let bits = flags.into_iter().flatten().fold(0, |bits, flag| {
                    bits | match flag.as_str() {
                        Some("OBJECT") => 1,
                        Some("DATA") => 2,
                        _ => 0,
                    }
                });
                let bits = if bits == 0 && flags.is_none_or(Vec::is_empty) {
                    match kind {
                        Kind::Object => 3,
                        Kind::Material
                        | Kind::World
                        | Kind::Texture
                        | Kind::Image
                        | Kind::ShaderNodeTree => 4,
                        Kind::Mesh
                        | Kind::Curve
                        | Kind::Curves
                        | Kind::Lattice
                        | Kind::MetaBall
                        | Kind::PointCloud => 2,
                        _ => 0,
                    }
                } else {
                    bits
                };
                *run.apidata_graphs.tags.entry(h).or_default() |= bits;
                HostValue::Undefined
            }
            "text_pos" => {
                let mut p = run.engine.apidata_text_positions(h)?;
                if args.len() > 2 {
                    let index = integer(&args, 2)?.clamp(0, 3) as usize;
                    let val = integer(&args, 3)?;
                    p[index / 2][index % 2] = val;
                    if index % 2 == 0 {
                        if val < 0 {
                            p[index / 2][0] = i64::MAX;
                        }
                        p[index / 2][1] = 0;
                    }
                    run.engine.apidata_text_cursor(h, p[0], p[1], false)?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    HostValue::from_json(&json!(p))
                }
            }
            "text_select" => {
                let p = [integer(&args, 2)?, integer(&args, 3)?];
                let q = [integer(&args, 4)?, integer(&args, 5)?];
                run.engine.apidata_text_cursor(h, p, q, true)?;
                run.touched = true;
                HostValue::Undefined
            }
            "text_body" => {
                let body = optional_text(&args, 2);
                if body.is_some() {
                    run.touched = true;
                }
                HostValue::from(run.engine.apidata_text_line(h, body.as_deref())?)
            }
            "text_write" => {
                run.engine
                    .apidata_text_region(h, None, Some(&text(&args, 2)?), true)?;
                run.touched = true;
                HostValue::Undefined
            }
            "text_region" => {
                let range = json_arg(&args, 2)?;
                let range = if range.is_null() {
                    None
                } else {
                    Some(serde_json::from_value(range).map_err(|_| {
                        ShimError::value("expected [[line, column], [line, column]]")
                    })?)
                };
                let body = optional_text(&args, 3);
                let v = run
                    .engine
                    .apidata_text_region(h, range, body.as_deref(), false)?;
                run.touched |= body.is_some() || range.is_some();
                if body.is_some() {
                    HostValue::Undefined
                } else {
                    HostValue::from(v)
                }
            }
            "text_modified" => {
                let path = run.engine.text_filepath(h)?;
                if path.is_empty() {
                    HostValue::Bool(false)
                } else {
                    let readable = resolve_caller_media_path(run, &path, "Text.is_modified");
                    let body = run.engine.text_string(h)?;
                    let changed = match readable {
                        Ok(p) => read_bounded(&p)?.as_slice() != body.as_bytes(),
                        Err(_) => true,
                    };
                    HostValue::Bool(changed)
                }
            }
            "lattice_dims" => {
                let mut dims = run.engine.apidata_lattice_dims(h)?;
                if args.len() > 2 {
                    dims[integer(&args, 2)?.clamp(0, 2) as usize] =
                        integer(&args, 3)?.clamp(1, 64) as usize;
                    run.engine.apidata_lattice_resize(h, dims)?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    HostValue::from_json(&json!(dims))
                }
            }
            "lattice_point" => {
                let value = if args.len() > 4 {
                    run.touched = true;
                    Some(json_arg(&args, 4)?)
                } else {
                    None
                };
                HostValue::from_json(&run.engine.apidata_lattice_point(
                    h,
                    integer(&args, 2)?.max(0) as usize,
                    &text(&args, 3)?,
                    value,
                )?)
            }
            "mball_element" => {
                let el = run.engine.apidata_mball_element(
                    h,
                    optional_text(&args, 2).as_deref().unwrap_or("BALL"),
                )?;
                run.touched = true;
                wrap_record(run, el)
            }
            "meta_vector" => HostValue::from_json(&run.engine.apidata_meta_vector(
                h,
                &text(&args, 2)?,
                if args.len() > 3 {
                    run.touched = true;
                    Some(json_arg(&args, 3)?)
                } else {
                    None
                },
            )?),
            "layer_has_objects" | "layer_has_selected" => {
                let layer = if args.len() > 2 {
                    record_of(run, args.get(2))?
                } else {
                    run.engine.view_layer()?
                };
                HostValue::Bool(run.engine.apidata_layer_visibility(
                    h,
                    layer,
                    op == "layer_has_selected",
                )?)
            }
            "layer_visible" => HostValue::Bool(run.engine.apidata_layer_visible(h)?),
            "layer_collection" => {
                let lc = run.engine.apidata_layer_collection(h)?;
                pointer(run, lc)
            }
            "workspace_tool" => {
                let state = super::super::ops::workspace_tool_state(run.engine, h, number(&args, 2)? as i64, number(&args, 3)? as i64)?;
                HostValue::from_json(&state)
            }
            "frame_current" => {
                let set = if args.len() > 3 {
                    run.touched = true;
                    Some(number(&args, 3)?)
                } else {
                    None
                };
                if let Some(value)=set && h==run.engine.active_scene()? {
                    let previous=run.engine.frame();
                    let value=(value as f32).clamp(0.,1_048_574.);
                    let frame=value as i32;
                    run.engine.frame_set_subframe(frame,value-frame as f32)?;
                    super::super::ops::replay_at_frame(run,previous);
                    HostValue::Number(value.into())
                } else {
                    HostValue::Number(run.engine.apidata_frame(h,set,boolean(&args,2))?)
                }
            }
            "frame_path" => HostValue::from(frame_path(run.engine, h, &json_arg(&args, 2)?)?),
            "statistics" => HostValue::from(statistics(run, h, record_of(run, args.get(2))?)?),
            "refresh_passes" => {
                run.engine.refresh_compositor_render_layers()?;
                forward_evaluation_warnings(run);
                HostValue::Undefined
            }
            "swap_link" => {
                run.engine
                    .apidata_swap_link_ids(h, record_of(run, args.get(2))?)?;
                run.touched = true;
                HostValue::Undefined
            }
            "socket_owner" => {
                let owner = run.engine.apidata_node_for_socket(h)?;
                pointer(run, owner)
            }
            "curve_mapping_property" => {
                let property = text(&args, 2)?;
                let field = embedded_curve_field(&args, 3)?;
                let set = args.get(4).map(to_json).transpose()?;
                let value = run.engine.curve_mapping_property(h, field, &property, set.as_ref())?;
                run.touched |= set.is_some();
                HostValue::from_json(&value)
            }
            "preview_field" => {
                let field = text(&args, 2)?;
                if args.len() > 3 {
                    run.engine
                        .apidata_set_preview_field(h, &field, json_arg(&args, 3)?)?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    HostValue::from_json(&run.engine.apidata_preview_field(h, &field)?)
                }
            }
            "system_properties" => {
                let optional = |i| match args.get(i) {
                    None | Some(HostValue::Null | HostValue::Undefined) => Ok(None),
                    Some(_) => text(&args, i).map(Some),
                };
                let path = optional(2)?;
                let child = optional(3)?;
                let (value, created) = run.engine.apidata_system_props(
                    h, path.as_deref(), child.as_deref(), boolean(&args, 4)
                )?;
                run.touched |= created;
                HostValue::from_json(&value)
            }
            "file_paths" => HostValue::from_json(&json!(run.engine.apidata_file_paths(
                h,
                boolean(&args, 2),
                boolean(&args, 3),
                boolean(&args, 4)
            )?)),
            "file_path_change" => {
                run.engine
                    .apidata_change_path(h, &text(&args, 2)?, &text(&args, 3)?)?;
                run.touched = true;
                HostValue::Undefined
            }
            "geometry_attribute_new" => {
                let name = text(&args, 2)?;
                let ty = text(&args, 3)?;
                let domain = text(&args, 4)?;
                let ty = GEOMETRY_ATTRIBUTE_TYPES.iter().position(|item| *item == ty)
                    .ok_or_else(|| ShimError::rna_type("unknown geometry attribute type"))? as i16;
                let domain = match domain.as_str() {
                    "POINT" => 0,
                    "CURVE" => 4,
                    "LAYER" => 6,
                    _ => return Err(ShimError::rna_type("invalid geometry attribute domain")),
                };
                let owner = run.engine.value(h)?;
                let geometry = if owner.ty() == "Curves" {
                    owner.field("geometry").ok_or_else(|| ShimError::invalid("missing Curves geometry"))?
                } else { owner };
                let taken = geometry.array("attribute_storage.dna_attributes")
                    .take(geometry.int("attribute_storage.dna_attributes_num").max(0) as usize)
                    .map(|row| row.string("name").to_owned()).collect::<Vec<_>>();
                let name = super::mesh_edit::unique_attribute_name(&taken, &name);
                run.engine.point_geometry_attribute_new(h, &name, domain, ty)?;
                run.touched = true;
                HostValue::from(name)
            }
            "geometry_attribute_remove" => {
                run.engine.rna_id_geometry_attribute_remove(h, &text(&args, 2)?)?;
                run.touched = true;
                HostValue::Undefined
            }
            "geometry_attribute_io" => {
                let name = text(&args, 2)?;
                let index = if matches!(args.get(3), None | Some(HostValue::Null | HostValue::Undefined)) {
                    None
                } else {
                    Some(usize::try_from(integer(&args, 3)?).map_err(|_| ShimError::range("geometry attribute index"))?)
                };
                let srgb = boolean(&args, 4);
                let (attr, len) = run.engine.rna_geometry_attribute(h, &name)?;
                if index.is_some_and(|i| i >= len) { return Err(ShimError::range("geometry attribute index")); }
                let ty = attr.int("data_type") as i16;
                if index.is_none() && ty == ba_blend::mesh::ATTR_STRING {
                    return Err(ShimError::invalid("Only boolean, int, float, and enum properties supported"));
                }
                if let Some(arg) = args.get(5) {
                    let bytes = encode_geometry_attribute(ty, attr.header().endian, arg, index.map_or(len, |_| 1), srgb)?;
                    run.engine.rna_geometry_attribute_write(h, &name, index, bytes)?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    geometry_attribute_read(attr, ty, index, len, srgb)?
                }
            }
            "geometry_attributes" => {
                let v = run.engine.value(h)?;
                let (geometry, points, curves) = match v.ty() {
                    "PointCloud" => (v, v.int("totpoint"), 0),
                    // Grease Pencil data itself only has layer attributes.
                    "GreasePencil" => (v, 0, 0),
                    "Curves" => (v.field("geometry").ok_or_else(|| ShimError::invalid("missing Curves geometry"))?,
                        run.engine.curves_point_count(h)? as i64, run.engine.curves_curve_count(h)? as i64),
                    _ => return Err(ShimError::value("expected a PointCloud, Curves or GreasePencil")),
                };
                let layers = if v.ty() == "GreasePencil" { run.engine.gp_nodes(h, None, ba_blend::grease_pencil::LAYER)?.len() as i64 } else { 0 };
                let count = geometry.int("attribute_storage.dna_attributes_num").max(0) as usize;
                let rows = geometry.array("attribute_storage.dna_attributes").take(count).filter_map(|a| {
                    let (domain, len) = match a.int("domain") { 0 => ("POINT", points), 4 => ("CURVE", curves), 6 => ("LAYER", layers), _ => return None };
                    let ty = GEOMETRY_ATTRIBUTE_TYPES.get(a.int("data_type") as usize)?;
                    Some((a.string("name"), domain, *ty, len))
                }).collect::<Vec<_>>();
                HostValue::from_json(&json!(rows))
            }
            "pointcloud_point_count" => {
                let v = run.engine.value(h)?;
                if v.ty() != "PointCloud" {
                    return Err(ShimError::rna_type("expected a PointCloud"));
                }
                HostValue::Number(v.int("totpoint").max(0) as f64)
            }
            "pointcloud_point_radius" => {
                let index = usize::try_from(integer(&args, 2)?)
                    .map_err(|_| ShimError::range("PointCloud point index"))?;
                let value = args.get(3).map(|_| number(&args, 3)
                    .map(|v| v.clamp(0., f64::from(f32::MAX)) as f32)).transpose()?;
                let radius = run.engine.pointcloud_radius(h, index, value)?;
                run.touched |= value.is_some();
                HostValue::Number(f64::from(radius))
            }
            "graph_present" => HostValue::Bool(
                run.engine.view_layer().is_ok_and(|active| active == h)
                    || run.apidata_graphs.snapshots.contains_key(&h),
            ),
            "graph_ids" => {
                let members = run.apidata_graphs.members(run.engine, h)?;
                run.refs.reserve_records(members.ordered.len());
                HostValue::array(members.ordered.iter().map(|&id| {
                    HostValue::Number(run.refs.intern(RnaRef::Record(id)))
                }))
            }
            "graph_copy_id" => {
                let layer = record_of(run, args.get(2))?;
                let graph = run.apidata_graphs.copies.get(&layer)
                    .ok_or_else(|| ShimError::missing("evaluated ID has no live dependency graph"))?;
                let cloned = run.engine.copy_evaluated_id(h, &graph.engine)?;
                run.touched = true;
                wrap_record(run, cloned)
            }
            "graph_instances" => graph_instances(run, h)?,
            "graph_updates" => graph_updates(run, h)?,
            "graph_id_type_updated" => {
                let code = text(&args, 2)?;
                HostValue::Bool(graph_update_handles(run, h)?.iter().any(|(id, _, _, _)| {
                    run.engine.kind(*id).is_ok_and(|id_kind| id_kind.code() == code)
                }))
            }
            "graph_debug_tag_update" => {
                run.apidata_graphs.relations_dirty.insert(h);
                HostValue::Undefined
            }
            "graph_debug_stats" | "graph_debug_relations" => {
                let graph = run.apidata_graphs.members(run.engine, h)?;
                let masks = graph.operation_masks();
                let mut edges = Vec::new();
                for &(source, target, accepts, produces) in &graph.relations {
                    for (from, _) in STAGE_NAMES {
                        if accepts & masks[source] & from == 0 { continue; }
                        for (to, _) in STAGE_NAMES {
                            if produces & to != 0 {
                                edges.push((source, from, target, to));
                            }
                        }
                    }
                }
                for (index, &mask) in masks.iter().enumerate() {
                    for (stage, _) in STAGE_NAMES {
                        if stage != SYNC && mask & stage != 0 {
                            edges.push((index, SYNC, index, stage));
                        }
                    }
                }
                edges.sort_unstable();
                edges.dedup();
                if op == "graph_debug_stats" {
                    let operations: u32 = masks.iter().map(|mask| mask.count_ones()).sum();
                    HostValue::String(format!("Approx {operations} Operations, {} Relations, {} Outer Nodes",
                        edges.len(), graph.ordered.len()).into())
                } else {
                    use std::fmt::Write;
                    let mut dot = String::from("digraph \"Depsgraph\" {\n  rankdir=LR;\n");
                    for (i, id) in graph.ordered.iter().enumerate() {
                        if let Ok(record) = run.engine.value(*id) {
                            let name = quote_graph_label(record.id_name());
                            let _ = writeln!(dot, "  subgraph cluster_{i} {{\n    label=\"{} {name}\";", record.ty());
                            for (bit, stage) in STAGE_NAMES {
                                if masks[i] & bit != 0 {
                                    let _ = writeln!(dot, "    n{i}_{bit} [label=\"{stage}\",shape=box];");
                                }
                            }
                            dot.push_str("  }\n");
                        }
                    }
                    for (source, source_stage, target, target_stage) in edges {
                        let _ = writeln!(dot, "  n{source}_{source_stage} -> n{target}_{target_stage};");
                    }
                    dot.push_str("}\n");
                    if let Some(path) = optional_text(&args, 2) {
                        write_graph_debug(run, &path, dot.as_bytes().to_vec())?;
                    }
                    HostValue::String(dot.into())
                }
            }
            "graph_debug_gnuplot" => {
                let path = text(&args, 2)?;
                let output = text(&args, 3)?;
                if output.is_empty() || output.trim_start().starts_with('|') || output.contains('`')
                    || output.chars().any(char::is_control)
                {
                    return Err(ShimError::value("invalid gnuplot output path"));
                }
                let mut script = format!(
                    "set terminal pngcairo size 1200,600\nset output \"{}\"\nset title \"Timing Statistics\"\nset ylabel \"Seconds\"\nset style data histograms\nset xtics rotate by -45\n",
                    quote_graph_label(&output),
                );
                use std::fmt::Write;
                let mut measurements = run.apidata_graphs.timings.get(&h).into_iter().flat_map(|timing| [
                    ("Evaluate snapshot", timing.evaluate),
                    ("Synchronize evaluated IDs", timing.synchronize),
                    ("Refresh compositor sockets", timing.compositor_sockets),
                ].into_iter().filter(|(_, elapsed)| !elapsed.is_zero()).map(|(name, elapsed)| (name.to_owned(), elapsed)))
                    .chain(run.engine.editor_node_timings());
                if let Some((name, elapsed)) = measurements.next() {
                    script.push_str("plot '-' using 2:xtic(1) notitle\n");
                    for (name, elapsed) in std::iter::once((name, elapsed)).chain(measurements.by_ref()) {
                        let _ = writeln!(script, "\"{}\" {}", quote_graph_label(&name), elapsed.as_secs_f64());
                    }
                    script.push_str("e\n");
                } else {
                    script.push_str("plot NaN notitle\n");
                }
                drop(measurements);
                write_graph_debug(run, &path, script.into_bytes())?;
                HostValue::Undefined
            }
            "active_vertex" => {
                let mesh = run.engine.value(h)?;
                let last = mesh.array("mselect").take(mesh.int("totselect").max(0) as usize).last();
                HostValue::Number(last.filter(|entry| entry.int("type") == 0).map_or(-1., |entry| entry.int("index") as f64))
            }
            "animation_context" => {
                let member = text(&args, 2)?;
                let list = super::super::ops::animation_context(run.engine, h, &member)?;
                handles(run, list)
            }
            "graph_objects" | "context_objects" => {
                let key = if op == "graph_objects" {
                    "depsgraph".to_owned()
                } else {
                    text(&args, 2)?
                };
                let list = run.engine.apidata_context_objects(h, &key)?;
                handles(run, list)
            }
            "graph_update" | "graph_ensure" => {
                let tagged = !run.apidata_graphs.tags.is_empty();
                let explicit = op == "graph_update";
                run.engine.prepare_evaluated_view(tagged && !explicit)?;
                let previous = run.apidata_graphs.snapshots.get(&h);
                let revision = run.engine.doc_generation();
                let time = (run.engine.frame(), run.engine.subframe().to_bits());
                let rebuild = run.apidata_graphs.relations_dirty.remove(&h);
                let keep_members = !rebuild && run.apidata_graphs.snapshots.get(&h)
                    .is_some_and(|checkpoint| run.engine.apidata_graph_relations_unchanged(checkpoint));
                let changed = tagged || rebuild
                    || previous.is_some_and(|cp| cp.doc_generation() != revision || cp.frame_time() != time);
                if rebuild {
                    run.apidata_graphs.members.remove(&h);
                }
                use std::time::Instant;
                if !explicit && previous.is_some() && !changed {
                    return Ok(HostValue::Bool(false));
                }
                let mut timing = GraphTimings::default();
                let refresh_sockets = |engine: &mut NativeEngine| -> Rna<std::time::Duration> {
                    if keep_members { return Ok(std::time::Duration::ZERO); }
                    let start = Instant::now();
                    engine.refresh_compositor_render_layers()?;
                    Ok(start.elapsed())
                };
                if !explicit {
                    timing.compositor_sockets = refresh_sockets(run.engine)?;
                }
                let start = Instant::now();
                // Creating an evaluated view does not request any object's
                // geometry. The checkpoint records the authored revision;
                // evaluated ID access samples just the domain it reads.
                let evaluated = if explicit && run.engine.editor_geometry_timing_enabled() {
                    run.engine.editor_profile_geometry()?;
                    true
                } else if explicit && (tagged || !(run.engine.update_local_position_viewport()
                    || run.engine.update_local_modifier_viewport()))
                {
                    run.engine.depsgraph_update()?;
                    true
                } else {
                    false
                };
                timing.evaluate = start.elapsed();
                if explicit {
                    timing.compositor_sockets = refresh_sockets(run.engine)?;
                }
                super::animation::evaluate_tagged_actions(run);
                if changed && let Some(copy) = run.apidata_graphs.copies.get(&h) {
                    let start = Instant::now();
                    // Relations are only needed here to decide which private
                    // writes can be replayed. Read-only evaluated objects use
                    // the newly published source directly.
                    let invalidated = if copy.has_private_edits() {
                        graph_update_handles(run, h)?.into_iter().map(|(id, _, _, _)| id.owner()).collect()
                    } else {
                        HashSet::new()
                    };
                    run.apidata_graphs.copies.get_mut(&h).unwrap().refresh(run.engine, h, &invalidated)?;
                    timing.synchronize = start.elapsed();
                }
                run.apidata_graphs.timings.insert(h, timing);
                if evaluated {
                    forward_evaluation_warnings(run);
                }
                if keep_members && let Some(members) = run.apidata_graphs.members.get_mut(&h) {
                    members.version = run.engine.doc_generation();
                }
                run.apidata_graphs
                    .snapshots
                    .insert(h, run.engine.checkpoint());
                if tagged {
                    let graphs = &mut run.apidata_graphs;
                    graphs.members(run.engine, h)?;
                    let members = &graphs.members[&h].index;
                    graphs.tags.retain(|key, _| !members.contains(key));
                }
                HostValue::Bool(changed)
            }
            "exporter_new" => {
                let e = run.engine.apidata_exporter_new(
                    h,
                    &text(&args, 2)?,
                    optional_text(&args, 3).as_deref(),
                )?;
                run.touched = true;
                wrap_record(run, e)
            }
            "exporter_remove" => {
                run.engine
                    .apidata_exporter_remove(h, record_of(run, args.get(2))?)?;
                run.touched = true;
                HostValue::Undefined
            }
            "exporter_move" => {
                run.engine.apidata_exporter_move(
                    h,
                    integer(&args, 2)? as usize,
                    integer(&args, 3)? as usize,
                )?;
                run.touched = true;
                HostValue::Undefined
            }
            "exporter_property" => {
                let name = text(&args, 2)?;
                if args.len() > 3 {
                    run.engine.idprop_set(h, &name, json_arg(&args, 3)?)?;
                    run.touched = true;
                    HostValue::Undefined
                } else if run.engine.idprop_keys(h)?.iter().any(|k| k == &name) {
                    HostValue::from_json(&run.engine.idprop_get(h, &name)?)
                } else {
                    HostValue::Undefined
                }
            }
            "palette_color" => {
                let op = text(&args, 2)?;
                let item = match reference_of(run, args.get(3))? {
                    Some(RnaRef::Record(h)) => Some(h),
                    _ => None,
                };
                let color = run.engine.apidata_palette_color(h, &op, item)?;
                if op != "active" {
                    run.touched = true;
                }
                pointer(run, color)
            }
            "orientation_use" => {
                let index = integer(&args, 2)?.max(0) as usize;
                let set = args.get(3).map(|_| boolean(&args, 3));
                let value = run.engine.apidata_orientation_use(h, index, set)?;
                run.touched |= set.is_some();
                HostValue::Bool(value)
            }
            "orientation" => {
                let (name, custom) = run.engine.apidata_orientation(
                    h,
                    integer(&args, 2)?.max(0) as usize,
                    optional_text(&args, 3).as_deref(),
                )?;
                if args.len() > 3 {
                    run.touched = true;
                }
                HostValue::array([HostValue::from(name), pointer(run, custom)])
            }
            "keying_set_new" => {
                let k = run
                    .engine
                    .apidata_keying_set_new(h, &text(&args, 2)?, &text(&args, 3)?)?;
                run.touched = true;
                wrap_record(run, k)
            }
            "keying_path_new" => {
                let id = record_of(run, args.get(2))?;
                let p = run.engine.apidata_keying_path_new(
                    h,
                    id,
                    &text(&args, 3)?,
                    integer(&args, 4)?,
                    &text(&args, 5)?,
                    &text(&args, 6)?,
                )?;
                run.touched = true;
                pointer(run, p)
            }
            "keying_path_remove" => {
                let p = if args.len() > 2 {
                    Some(record_of(run, args.get(2))?)
                } else {
                    None
                };
                run.engine.apidata_keying_path_remove(h, p)?;
                run.touched = true;
                HostValue::Undefined
            }
            "keying_path_text" => {
                let v = run.engine.value(h)?;
                let bytes = v
                    .block(v.ptr("rna_path"))
                    .map(|b| run.engine.document().payload(b))
                    .unwrap_or_default();
                HostValue::from(
                    String::from_utf8_lossy(bytes.split(|&c| c == 0).next().unwrap_or_default())
                        .into_owned(),
                )
            }
            "node_update" => {
                run.engine.refresh_compositor_render_layers()?;
                run.engine.depsgraph_update()?;
                forward_evaluation_warnings(run);
                HostValue::Undefined
            }
            "image_meta" => image_meta(
                run,
                h,
                &text(&args, 2)?,
                if args.len() > 3 {
                    Some(json_arg(&args, 3)?)
                } else {
                    None
                },
            )?,
            "image_item" => {
                let item = match reference_of(run, args.get(3))? {
                    Some(RnaRef::Record(h)) => Some(h),
                    _ => None,
                };
                let row = run.engine.apidata_image_item(
                    h,
                    &text(&args, 2)?,
                    item,
                    integer(&args, 4)?,
                    &text(&args, 5)?,
                )?;
                run.touched = true;
                pointer(run, row)
            }
            "image_path" => HostValue::from(image_path(run.engine, h, &json_arg(&args, 2)?)?),
            "tracking_track_new" => {
                let clip = run.engine.apidata_owner_handle(h)?;
                let object = if run.engine.value(h)?.ty() == "MovieTrackingObject" { h }
                    else { run.engine.tracking_camera(clip)?.ok_or_else(||ShimError::missing("tracking camera"))? };
                let name = text(&args,2)?;
                let frame = integer(&args,3)? as i32;
                let track = run.engine.tracking_track_new(clip,object,&name,frame,[0.;2],false)?;
                run.touched = true;
                wrap_record(run,track)
            }
            "tracking_reconstruction_matrix" => {
                let object = if run.engine.value(h)?.ty() == "MovieTrackingObject" {
                    Some(h)
                } else {
                    run.engine.tracking_camera(h)?
                };
                let frame = integer(&args,2)? as f32;
                let matrix = match object {
                    Some(object) => run.engine.tracking_reconstruction_matrix(object,frame)?,
                    None => None,
                };
                HostValue::from_json(&serde_json::json!(matrix.map(|v| {
                    glam::Mat4::from_cols_array(&v).transpose().to_cols_array_2d()
                })))
            }
            "tracking_object_new" => {
                let object = run.engine.tracking_object_new(h,&text(&args,2)?)?;
                run.touched = true;
                wrap_record(run,object)
            }
            "tracking_object_remove" => {
                let object = record_of(run,args.get(2))?;
                if !run.engine.tracking_object_remove(h,object)? { return Err(ShimError::value("tracking object cannot be removed")); }
                run.touched = true;
                HostValue::Undefined
            }
            "tracking_marker_find" | "tracking_marker_insert" | "tracking_marker_delete" => {
                let frame = integer(&args,2)? as i32;
                let plane = run.engine.value(h)?.ty() == "MovieTrackingPlaneTrack";
                match op.as_str() {
                    "tracking_marker_find" => {
                        let marker = run.engine.tracking_marker_at(h,frame,boolean(&args,3))?;
                        pointer(run,marker)
                    }
                    "tracking_marker_insert" => {
                        let marker = if plane {
                            run.engine.tracking_plane_insert(h,frame)?
                        } else {
                            let co = serde_json::from_value(json_arg(&args,3)?).map_err(|_|ShimError::value("expected a marker coordinate"))?;
                            run.engine.tracking_marker_insert(h,frame,co)?
                        };
                        run.touched = true;
                        wrap_record(run,marker)
                    }
                    _ => {
                        if plane { run.engine.tracking_plane_remove(h,frame)?; }
                        else { run.engine.tracking_marker_remove(h,frame)?; }
                        run.touched = true;
                        HostValue::Undefined
                    }
                }
            }
            "clip_metadata" => {
                if run.engine.value(h)?.int("source") != 2 {
                    HostValue::Null
                } else {
                    let raw = run.engine.apidata_movieclip_filepath(h)?;
                    let path = resolve_caller_media_path(run, raw, "MovieClip.metadata")?;
                    let tags = ba_edit::codec::movie_metadata(&path)
                        .map_err(|e| ShimError::value(format!("{}: {e:#}", path.display())))?;
                    HostValue::from_json(&serde_json::json!(tags))
                }
            }
            "clip_frame_info" => {
                if run.policy.confined() { return Err(ShimError::unsupported("file access denied in confined script")); }
                use ::image::{ColorType, ImageDecoder, ImageReader};
                let clip = run.engine.value(h)?;
                let frame = integer(&args, 2)?;
                let len = clip.int("len");
                let index = frame.checked_sub(1).and_then(|i| i.checked_add(clip.int("frame_offset")))
                    .and_then(|i| i32::try_from(i).ok());
                let raw = run.engine.apidata_movieclip_filepath(h)?;
                let path = resolve_caller_media_path(run, raw, "Movie Clip")?;
                let Some(index) = index.filter(|&i| frame <= len && i >= 0) else { return Ok(HostValue::Null); };
                let (size, kind, fps, file) = if clip.int("source") == 2 {
                    let info = movie_info(&path)?;
                    if index as u32 >= info.frames { return Ok(HostValue::Null); }
                    (info.size, "RGB byte", info.fps as f64, HostValue::Null)
                } else {
                    let path = ba_core::blend_bridge::motion_tracking::sequence_frame_path(&path,index)
                        .ok_or_else(||ShimError::missing("movie clip sequence frame"))?;
                    let file = HostValue::from(path.file_name().unwrap_or_default().to_string_lossy().into_owned());
                    let decoder = resolve_caller_media_path(run, &path.to_string_lossy(), "Movie Clip frame").ok()
                        .and_then(|path| ImageReader::open(path).and_then(ImageReader::with_guessed_format).ok())
                        .and_then(|reader| reader.into_decoder().ok());
                    let Some(decoder) = decoder else {
                        return Ok(HostValue::array([HostValue::Null,HostValue::Null,HostValue::Null,file]));
                    };
                    let (w,h) = decoder.dimensions();
                    let kind = match decoder.color_type() {
                        ColorType::Rgba32F | ColorType::Rgba16 | ColorType::La16 => "RGBA float",
                        ColorType::Rgb32F | ColorType::Rgb16 | ColorType::L16 => "RGB float",
                        color if color.has_alpha() => "RGBA byte",
                        _ => "RGB byte",
                    };
                    ([w,h],kind,0.0,file)
                };
                HostValue::array([HostValue::array(size.map(|n|HostValue::Number(n.into()))),
                    HostValue::from(kind),HostValue::Number(fps),file])
            }
            "clip_fps" | "clip_reload" => {
                let v = run.engine.value(h)?;
                let raw = run.engine.apidata_movieclip_filepath(h)?;
                if op == "clip_fps" {
                    if v.int("source") != 2 {
                        HostValue::Number(0.)
                    } else {
                        let path = resolve_caller_media_path(run, raw, "MovieClip.fps")?;
                        // The rate of an AVI is in its stream header whatever its codec.
                        let rate = match avi_frame_rate(&path)? {
                            Some(rate) => rate,
                            None => f64::from(movie_info(&path)?.fps),
                        };
                        HostValue::Number(rate)
                    }
                } else {
                    let path = resolve_caller_media_path(run, raw, "MovieClip.reload")?;
                    let (source, size, frames) = clip_metadata(run, &path)?;
                    run.engine.apidata_clip_meta(h, source, size, frames)?;
                    run.commands.media_reloaded(run.engine, Some(&path));
                    run.touched = true;
                    HostValue::Undefined
                }
            }
            "image_save" | "image_save_render" => {
                save_image(run, h, &op, &args)?;
                HostValue::Undefined
            }
            "image_buffers_free" => {
                run.engine.apidata_image_buffers_free(h)?;
                run.touched = true;
                HostValue::Undefined
            }
            "node_editor_texture_preview" => {
                let node = match args.get(2) {
                    Some(HostValue::Number(id)) => Some(run.refs.record(*id)?),
                    _ => None,
                };
                let raw = run.engine.texture_preview_rgba(h,node,128)?;
                let scene = run.engine.value(run.engine.active_scene()?)?;
                let view = crate::native_assets_ops::image::display_view(scene,"Texture")
                    .map_err(|err| ShimError::value(err.message))?;
                let bytes = preview_texture_bytes(&view,raw);
                HostValue::from_json(&json!({"width":128,"height":128,"rgba":bytes}))
            }
            "texture_eval" => {
                let coords: [f32; 3] = serde_json::from_value(json_arg(&args, 2)?)
                    .map_err(|_| ShimError::value("expected three texture coordinates"))?;
                let v = run.engine.value(h)?;
                if v.int("use_nodes") != 0 {
                    return Ok(HostValue::from_json(&json!(run.engine.evaluate_legacy_texture(h,coords)?)));
                }
                let t = v.int("type");
                let image = if t == 8 {
                    run.engine
                        .ptr(h, "image")?
                        .map(|image| {
                            render::image_user_pixels(
                                run,
                                image,
                                Some(v.int("iuser.framenr").max(1)),
                                None,
                            )
                        })
                        .transpose()?
                } else {
                    None
                };
                let random = if t == 7 { legacy_random() } else { 0 };
                HostValue::from_json(&json!(run.engine.apidata_texture_eval(
                    h,
                    coords,
                    image.as_deref(),
                    random
                )?))
            }
            "texture_enable_ramp" => {
                let use_ramp = boolean(&args, 2);
                if use_ramp && run.engine.value(h)?.ptr("coba") == 0 {
                    run.engine.set_color_ramp(
                        h,
                        "LINEAR",
                        &[(0., [0., 0., 0., 1.]), (1., [1.; 4])],
                    )?;
                }
                run.engine.set_json(h, "use_color_ramp", json!(use_ramp))?;
                run.touched = true;
                HostValue::Undefined
            }
            "texture_use_ramp" => HostValue::Bool(run.engine.value(h)?.int("flag") & 1 != 0),
            "scene_compositor_effects" => {
                let effects = run.engine.scene_compositor_effects(h)?;
                handles(run, effects)
            }
            "scene_compositor_effect_name" => {
                let effect = run.engine.value(h)?;
                if effect.ty() != "SceneCompositorEffect" {
                    return Err(ShimError::rna_type("expected a SceneCompositorEffect"));
                }
                HostValue::from(effect.string("name"))
            }
            "spreadsheet_row_filters" => {
                let filters = run.engine.spreadsheet_row_filters(h)?;
                handles(run, filters)
            }
            "spreadsheet_pinned_object" => {
                let object = run.engine.spreadsheet_pinned_object(h)?;
                pointer(run, object)
            }
            "studio_effect_inputs" => HostValue::from_json(&run.engine.studio_scene_effect_inputs(h)?),
            "studio_effect_rename" | "studio_effect_set_input" => {
                if run.policy.confined(){return Err(ShimError::value("compositor effect editing is not available in confined scripts"));}
                if op=="studio_effect_rename" {
                    run.engine.rename_scene_compositor_effect(h,&text(&args,2)?)?;
                }else{
                    let edit=json_arg(&args,2)?;
                    let id=edit["id"].as_str().ok_or_else(||ShimError::missing("compositor input identifier"))?;
                    run.engine.studio_set_scene_effect_input(h,id,&edit["value"])?;
                }
                run.touched=true;
                HostValue::Undefined
            }
            "studio_view_collapse" => {
                if run.policy.confined(){return Err(ShimError::value("Studio view state edits are not available in confined scripts"));}
                let state=run.engine.screen_ensure_view_state(h,&text(&args,2)?)?;
                let path=text(&args,3)?;
                let collapsed=matches!(args.get(4),Some(HostValue::Bool(true)));
                run.engine.screen_edit_view_items(state,|items|{items.collapsed.insert(path,collapsed);});
                run.touched=true;
                HostValue::Undefined
            }
            "studio_spreadsheet_columns" => {
                let object=run.refs.record(number(&args,2)?)?;
                if args.len()>3{
                    if run.policy.confined(){return Err(ShimError::value("Studio Spreadsheet edits are not available in confined scripts"));}
                    run.engine.set_spreadsheet_column_layout(h,object,&json_arg(&args,3)?)?;
                    run.touched=true;
                    HostValue::Undefined
                }else{
                    HostValue::from_json(&run.engine.spreadsheet_column_layout(h,object)?)
                }
            }
            "file_activate_asset_id" => {
                let id = record_of(run, args.get(2))?;
                crate::native_script_ops::ops::files_presets::browser::activate_asset_id(run, h, id)?;
                HostValue::Undefined
            }
            "studio_file_state" => HostValue::from_json(&run.engine.studio_file_browser_state(h)?),
            "studio_asset_catalogs" => HostValue::from_json(&crate::native_script_ops::ops::files_presets::studio_asset_catalogs(run,h)?),
            "studio_asset_catalog" => {
                if run.policy.confined(){return Err(ShimError::value("Studio asset catalog edits are not available in confined scripts"));}
                let edit=json_arg(&args,2)?;
                let id=edit["id"].as_str();
                if let Some(name)=edit["name"].as_str() {
                    crate::native_script_ops::ops::files_presets::studio_asset_catalog_rename(run,h,id.ok_or_else(||ShimError::missing("asset catalog id"))?,name)?;
                }else{
                    run.engine.asset_catalog_select(h,edit["visibility"].as_i64().unwrap_or(0),id)?;
                }
                run.touched=true;
                HostValue::Undefined
            }
            "studio_file_settings" => {
                if run.policy.confined(){return Err(ShimError::value("Studio file settings are not available in confined scripts"));}
                run.engine.studio_file_browser_settings(h,&json_arg(&args,2)?)?;
                run.touched=true;
                HostValue::Undefined
            }
            "studio_file_bookmarks" => {
                if run.policy.confined(){return Ok(HostValue::Undefined);}
                HostValue::from_json(&crate::native_script_ops::ops::files_presets::browser::studio_bookmarks()?)
            }
            "spreadsheet_viewer_path" => {
                run.engine.spreadsheet_viewer_path(h)?.map_or(HostValue::Null,|(object,path)|
                    HostValue::array([wrap_record(run,object),HostValue::from_json(&path)]))
            }
            "raw" => run
                .engine
                .apidata_raw(
                    h,
                    &text(&args, 2)?,
                    if args.len() > 3 {
                        run.touched = true;
                        Some(json_arg(&args, 3)?)
                    } else {
                        None
                    },
                )?
                .as_ref()
                .map_or(HostValue::Undefined, HostValue::from_json),
            "owned" => {
                let value = run.engine.apidata_owned_ptr(h, &text(&args, 2)?)?;
                pointer(run, value)
            }
            "wm_windows" => {
                let windows = run.engine.screen_windows(h)?;
                HostValue::array(windows.into_iter().map(|w| pointer(run, Some(w))))
            }
            "wm_window_uid" => HostValue::from(h.token() as f64),
            "workspace_screens" => {
                let screens = run.engine.value(h)?.list("layouts").map(|layout| layout.ptr("screen")).collect::<Vec<_>>();
                let handles = run.engine.items(ba_core::dom::Kind::Screen);
                HostValue::array(screens.into_iter()
                    .filter_map(|old| handles.iter().find(|screen| screen.owner() == old).copied())
                    .map(|screen| pointer(run, Some(screen))))
            }
            "wm_global_areas" => {
                let areas = run.engine.screen_global_areas(h)?;
                HostValue::array(areas.into_iter().map(|a| pointer(run, Some(a))))
            }
            "texture_slots" => {
                let slots = run.engine.linestyle_texture_slots(h)?;
                HostValue::array(slots.into_iter().map(|slot| slot.map_or(HostValue::Null, |slot| wrap_record(run, slot))))
            }
            "point_cache_info" => HostValue::String(run.engine.point_cache_info(h)?.into()),
            "cache_object_paths" => {
                // Relative to the blend file, as movie clips are read.
                let read = |path: &str| {
                    let Ok(resolved) = resolve_caller_media_path(run, path, "CacheFile.object_paths") else { return Ok(None) };
                    read_bounded(&resolved).map(Some)
                };
                HostValue::from_json(&json!(crate::native_script_ops::ops::file_object_paths(run, h, &read)?))
            }
            "compare_curves" => {
                let other = run.refs.record(number(&args, 2)?)?;
                HostValue::String(run.engine.compare_curves_geometry(h, other, number(&args, 3)? as f32)?.into())
            }
            "pose_backup_create" => {
                let action = run.refs.record(number(&args, 2)?)?;
                run.engine.pose_backup_create(h, action)?;
                HostValue::Undefined
            }
            "pose_backup_restore" => {
                let restored = run.engine.pose_backup_restore(h)?;
                run.touched |= restored;
                HostValue::Bool(restored)
            }
            "pose_backup_clear" => {
                run.engine.pose_backup_clear(h)?;
                HostValue::Undefined
            }
            "pointcloud_resize" => {
                let size = number(&args, 2)?;
                if size < 0. || size.fract() != 0. {
                    return Err(ShimError::value("PointCloud.resize(): size must be a non-negative integer"));
                }
                run.engine.pointcloud_resize(h, size as usize)?;
                run.touched = true;
                HostValue::Undefined
            }
            "vse_display_stack" => {
                let meta = if args.len() > 2 { Some(run.refs.record(number(&args, 2)?)?) } else { None };
                run.engine.vse_display_stack(h, meta)?;
                run.touched = true;
                HostValue::Undefined
            }
            "region_view_update" => {
                crate::native_script_ops::ops::update_region_view(&mut run.engine, h)?;
                run.touched = true;
                HostValue::Undefined
            }
            "pack_file" => {
                let value = run.engine.value(h)?;
                if value.ptr("packedfile") == 0 {
                    let (kind, raw) = (value.ty(), value.string("filepath").to_owned());
                    let context = if kind == "VFont" { "VectorFont.pack" } else { "Sound.pack" };
                    let resolved = resolve_caller_media_path(run, &raw, context)?;
                    let bytes = read_bounded(&resolved)?;
                    run.engine.pack_file_data(h, &bytes)?;
                    run.touched = true;
                }
                HostValue::Undefined
            }
            "uvedit_aspect" => {
                // `ED_uvedit_get_aspect`: the image of the active face's material, else square.
                let aspect = match run.engine.uvedit_image(h)? {
                    Some(image) => {
                        let value = run.engine.value(image)?;
                        let (x, y, source) = (value.float("aspx"), value.float("aspy"), value.int("source"));
                        let generated = [value.int("gen_x") as f32, value.int("gen_y") as f32];
                        let [width, height] = match super::render::image_pixels_for_run(run, image) {
                            Ok(pixels) => [pixels.width as f32, pixels.height as f32],
                            Err(_) if source == 4 => generated,
                            // `IMG_SIZE_FALLBACK`, for an image without a buffer.
                            Err(_) => [256., 256.],
                        };
                        [width, if x > 0. { height * y / x } else { height }]
                    }
                    None => [1., 1.],
                };
                HostValue::array(aspect.map(|v| HostValue::Number(v.into())))
            }
            "embedded_group" => {
                let (path, group, key) = (text(&args, 2)?, text(&args, 3)?, text(&args, 4)?);
                if args.len() > 5 {
                    run.engine.set_embedded_setting(h, &path, &group, &key, json_arg(&args, 5)?)?;
                    run.touched = true;
                    HostValue::Undefined
                } else {
                    run.engine.embedded_setting(h, &path, &group, &key)?
                        .as_ref()
                        .map_or(HostValue::Undefined, HostValue::from_json)
                }
            }
            "wm_info_reports_revision" => HostValue::Number(run.engine.info_reports().revision as f64),
            "wm_info_reports" => {
                let state = run.engine.info_reports();
                HostValue::from_json(&json!(state.reports.iter().enumerate().map(|(index, r)| {
                    json!({"index":index,"text":r.text,"level":r.level,"selected":r.selected})
                }).collect::<Vec<_>>()))
            }
            "pose_apply_action" => {
                let action = run.refs.record(number(&args, 2)?)?;
                run.engine
                    .apply_pose_from_action(h, action, number(&args, 3)? as f32, args.get(4).map_or(Ok(1.), |_| number(&args, 4))? as f32)?;
                run.touched = true;
                HostValue::Undefined
            }
            "pass_active" => {
                let value = run.engine.apidata_pass_active(
                    h,
                    &text(&args, 2)?,
                    if args.len() > 3 {
                        run.touched = true;
                        Some(integer(&args, 3)?)
                    } else {
                        None
                    },
                )?;
                pointer(run, value)
            }
            _ => return Err(ShimError::missing(op)),
        };
        Ok(out)
    })
}

use ba_blend::hair::apidata::texture_random as legacy_random;
pub(in crate::native_script_ops) fn read_bounded(p: &Path) -> Rna<Vec<u8>> {
    use std::io::Read;
    const MAX: u64 = 32 << 20;
    let f = std::fs::File::open(p)?;
    if f.metadata()?.len() > MAX {
        return Err(ShimError::range("media file exceeds 32 MiB"));
    }
    let mut bytes = Vec::new();
    f.take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX {
        return Err(ShimError::range("media file exceeds 32 MiB"));
    }
    Ok(bytes)
}
fn load(run: &mut Run<'_>, op: &str, args: &[HostValue]) -> Rna<HostValue> {
    let raw = text(args, 1)?;
    let is_text = op == "text_load";
    let resolved = resolve_caller_media_path(run, &raw, op)?;
    let name = basename_or(
        &raw,
        match op {
            "text_load" => "Text",
            "sound_load" => "Sound",
            _ => "MovieClip",
        },
    );
    let h = if is_text {
        let data = read_bounded(&resolved)?;
        let string = String::from_utf8_lossy(&data);
        let string = string.replace("\r\n", "\n").replace('\0', "");
        run.engine.transaction(|e| {
            let h = e.create_text(&name, &string)?;
            if !boolean(args, 2) {
                e.set_text_filepath(h, &raw)?;
            }
            e.apidata_set_loaded_text(h, boolean(args, 2))?;
            Ok(h)
        })?
    } else if op == "sound_load" {
        let metadata = std::fs::metadata(&resolved).map_err(|e| ShimError::value(e.to_string()))?;
        if !metadata.is_file() {
            return Err(ShimError::value(format!(
                "'{}' is not a sound file",
                resolved.display()
            )));
        }
        let found = boolean(args, 2)
            .then(|| {
                run.engine.items(Kind::Sound).into_iter().find(|&h| {
                    run.engine
                        .get_json(h, "filepath")
                        .is_ok_and(|value| value.as_str() == Some(&raw))
                })
            })
            .flatten();
        if let Some(h) = found {
            h
        } else {
            run.engine.apidata_sound(&name, &raw)?
        }
    } else {
        let found = if boolean(args, 2) {
            run.engine.items(Kind::MovieClip).into_iter().find(|&h| {
                run.engine
                    .apidata_movieclip_filepath(h)
                    .is_ok_and(|p| p == raw)
            })
        } else {
            None
        };
        if let Some(h) = found {
            h
        } else {
            let (source, size, frames) = clip_metadata(run, &resolved)?;
            run.engine.transaction(|e| {
                let h = e.apidata_movieclip(&name, &raw)?;
                e.apidata_clip_meta(h, source, size, frames)?;
                Ok(h)
            })?
        }
    };
    run.touched = true;
    Ok(wrap_record(run, h))
}
pub(in crate::native_script_ops) fn is_movie(p: &Path) -> bool {
    p.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            [
                "mp4", "mov", "m4v", "mkv", "webm", "avi", "mpeg", "mpg", "ts", "mts", "m2ts",
                "wmv", "flv",
            ]
            .iter()
            .any(|x| ext.eq_ignore_ascii_case(x))
        })
}
/// `dwRate / dwScale` of an AVI's video stream header.
fn avi_frame_rate(path: &Path) -> Rna<Option<f64>> {
    let mut header = Vec::new();
    std::fs::File::open(path).and_then(|file| file.take(1 << 16).read_to_end(&mut header))
        .map_err(|error| ShimError::value(format!("{}: {error}", path.display())))?;
    if header.get(..4) != Some(b"RIFF") || header.get(8..12) != Some(b"AVI ") {
        return Ok(None);
    }
    // The `strh` chunk of the video stream: its data starts 8 bytes in.
    let stream = header.windows(12).position(|w| &w[..4] == b"strh" && &w[8..] == b"vids").map(|at| at + 8);
    let word = |at: usize| header.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    Ok(stream.and_then(|at| Some((word(at + 20)?, word(at + 24)?)))
        .filter(|&(scale, _)| scale > 0)
        .map(|(scale, rate)| f64::from(rate) / f64::from(scale)))
}
pub(in crate::native_script_ops) fn movie_info(path: &Path) -> Rna<ba_edit::codec::MovieInfo> {
    ba_edit::codec::movie_info(path)
        .map_err(|err| ShimError::unsupported(format!("{}: {err}", path.display())))
}
fn sequence_digits(path: &str) -> Option<std::ops::Range<usize>> {
    let name = path.rsplit(['/', '\\']).next()?;
    let begin = path.len() - name.len();
    let end = begin + name.rfind('.').unwrap_or(name.len());
    let start = path.as_bytes()[begin..end]
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(begin, |i| begin + i + 1);
    (start < end).then_some(start..end)
}
pub(in crate::native_script_ops) fn clip_metadata(run: &Run<'_>, path: &Path) -> Rna<(i64, [u32; 2], u32)> {
    if is_movie(path) {
        let info = ba_edit::codec::movie_info_stream(path,0)
            .map_err(|err|ShimError::unsupported(format!("{}: {err}",path.display())))?;
        return Ok((2, info.size, info.frames));
    }
    let px = ba_core::dom::media::decode_bounded_image_pixels(&read_bounded(path)?)?;
    let path = path.to_string_lossy();
    let frames = if let Some(digits) = sequence_digits(&path) {
        let start = path[digits.clone()].parse::<u64>().unwrap_or(0);
        let width = digits.len();
        let mut n = 1;
        let parent = Path::new(path.as_ref()).parent();
        while n < 1_048_574 {
            let next = format!(
                "{}{:0width$}{}",
                &path[..digits.start],
                start + u64::from(n),
                &path[digits.end..]
            );
            if Path::new(&next).parent() != parent
                || resolve_caller_media_path(run, &next, "MovieClip image sequence").is_err()
                || !Path::new(&next).is_file()
            {
                break;
            }
            n += 1;
        }
        n
    } else {
        1
    };
    Ok((1, [px.width, px.height], frames))
}
fn frame_path(e: &NativeEngine, h: Handle, o: &Value) -> Rna<String> {
    let v = e.value(h)?;
    let mut path = v.string("r.pic").to_owned();
    let movie = v.int("r.im_format.imtype") == 24;
    let frame = o["frame"].as_i64().unwrap_or_else(|| v.int("r.cfra"));
    let frame = if movie { v.int("r.sfra") } else { frame };
    if path.ends_with('/') || path.ends_with('\\') {
        path.push_str("####");
    }
    if let Some(last) = path.rfind('#') {
        let first = path[..last]
            .rfind(|c| c != '#')
            .map_or(0, |i| i + path[i..].chars().next().unwrap().len_utf8());
        let width = last + 1 - first;
        path.replace_range(first..=last, &format!("{frame:0width$}"));
    } else if !movie {
        path.push_str(&format!("{frame:04}"));
    }
    if movie {
        path.push_str(&format!("-{:04}", v.int("r.efra")));
    }
    if let Some(view) = o["view"].as_str()
        && v.int("r.scemode") & (1 << 21) != 0
    {
        if let Some(v) = v.list("r.views").find(|v| v.string("name") == view) {
            path.push_str(v.string("suffix"));
        }
    }
    let ext = extension(v.int("r.im_format.imtype"));
    if v.int("r.scemode") & 16 != 0 && !path.to_ascii_lowercase().ends_with(ext) {
        path.push_str(ext);
    }
    if let Some(rel) = path.strip_prefix("//") {
        let blend = e.file_path();
        let parent = Path::new(&blend).parent().unwrap_or_else(|| Path::new(""));
        return Ok(parent.join(rel).to_string_lossy().into_owned());
    }
    Ok(path)
}
fn statistics(run: &mut Run<'_>, scene: Handle, layer: Handle) -> Rna<String> {
    if run.engine.apidata_owner_handle(layer)? != scene {
        return Err(ShimError::value("view layer does not belong to this scene"));
    }
    let v = run.engine.value(scene)?;
    let vl = run.engine.value(layer)?;
    let mut selected = 0;
    let mut total = 0;
    let mut n = [0usize; 3];
    for b in vl.list("object_bases") {
        let Some(o) = b.follow("object") else {
            continue;
        };
        total += 1;
        if b.int("flag") & 1 == 0 {
            continue;
        }
        selected += 1;
        let mesh = o.follow("data").filter(|v| v.ty() == "Mesh");
        let faces = mesh.map_or(0, |m| {
            m.field("faces_num")
                .or_else(|| m.field("totpoly"))
                .map_or(0, |f| f.int("").max(0) as usize)
        });
        n[1] += faces;
        if let Ok(m) = run.engine.evaluated_mesh_named(o.id_name()) {
            n[0] += m.positions.len();
            n[2] += m.triangles.len();
        } else if let Some(m) = mesh {
            n[0] += m.int("verts_num").max(0) as usize;
            n[2] += (m.int("corners_num").max(0) as usize).saturating_sub(faces.saturating_mul(2));
        }
    }
    let c = vl
        .follow("active_collection")
        .and_then(|c| c.follow("collection"))
        .map(|c| c.id_name())
        .unwrap_or("Scene Collection");
    let active = vl
        .follow("basact")
        .and_then(|c| c.follow("object"))
        .map(|v| v.id_name())
        .unwrap_or("");
    let fps = (v.int("r.frs_sec").max(1)) as f32 / v.float("r.frs_sec_base").max(0.0001);
    let last = v.int("r.efra");
    let seconds = (last as f32 / fps) as i64;
    let frames = last - (fps * seconds as f32) as i64;
    let warning = format!(
        "{}: Scene.statistics cannot report Blender allocator memory",
        v.id_name()
    );
    if !run.warnings.contains(&warning) {
        run.warnings.push(warning);
    }
    Ok(format!(
        "{c} | {active} | Verts:{} | Faces:{} | Tris:{} | Objects:{selected}/{total} | Duration: {:02}:{:02}+{:02} (Frame {}/{last}) | Memory: unavailable | 5.3.1",
        n[0],
        n[1],
        n[2],
        seconds / 60,
        seconds % 60,
        frames,
        v.int("r.cfra"),
    ))
}
fn graph_instances(run: &mut Run<'_>, layer: Handle) -> Rna<HostValue> {
    let objects = run.engine.apidata_graph_instances(layer)?;
    Ok(HostValue::array(objects.into_iter().map(
        |(h, parent, mat, id, persist, show_self, show_particles)| {
            HostValue::object([
                ("object", wrap_record(run, h)),
                ("parent", pointer(run, parent)),
                ("instance", HostValue::Bool(parent.is_some())),
                ("matrix", HostValue::from_json(&json!(mat))),
                ("persistent_id", HostValue::from_json(&json!(persist))),
                ("random_id", HostValue::Number(id as i32 as f64)),
                ("show_self", HostValue::Bool(show_self)),
                ("show_particles", HostValue::Bool(show_particles)),
            ])
        },
    )))
}
fn graph_update_handles(run: &mut Run<'_>, layer: Handle) -> Rna<Vec<(Handle, bool, bool, bool)>> {
    run.apidata_graphs.members(run.engine, layer)?;
    let graph = &run.apidata_graphs.members[&layer];
    let before = run
        .apidata_graphs
        .snapshots
        .get(&layer)
        .unwrap_or(&run.clean)
        .document();
    let document = run.engine.document();
    let edits = document.changed_owners_since(before);
    let mut candidates = Vec::new();
    if let Some(edits) = &edits {
        for (owner, changed) in edits {
            if *changed != Some(false) {
                candidates.extend(graph.owner_indices(*owner));
            }
        }
        for h in run.apidata_graphs.tags.keys() {
            candidates.extend(graph.owner_indices(h.owner()).filter(|&i| graph.ordered[i] == *h));
        }
        candidates.sort_unstable();
        candidates.dedup();
    }
    let rows = if edits.is_some() { candidates.len() } else { graph.ordered.len() };
    let mut changed = HashMap::new();
    for i in 0..rows {
        let index = candidates.get(i).copied().unwrap_or(i);
        let h = graph.ordered[index];
        let Ok(current) = run.engine.value(h) else { continue; };
        let prior = before.get(h.owner()).and_then(|owner| {
            if h.owner() == h.old() {
                Some(owner)
            } else {
                owner.local_get(h.old())
            }
        });
        let tag = run.apidata_graphs.tags.get(&h).copied();
        let stages = graph.stages[index];
        let geometry = current.ty() != "Object" && stages & GEOMETRY != 0;
        let shading = current.ty() != "Object" && stages & SHADING != 0;
        let transform = current.ty() == "Object"
            && prior.is_none_or(|p| {
                ["loc", "rot", "size", "quat", "rotAxis", "rotAngle", "dloc", "drot", "dsize", "dquat", "rotmode", "parentinv"]
                    .iter()
                    .any(|k| current.field(k).map(|v| v.bytes()) != p.field(k).map(|v| v.bytes()))
            });
        let owned_payload_changed = h.old() == h.owner() && (geometry || shading || current.ty() == "Object")
            && document.id_revision(h.owner()) != before.id_revision(h.owner())
            && !document.owned_data(h.owner()).eq(before.owned_data(h.owner()));
        let differs = prior.is_none_or(|p| p.bytes() != current.bytes()) || owned_payload_changed;
        if differs || tag.is_some() {
            let bits = tag.unwrap_or(0);
            let flags = bits | SYNC
                | if transform { TRANSFORM } else { 0 }
                | if (differs && geometry) || (owned_payload_changed && current.ty() == "Object") { GEOMETRY } else { 0 }
                | if differs && shading { SHADING } else { 0 }
                | if differs && stages & ANIMATION != 0 && current.ty() == "bAction" { ANIMATION } else { 0 };
            changed.insert(index, flags);
        }
    }
    graph.propagate(&mut changed);
    let mut changed: Vec<_> = changed.into_iter().collect();
    changed.sort_unstable_by_key(|row| row.0);
    Ok(changed.into_iter().map(|(index, flags)| {
        (graph.ordered[index], flags & TRANSFORM != 0, flags & GEOMETRY != 0, flags & SHADING != 0)
    }).collect())
}
fn quote_graph_label(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' | '"' => { out.push('\\'); out.push(ch); }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            ch => out.push(ch),
        }
    }
    out
}

fn write_graph_debug(run: &mut Run<'_>, path: &str, bytes: Vec<u8>) -> Rna<()> {
    let path = crate::expand_path(path, &run.engine.file_path())
        .map_err(|error| ShimError::value(error.message))?;
    let jail = std::sync::Arc::clone(&run.jail);
    let mut fs = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
    let path = fs.destination(Path::new(&path)).map_err(|error| ShimError::value(error.message))?;
    fs.publish(vec![Output::bytes(path, bytes)]).map_err(|error| ShimError::value(error.message))
}

fn graph_updates(run: &mut Run<'_>, layer: Handle) -> Rna<HostValue> {
    Ok(HostValue::array(graph_update_handles(run, layer)?.into_iter().map(
        |(h, tr, ge, sh)| {
            HostValue::object([
                ("id", wrap_record(run, h)),
                ("transform", HostValue::Bool(tr)),
                ("geometry", HostValue::Bool(ge)),
                ("shading", HostValue::Bool(sh)),
            ])
        },
    )))
}
fn image_editor_scope_source(run:&Run<'_>,space:Handle)
    -> Rna<Option<(std::sync::Arc<ba_core::dom::media::ImagePixels>,Option<Handle>)>>
{
    let editor=run.engine.value(space)?;
    match editor.ty() {
        "SpaceImage"=>{
            let Some(image)=run.engine.ptr(space,"image")? else{return Ok(None);};
            let frame=editor.int("iuser.framenr").max(1);
            let tile=editor.int("iuser.tile");
            let px=render::image_editor_pixels(run,space,image,frame,(tile>0).then_some(tile))?;
            Ok(Some((px,Some(image))))
        }
        "SpaceNode"=>{
            let tree=run.engine.ptr(space,"edit_tree")?;
            Ok(tree.and_then(|tree|run.engine.editor_viewer_pixels(tree)).map(|px|(px,None)))
        }
        _=>Err(ShimError::rna_type("expected an image or compositor node editor")),
    }
}

fn image_editor_display(run:&mut Run<'_>,space:Handle,args:&[HostValue])->Rna<HostValue> {
    use ba_core::dom::screen_fields::ScreenField;
    const REPEAT:i64=1<<19;
    const STEREO:i64=1<<4;
    const CHANNELS:[(&str,i64);7]=[("COLOR",0),("COLOR_ALPHA",1<<12),("ALPHA",1<<13),("Z_BUFFER",1<<14),
        ("RED",1<<27),("GREEN",1<<28),("BLUE",1<<29)];
    const CHANNEL_MASK:i64=(7<<12)|(7<<27);
    let image=run.engine.ptr(space,"image")?;
    let setting=matches!(args.get(2),Some(HostValue::String(_)));
    if !setting&&let Some(image)=image {super::file_exr::ensure_passes(run,image)?;}
    let editor=run.engine.value(space)?;
    if editor.ty()!="SpaceImage" {return Err(ShimError::rna_type("expected a SpaceImageEditor"));}
    if setting {
        let field=text(args,2)?;
        let selected=match field.as_str() {
            "repeat"=>ScreenField::Int("flag",(editor.int("flag")&!REPEAT)|if boolean(args,3){REPEAT}else{0}),
            "stereo"=>ScreenField::Int("iuser.flag",(editor.int("iuser.flag")&!STEREO)|if boolean(args,3){STEREO}else{0}),
            "view"=>ScreenField::Int("iuser.view",integer(args,3)?.clamp(0,32767)),
            "eye"=>ScreenField::Int("iuser.multiview_eye",integer(args,3)?.clamp(0,1)),
            "channel"=>{
                let channel=text(args,3)?;
                let (_,bits)=CHANNELS.iter().find(|(id,_)|*id==channel).ok_or_else(||ShimError::value("invalid display channel"))?;
                ScreenField::Int("flag",(editor.int("flag")&!CHANNEL_MASK)|*bits)
            }
            "layer"=>ScreenField::Int("iuser.layer",integer(args,3)?.clamp(0,32767)),
            "pass"=>ScreenField::Int("iuser.pass",integer(args,3)?.clamp(0,32767)),
            _=>return Err(ShimError::value("unknown Image Editor display setting")),
        };
        match field.as_str() {
            "layer"=>run.engine.screen_fields(&[(space,&[selected,ScreenField::Int("iuser.pass",0)])])?,
            _=>run.engine.screen_fields(&[(space,&[selected])])?,
        }
        run.touched=true;
        return Ok(HostValue::Undefined);
    }
    let rows=image.and_then(|h|run.engine.image_editor_render_passes(h));
    let c=render::ImagePassChoices::new(rows,image.map(|h|run.engine.value(h)).transpose()?,Some(editor));
    let stereo=c.stereo.filter(|_|editor.int("iuser.flag")&STEREO!=0);
    let has_depth=|view|rows.map_or_else(||image.is_some_and(|id|
        render::image_user_view_pixels(run,id,Some(editor.int("iuser.framenr").max(1)),None,view).is_ok_and(|px|px.scalar)),
        |rows|c.pick_view(rows,true,view).is_some());
    let depth=stereo.map_or_else(||has_depth(c.view),|eyes|eyes.into_iter().all(has_depth));
    let window=match args.get(2) {
        Some(HostValue::Number(window))=>Some(run.engine.value(run.refs.record(*window)?)?),
        _=>run.engine.screen_window().map(|h|run.engine.value(h)).transpose()?,
    };
    let format=render::studio_window_stereo(window).fields();
    let channels=CHANNELS.iter().find(|(id,bit)|*bit!=0&&editor.int("flag")&*bit!=0&&(*id!="Z_BUFFER"||depth))
        .map_or("COLOR",|(id,_)|*id);
    Ok(HostValue::from_json(&json!({"repeat":editor.int("flag")&REPEAT!=0,"stereo":c.stereo.is_some()&&editor.int("iuser.flag")&STEREO!=0,
        "stereo_available":c.stereo.is_some(),"eye":c.eye,"channel":channels,"view":c.view,"views":c.views,"layer":c.layer,
        "layers":c.layers,"pass":c.pass,"passes":c.passes,"depth":depth,"stereo_format":format})))
}

fn image_scope_display(run:&Run<'_>) -> Rna<ba_imaging::view::DisplayView> {
    crate::handlers::render::scene_display_view(run.engine).map(|(view, _)| view)
}

fn image_editor_line(run:&Run<'_>, space:Handle,args:&[HostValue])->Rna<HostValue> {
    let editor=run.engine.value(space)?;
    if editor.ty()=="SpaceImage" {
        if editor.int("sample_line_hist.flag")&2==0 {return Ok(HostValue::Null);}
        return Ok(HostValue::from_json(&json!(["data_luma","data_r","data_g","data_b","data_a"].map(|channel|
            editor.floats::<256>(&format!("sample_line_hist.{channel}")).as_slice().to_vec()))));
    }
    let Some((px,_))=image_editor_scope_source(run,space)? else{return Ok(HostValue::Null);};
    let from=[number(args,2)? as f32,number(args,3)? as f32];
    let to=[number(args,4)? as f32,number(args,5)? as f32];
    let display=(px.depth>32).then(||image_scope_display(run)).transpose()?;
    Ok(HostValue::from_json(&json!(render::studio_sample_line(&px,from,to,display.as_ref()).map(|row|row.to_vec()))))
}

fn image_editor_scopes(run: &Run<'_>, space: Handle) -> Rna<HostValue> {
    let editor=run.engine.value(space)?;
    let Some((px,image))=image_editor_scope_source(run,space)? else{return Ok(HostValue::Null);};
    let record = image.map(|handle| run.engine.value(handle)).transpose()?;
    let viewer = editor.ty() == "SpaceNode";
    let is_viewer = viewer || record.is_some_and(|record| record.int("source") == 5);
    let with_view = is_viewer || record.is_some_and(|record| record.int("flag") & (1 << 11) != 0);
    let color_space = record.map_or("", |record| record.string("colorspace_settings.name"));
    let path = if let Some(handle) = image.filter(|_| !is_viewer && color_space.is_empty()) {
        run.engine.image_filepath(handle)?
    } else { String::new() };
    let input = (!is_viewer).then_some((color_space, path.as_str(), px.depth > 32));
    let source = run.engine.ocio_image_color_transform(input, with_view)?;
    let display = (with_view && source.is_some()).then(|| image_scope_display(run)).transpose()?;
    let width = px.width as usize;
    let height = px.height as usize;
    let accuracy = if viewer {0.5} else {(editor.float("scopes.accuracy") * 0.01).clamp(0., 1.)};
    let associated = is_viewer || record.is_some_and(|record| record.int("alpha_mode") == 1);
    let lines = if editor.int("scopes.sample_full") != 0 {
        height
    } else {
        (accuracy * accuracy * height as f32) as usize
    }.clamp(1, height);
    let stride = height / lines;
    let mode = editor.int("scopes.wavefrm_mode");
    let channels = if mode == 0 { 1 } else { 3 };
    const SIDE: usize = 128;
    let bin = |value: f32, bins: usize| {
        ((value.clamp(0., 1.) * (bins - 1) as f32).round() as usize).min(bins - 1)
    };
    let mut histogram = [[0u64; 256]; 5];
    let mut waveform = vec![vec![0u64; SIDE * SIDE]; channels];
    let mut vectorscope = vec![0u64; SIDE * SIDE];
    for (y, row) in px.rgba.chunks_exact(width * 4).enumerate() {
        let sample = y % stride == 0 && y / stride < lines;
        for (x, pixel) in row.chunks_exact(4).enumerate() {
            let mut rgba: [f32; 4] = pixel.try_into().expect("RGBA pixel");
            if let Some(source) = &source {
                let alpha = rgba[3];
                let scale = if associated && alpha != 0. && alpha != 1. { alpha.recip() } else { 1. };
                let mut rgb = source.apply([rgba[0] * scale, rgba[1] * scale, rgba[2] * scale]);
                if let Some(display) = &display { rgb = display.apply(rgb); }
                rgba[..3].copy_from_slice(&rgb);
            }
            let [r, g, b, a] = rgba;
            let y709 = r * 0.2126 + g * 0.7152 + b * 0.0722;
            for (counts, value) in histogram.iter_mut().zip([y709, r, g, b, a]) {
                counts[bin(value, 256)] += 1;
            }
            if !sample {
                continue;
            }
            let y601 = r * 0.299 + g * 0.587 + b * 0.114;
            let u = (b - y601) / 1.772;
            let v = (r - y601) / 1.402;
            vectorscope[bin(0.5 + v, SIDE) * SIDE + bin(0.5 + u, SIDE)] += 1;
            let studio = |q: f32| (16. + q * 219.) / 255.;
            let chroma = |q: f32| (128. + q * 224.) / 255.;
            let values = match mode {
                1 | 5 => [r, g, b],
                2 => [studio(y601), chroma(u), chroma(v)],
                3 => [studio(y709), chroma((b - y709) / 1.8556), chroma((r - y709) / 1.5748)],
                _ => [y601, 0.5 + u, 0.5 + v],
            };
            let x = x * SIDE / width;
            for (counts, value) in waveform.iter_mut().zip(values) {
                counts[bin(value, SIDE) * SIDE + x] += 1;
            }
        }
    }
    let histogram = histogram.map(|counts| {
        let peak = counts.iter().copied().max().unwrap_or(0).max(1) as f64;
        counts.into_iter().map(|n| n as f64 / peak).collect::<Vec<_>>()
    });
    Ok(HostValue::from_json(&json!({
        "image_size": [width, height],
        "histogram": histogram,
        "sample_lines": lines,
        "waveform": waveform,
        "vectorscope": vectorscope,
        "scope_size": [SIDE, SIDE],
    })))
}

fn image_meta(run: &mut Run<'_>, h: Handle, key: &str, set: Option<Value>) -> Rna<HostValue> {
    let v = run.engine.value(h)?;
    if let Some(val) = set {
        match key {
            "resolution" | "file_format" => return Err(ShimError::read_only(key)),
            _ => {
                run.engine.apidata_media_field(h, key, Some(val))?;
            }
        }
        run.touched = true;
        return Ok(HostValue::Undefined);
    }
    let value = match key {
        "has_data" => json!(run.engine.apidata_image_has_data(h)?
            || v.int("source") == 5 && v.int("type") == 5 && run.engine.editor_viewer_size().is_some()),
        "depth" | "channels" | "size" | "resolution" => {
            let pixels = if v.ty() == "ImageTile" {
                let owner = run.engine.apidata_owner_handle(h)?;
                render::image_user_pixels(run, owner, None, Some(v.int("tile_number")))
            } else {
                render::image_pixels_for_run(run, h)
            };
            match key {
                "channels" => json!(if pixels.is_ok() { 4 } else { 0 }),
                "depth" => json!(pixels.map_or(0, |p| p.depth)),
                "size" => json!(pixels.map_or([0; 2], |p| [p.width, p.height])),
                _ => json!(pixels.map_or([0.; 2], |p| p.resolution)),
            }
        }
        "file_format" => json!(
            ba_core::dom::media::image_save_format_from_path(Path::new(
                &run.engine.image_filepath(h)?
            ))
            .unwrap_or("PNG")
        ),
        "frame_duration" => json!(if v.int("source") == 3 {
            let path = resolve_caller_media_path(
                run,
                &run.engine.image_filepath(h)?,
                "Image.frame_duration",
            )?;
            movie_info(&path)?.frames
        } else {
            1
        }),
        "filepath_raw" => json!(run.engine.image_filepath(h)?),
        _ => run.engine.apidata_media_field(h, key, None)?,
    };
    Ok(HostValue::from_json(&value))
}
pub(in crate::native_script_ops) fn image_raw_path(
    e: &NativeEngine,
    h: Handle,
    frame: i64,
    tile: Option<i64>,
) -> Rna<String> {
    image_raw_view_path(e,h,frame,tile,0)
}
pub(in crate::native_script_ops) fn image_raw_view_path(
    e:&NativeEngine,h:Handle,frame:i64,tile:Option<i64>,view:usize,
) -> Rna<String> {
    let v = e.value(h)?;
    let mut path = if v.int("flag") & (1<<14)!=0 && v.int("views_format")==0 {
        v.list("views").nth(view).map(|v|v.string("filepath")).filter(|s|!s.is_empty()).map(str::to_owned)
    } else { None }.map_or_else(||e.image_filepath(h),Ok)?;
    if v.int("source") == 2 {
        if let Some(range) = sequence_digits(&path) {
            let width = range.len();
            path.replace_range(range, &format!("{frame:0width$}"));
        }
    } else if v.int("source") == 6 {
        let tile = tile
            .filter(|&n| n >= 1001)
            .or_else(|| v.follow("tiles.first").map(|t| t.int("tile_number")))
            .unwrap_or(1001);
        path = ba_core::dom::media::image_udim_path(path,u32::try_from(tile).map_err(|_| ShimError::value("invalid UDIM number"))?);
    }
    Ok(path)
}
fn image_path(e: &NativeEngine, h: Handle, user: &Value) -> Rna<String> {
    let v = e.value(h)?;
    let frame = user["frame_current"]
        .as_i64()
        .unwrap_or_else(|| v.int("lastframe").max(1));
    let mut path = image_raw_path(e, h, frame, user["tile"].as_i64())?;
    if let Some(p) = path.strip_prefix("//") {
        let f = e.file_path();
        path = Path::new(&f)
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(p)
            .to_string_lossy()
            .into_owned();
    }
    Ok(path)
}
pub(in crate::native_script_ops) fn texture_preview(run: &mut Run<'_>, h: Handle) -> Rna<()> {
    let v = run.engine.value(h)?;
    let image = if v.int("type") == 8 {
        run.engine
            .ptr(h, "image")?
            .map(|image| {
                render::image_user_pixels(run, image, Some(v.int("iuser.framenr").max(1)), None)
            })
            .transpose()?
    } else {
        None
    };
    texture_preview_pixels(run.engine, h, image.as_deref())
}

pub(in crate::native_script_ops) fn texture_preview_pixels(
    engine: &mut NativeEngine, h: Handle, image: Option<&ba_core::dom::media::ImagePixels>,
) -> Rna<()> {
    let v = engine.value(h)?;
    let ty = v.int("type");
    let ramp = v.int("flag") & 1 != 0;
    let has_rgb = ramp
        || matches!(ty, 4 | 8)
        || ty == 1 && v.int("stype") == 1
        || ty == 12 && v.int("vn_coltype") != 0;
    let view = crate::native_assets_ops::image::display_view(
        engine.value(engine.active_scene()?)?,
        v.id_name(),
    )
    .map_err(|err| ShimError::value(err.message))?;
    if v.int("use_nodes") != 0 {
        let pixels = engine.texture_preview_rgba(h,None,128)?;
        let bytes = preview_texture_bytes(&view,pixels);
        return engine.apidata_store_asset_preview(h,&bytes);
    }
    let mut pixels = Vec::with_capacity(128 * 128 * 4);
    for y in 0..128 {
        for x in 0..128 {
            let mut rgba = engine.apidata_texture_eval(
                h,
                [x as f32 / 64. - 1., y as f32 / 64. - 1., 0.],
                image,
                if ty == 7 { legacy_random() } else { 0 },
            )?;
            if !has_rgb {
                let intensity = rgba[3];
                rgba[..3].fill(intensity);
            }
            rgba[3] = 1.;
            pixels.extend(rgba);
        }
    }
    engine.apidata_store_asset_preview(h,&preview_texture_bytes(&view,pixels))
}
fn preview_texture_bytes(view: &ba_imaging::view::DisplayView, mut pixels: Vec<f32>) -> Vec<u8> {
    view.apply_rgba(&mut pixels, false);
    pixels.into_iter().map(|p| (p.clamp(0.,1.)*255.).round() as u8).collect()
}

fn udim_output(path: &str, tile: i64) -> Option<String> {
    if path.contains("<UDIM>") || path.contains("<UVTILE>") {
        return Some(path.replace("<UDIM>", &tile.to_string()).replace(
            "<UVTILE>",
            &format!("u{}_v{}", (tile - 1001) % 10 + 1, (tile - 1001) / 10 + 1),
        ));
    }
    let mut out = path.to_owned();
    let digits = sequence_digits(path)?;
    if digits.len() != 4
        || !path[digits.clone()]
            .parse::<u32>()
            .is_ok_and(|n| (1001..=2000).contains(&n))
    {
        return None;
    }
    out.replace_range(digits, &tile.to_string());
    Some(out)
}
/// `Image.save` for the Python bridge: handle, unused scene slot, filepath.
pub(super) fn python_image_save(args: Vec<HostValue>) -> Host {
    step("Image.save", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        save_image(run, handle, "image_save", &args)?;
        Ok(HostValue::Undefined)
    })
}

fn save_image(run: &mut Run<'_>, h: Handle, op: &str, args: &[HostValue]) -> Rna<()> {
    use ba_core::dom::media::{encode_image_pixels, image_save_format_from_path};
    let render = op == "image_save_render";
    let original = run.engine.image_filepath(h)?;
    let raw = optional_text(args, 2)
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| original.clone());
    let absolute = crate::expand_path(&raw, &run.engine.file_path())
        .map_err(|err| ShimError::value(err.message))?;
    let path = Path::new(&absolute);
    let scene = if render {
        Some(match reference_of(run, args.get(3))? {
            Some(RnaRef::Record(s)) => s,
            _ => run.engine.active_scene()?,
        })
    } else {
        None
    };
    let render_format = scene
        .map(|scene| {
            run.engine
                .get_json(scene, "render.image_settings.file_format")
        })
        .transpose()?
        .and_then(|format| format.as_str().map(str::to_owned));
    let explicit = optional_text(args, 4);
    let fmt = render_format
        .as_deref()
        .or(explicit.as_deref())
        .or_else(|| image_save_format_from_path(path))
        .ok_or_else(|| ShimError::value("unknown image format"))?;
    let v = run.engine.value(h)?;
    let tiled = v.int("source") == 6;
    let save_copy = render || boolean(args, 6);
    if !save_copy {
        run.engine.apidata_check_image_writable(h)?;
    }
    let quality = args.get(5).and_then(|a| match a {
        HostValue::Number(n) if *n > 0. => Some(n.clamp(1., 100.) as u8),
        _ => None,
    });
    let mut outputs = Vec::new();
    for tile in v
        .list("tiles")
        .map(|t| Some(t.int("tile_number")))
        .take(if tiled { usize::MAX } else { 0 })
        .chain((!tiled).then_some(None))
    {
        let dest = if let Some(tile) = tile {
            udim_output(&absolute, tile)
                .ok_or_else(|| {
                    ShimError::value("saving a tiled image requires a UDIM/UVTILE path")
                })?
                .into()
        } else {
            path.to_path_buf()
        };
        let pixels = render::image_user_pixels(run, h, None, tile)?;
        let bytes = if let Some(scene) = scene {
            let source = v.string("colorspace_settings.name");
            let linear = source.starts_with("Linear") || pixels.depth > 32;
            let associated = v.int("alpha_mode") == 1;
            crate::native_assets_ops::image::encode_as_render(
                run.engine.value(scene)?,
                v.id_name(),
                std::sync::Arc::unwrap_or_clone(pixels),
                linear,
                associated,
                matches!(source, "Non-Color" | "Raw"),
                fmt,
                quality,
            )
            .map_err(|err| ShimError::value(err.message))?
        } else if fmt == "JPEG" && quality.is_some() {
            crate::native_assets_ops::image::encode_jpeg(&pixels, quality.unwrap())
                .map_err(ShimError::value)?
        } else {
            encode_image_pixels(fmt, &pixels)?
        };
        outputs.push(Output::bytes(dest, bytes));
    }
    let jail = std::sync::Arc::clone(&run.jail);
    let mut fs = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
    for output in &mut outputs {
        output.path = fs
            .destination(&output.path)
            .map_err(|err| ShimError::value(err.message))?;
    }
    fs.publish(outputs)
        .map_err(|err| ShimError::value(err.message))?;
    if !save_copy {
        if tiled {
            run.engine.set_image_filepath(h, &raw)?;
            run.engine.apidata_finish_tile_save(h)?;
        }
        run.engine.image_clear_dirty(h, false);
        run.touched = true;
    }
    Ok(())
}
