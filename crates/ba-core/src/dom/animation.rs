//! Real Blender action authoring for the native DOM.
//!
//! Keyframes live in the authored SDNA document as layered Blender 5.3
//! actions (slot, layer, keyframe strip, strip data, channel bag, F-Curve and
//! BezTriple array), with a fallback for legacy `bAction.curves` lists. The
//! evaluated BSG1 snapshot only sees the standard action data through the
//! blend bridge, so every edit here is real `.blend` animation data.

use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, unique_name};
use ba_blend::{Blend, Endian, Value, codec::BlockPayload};
use rayon::prelude::*;
use std::{borrow::Borrow, collections::HashSet, hash::{Hash, Hasher}};

#[path = "animation_author.rs"]
pub(super) mod author;
#[path = "animation_bake.rs"]
pub(super) mod bake;
mod bvh;
mod apimesh;
pub(super) mod pose_action;
mod handles;
use handles::fcurve_handles;

const DEFAULT_FRAME_START: f32 = -1_048_574.0;
const DEFAULT_FRAME_END: f32 = 1_048_574.0;

#[derive(Clone, Copy, Debug)]
struct KeyData {
    frame: f32,
    value: f32,
    handle_left: [f32; 2],
    handle_right: [f32; 2],
    interpolation: u8,
    handle_left_type: u8,
    handle_right_type: u8,
    f1: u8,
    f2: u8,
    f3: u8,
    key_type: u8,
    easing: u8,
    back: f32,
    amplitude: f32,
    period: f32,
}

impl KeyData {
    fn new(frame: f32, value: f32) -> Self {
        Self {
            frame,
            value,
            handle_left: [frame - 1.0, value],
            handle_right: [frame + 1.0, value],
            interpolation: 2,
            handle_left_type: 4,
            handle_right_type: 4,
            f1: 1,
            f2: 1,
            f3: 1,
            key_type: 0,
            easing: 0,
            back: 1.70158,
            amplitude: 0.8,
            period: 4.1,
        }
    }

    fn from_keyframe(key: &ba_blend::rig::Keyframe, point: Option<Value<'_>>) -> Self {
        Self {
            frame: key.frame,
            value: key.value,
            handle_left: key.handle_left,
            handle_right: key.handle_right,
            interpolation: key.interpolation,
            handle_left_type: key.handle_left_type,
            handle_right_type: key.handle_right_type,
            f1: point.map_or(1, |p| p.int("f1") as u8),
            f2: point.map_or(1, |p| p.int("f2") as u8),
            f3: point.map_or(1, |p| p.int("f3") as u8),
            key_type: point.map_or(0, |p| p.int("hide") as u8),
            easing: key.easing,
            back: key.back,
            amplitude: key.amplitude,
            period: key.period,
        }
    }
}

#[derive(Debug)]
struct CurveSpec {
    addr: u64,
    path_old: u64,
    bezt_old: u64,
    path: String,
    array_index: i32,
    keys: Vec<KeyData>,
}

struct Container {
    namespace_owner: u64,
    owner_key: Key,
    layered: bool,
    curves: Vec<CurveSpec>,
    alias_curves: HashSet<u64>,
}

struct NewCurve {
    key: Key,
    path_old: u64,
    bezt_old: u64,
}

#[derive(Default)]
pub(super) struct ActionReads {
    latest: std::sync::Mutex<Option<CachedAction>>,
}

struct CachedAction {
    revision: u64,
    action: std::sync::Arc<ba_blend::rig::Action>,
}

impl ActionReads {
    pub(super) fn get(&self, value: Value<'_>) -> Option<std::sync::Arc<ba_blend::rig::Action>> {
        let revision = value.file().id_revision(value.old());
        if let Some(revision) = revision
            && let Some(cached) = self.latest.lock().unwrap().as_ref()
            && cached.revision == revision && cached.action.old == value.old()
        {
            return Some(cached.action.clone());
        }
        let action = std::sync::Arc::new(ba_blend::rig::action(value)?);
        // Keep only the last parsed action, and reuse it only while its ID
        // and owned records have the same revision.
        if let Some(revision) = revision {
            *self.latest.lock().unwrap() = Some(CachedAction { revision, action: action.clone() });
        }
        Some(action)
    }
}

struct AnimOwner {
    namespace_owner: u64,
    target_key: Key,
    code: &'static str,
    idtype: u16,
    owner_name: String,
    adt_old: u64,
    action_old: u64,
    slot_handle: i32,
    action_path: String,
    bind_datablock: bool,
}

#[derive(Clone)]
struct SlotInfo {
    old: u64,
    handle: i32,
}

struct ChosenStripPlan {
    old: u64,
    strip_data_old: u64,
    channelbag_addrs: Vec<u64>,
}

struct LayeredPlan {
    action_is_new: bool,
    action_old: u64,
    idroot: i32,
    last_slot_handle: i32,
    slot_addrs: Vec<u64>,
    chosen_slot: Option<SlotInfo>,
    new_slot_handle: i32,
    layer_addrs: Vec<u64>,
    chosen_layer: Option<(u64, Vec<u64>)>,
    strip_data_addrs: Vec<u64>,
    chosen_strip: Option<ChosenStripPlan>,
    chosen_bag: Option<u64>,
    curves: Vec<CurveSpec>,
    alias_curves: HashSet<u64>,
}

fn has_schema(file: &Blend<'_>, ty: &str, fields: &[&str]) -> bool {
    let dna = file.dna();
    let Some(index) = dna.find(ty) else {
        return false;
    };
    fields.iter().all(|field| dna.field(index, field).is_some())
}

fn has_field(file: &Blend<'_>, ty: &str, field: &str) -> bool {
    has_schema(file, ty, &[field])
}

fn layered_supported(file: &Blend<'_>) -> bool {
    has_schema(
        file,
        "bAction",
        &[
            "slot_array",
            "slot_array_num",
            "layer_array",
            "layer_array_num",
            "strip_keyframe_data_array",
            "strip_keyframe_data_array_num",
        ],
    ) && has_schema(file, "ActionSlot", &["idtype", "handle"])
        && (has_field(file, "ActionSlot", "name") || has_field(file, "ActionSlot", "identifier"))
        && has_schema(file, "ActionLayer", &["strip_array", "strip_array_num"])
        && has_schema(file, "ActionStrip", &["strip_type", "data_index"])
        && has_schema(
            file,
            "ActionStripKeyframeData",
            &["channelbag_array", "channelbag_array_num"],
        )
        && has_schema(
            file,
            "ActionChannelBag",
            &["slot_handle", "fcurve_array", "fcurve_array_num"],
        )
        && has_schema(file, "FCurve", &["bezt", "totvert", "array_index"])
        && has_schema(file, "BezTriple", &["vec", "ipo"])
}

fn decode_ptr(bytes: &[u8], endian: Endian, width: usize) -> Option<u64> {
    match width {
        4 => Some(endian.u32(bytes.get(..4)?.try_into().ok()?) as u64),
        _ => Some(endian.u64(bytes.get(..8)?.try_into().ok()?)),
    }
}

fn encode_ptr(value: u64, endian: Endian, dst: &mut [u8]) {
    match (endian, dst.len()) {
        (Endian::Little, 4) => dst.copy_from_slice(&(value as u32).to_le_bytes()),
        (Endian::Big, 4) => dst.copy_from_slice(&(value as u32).to_be_bytes()),
        (Endian::Little, _) => dst.copy_from_slice(&value.to_le_bytes()),
        (Endian::Big, _) => dst.copy_from_slice(&value.to_be_bytes()),
    }
}

fn read_addr(e: &mut Edit<'_>, key: Key, field: &str) -> Result<u64> {
    let endian = e.file.header().endian;
    let width = e.file.header().pointer_size;
    let bytes = e.field(key, field)?;
    decode_ptr(bytes, endian, width)
        .ok_or_else(|| ShimError::invalid(format!("invalid pointer field {field}")))
}

/// Read a raw pointer array belonging to a file value (an ID or one of its
/// owned records). The array itself is an untyped DATA block.
pub(super) fn value_addr_array(file: &Blend<'_>, value: Value<'_>, field: &str, num_field: &str) -> Vec<u64> {
    let count = value.int(num_field);
    if count <= 0 {
        return Vec::new();
    }
    let Some(data) = value.data(field) else {
        return Vec::new();
    };
    let header = file.header();
    let width = header.pointer_size;
    data.chunks_exact(width)
        .take(count as usize)
        .filter_map(|chunk| decode_ptr(chunk, header.endian, width))
        .collect()
}

pub(super) fn write_ptr_array(
    e: &mut Edit<'_>,
    namespace_owner: u64,
    key: Key,
    ptr_field: &str,
    num_field: &str,
    addrs: &[u64],
) -> Result<()> {
    let header = e.file.header();
    let old_ptr = read_addr(e, key, ptr_field)?;
    let new_ptr = if addrs.is_empty() {
        0
    } else {
        let data = e.raw_zeroed(namespace_owner, addrs.len() * header.pointer_size)?;
        let bytes = e.bytes_mut(data)?;
        for (dst, &addr) in bytes.chunks_exact_mut(header.pointer_size).zip(addrs) {
            encode_ptr(addr, header.endian, dst);
        }
        data.old
    };
    e.ptr(key, ptr_field, new_ptr)?;
    e.int(key, num_field, addrs.len() as i64)?;
    if old_ptr != 0 && old_ptr != new_ptr {
        let _ = e.delete(Key::data(namespace_owner, old_ptr));
    }
    Ok(())
}

/// Write an inline character array or allocate a separate raw C string when
/// the SDNA field is a pointer. Returns the allocated address (or 0 inline).
pub(super) fn write_text_field(
    e: &mut Edit<'_>,
    namespace_owner: u64,
    key: Key,
    ty: &str,
    field: &str,
    value: &str,
) -> Result<u64> {
    if value.contains('\0') {
        return Err(ShimError::value("NUL in text field"));
    }
    let (pointer, size) = {
        let dna = e.file.dna();
        let index = dna
            .find(ty)
            .ok_or_else(|| ShimError::unsupported(format!("missing SDNA type {ty}")))?;
        let f = dna
            .field(index, field)
            .ok_or_else(|| ShimError::missing(format!("missing {ty}.{field}")))?;
        (f.pointer, f.size)
    };
    if pointer {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        let raw = e.raw(namespace_owner, &bytes)?;
        e.ptr(key, field, raw.old)?;
        return Ok(raw.old);
    }
    if size <= 1 {
        return Err(ShimError::range(format!("{ty}.{field} too small")));
    }
    let max = size - 1;
    let mut len = value.len().min(max);
    while len > 0 && !value.is_char_boundary(len) {
        len -= 1;
    }
    e.string(key, field, &value[..len])?;
    Ok(0)
}

pub(super) fn fcurve_path_field(file: &Blend<'_>) -> Result<&'static str> {
    if has_field(file, "FCurve", "rna_path") {
        Ok("rna_path")
    } else if has_field(file, "FCurve", "rna_path_ptr") {
        Ok("rna_path_ptr")
    } else {
        Err(ShimError::unsupported("FCurve has no RNA path field"))
    }
}

fn slot_name_field(file: &Blend<'_>) -> &'static str {
    if has_field(file, "ActionSlot", "name") {
        "name"
    } else {
        "identifier"
    }
}

#[derive(Clone, Copy)]
struct FieldOffset {
    offset: usize,
    size: usize,
}

fn decoded_keys<'a>(raw: Option<Value<'a>>, curve: &'a ba_blend::rig::FCurve) -> impl Iterator<Item = KeyData> + 'a {
    let mut points = raw.into_iter().flat_map(|v| v.array("bezt"));
    curve.keyframes.iter().map(move |key| KeyData::from_keyframe(key, points.next()))
}

#[derive(Clone, Copy)]
struct BezLayout {
    sdna: usize,
    size: usize,
    vec: FieldOffset,
    ipo: Option<FieldOffset>,
    h1: Option<FieldOffset>,
    h2: Option<FieldOffset>,
    f1: Option<FieldOffset>,
    f2: Option<FieldOffset>,
    f3: Option<FieldOffset>,
    key_type: Option<FieldOffset>,
    easing: Option<FieldOffset>,
    back: Option<FieldOffset>,
    amplitude: Option<FieldOffset>,
    period: Option<FieldOffset>,
}

fn bez_layout(file: &Blend<'_>) -> Result<BezLayout> {
    let dna = file.dna();
    let index = dna
        .find("BezTriple")
        .ok_or_else(|| ShimError::unsupported("missing BezTriple SDNA"))?;
    let structure = dna
        .structure(index)
        .ok_or_else(|| ShimError::unsupported("invalid BezTriple SDNA"))?;
    let get = |name: &str| {
        dna.field(index, name).map(|field| FieldOffset {
            offset: field.offset,
            size: field.size,
        })
    };
    let vec = get("vec").ok_or_else(|| ShimError::unsupported("BezTriple has no vec"))?;
    if vec.size != 36 {
        return Err(ShimError::unsupported("unexpected BezTriple vec layout"));
    }
    Ok(BezLayout {
        sdna: index,
        size: structure.size,
        vec,
        ipo: get("ipo"),
        h1: get("h1"),
        h2: get("h2"),
        f1: get("f1"),
        f2: get("f2"),
        f3: get("f3"),
        key_type: get("hide"),
        easing: get("easing"),
        back: get("back"),
        amplitude: get("amplitude"),
        period: get("period"),
    })
}

fn put_uint(dst: &mut [u8], offset: usize, size: usize, value: u64, endian: Endian) -> Result<()> {
    let end = offset
        .checked_add(size)
        .ok_or_else(|| ShimError::invalid("field offset overflow"))?;
    let slot = dst
        .get_mut(offset..end)
        .ok_or_else(|| ShimError::invalid("field outside block"))?;
    match endian {
        Endian::Little => slot.copy_from_slice(&value.to_le_bytes()[..size]),
        Endian::Big => slot.copy_from_slice(&value.to_be_bytes()[8 - size..]),
    }
    Ok(())
}

pub(super) fn put_f32(dst: &mut [u8], offset: usize, value: f32, endian: Endian) -> Result<()> {
    put_uint(dst, offset, 4, u64::from(value.to_bits()), endian)
}

#[derive(Clone, Copy)]
enum BezColumn {
    Vector(usize, bool),
    Float(FieldOffset, bool),
    Byte(FieldOffset, bool),
}

impl BezColumn {
    fn from_attr(layout: &BezLayout, attr: &str) -> Result<Self> {
        use BezColumn::*;
        let column = match attr {
            "co" | "co_ui" => Some(Vector(layout.vec.offset + 12, attr == "co_ui")),
            "handle_left" => Some(Vector(layout.vec.offset, false)),
            "handle_right" => Some(Vector(layout.vec.offset + 24, false)),
            "back" => layout.back.map(|f| Float(f, false)),
            "amplitude" => layout.amplitude.map(|f| Float(f, true)),
            "period" => layout.period.map(|f| Float(f, false)),
            "select_left_handle" => layout.f1.map(|f| Byte(f, true)),
            "select_control_point" => layout.f2.map(|f| Byte(f, true)),
            "select_right_handle" => layout.f3.map(|f| Byte(f, true)),
            "handle_left_type" => layout.h1.map(|f| Byte(f, false)),
            "handle_right_type" => layout.h2.map(|f| Byte(f, false)),
            "interpolation" => layout.ipo.map(|f| Byte(f, false)),
            "easing" => layout.easing.map(|f| Byte(f, false)),
            "type" => layout.key_type.map(|f| Byte(f, false)),
            _ => None,
        };
        column.ok_or_else(|| ShimError::rna_type(format!("elements have no attribute {attr:?}")))
    }

    fn width(self) -> usize { if matches!(self, Self::Vector(..)) { 2 } else { 1 } }

    fn read(self, row: &[u8], endian: Endian, i: usize) -> f32 {
        let float = |at| endian.f32(row[at..at + 4].try_into().unwrap());
        match self {
            Self::Vector(offset, _) => float(offset + 4 * i),
            Self::Float(field, _) => float(field.offset),
            Self::Byte(field, mask) => {
                let at = field.offset + if endian == Endian::Big { field.size - 1 } else { 0 };
                f32::from(if mask { row[at] & 1 } else { row[at] })
            }
        }
    }

    fn write(self, row: &mut [u8], endian: Endian, values: &[f32]) -> Result<()> {
        match self {
            Self::Vector(offset, handles) => {
                for (i, &value) in values.iter().enumerate() {
                    let at = offset + 4 * i;
                    if handles {
                        let delta = value - self.read(row, endian, i);
                        for handle in [at - 12, at + 12] {
                            let old = endian.f32(row[handle..handle + 4].try_into().unwrap());
                            put_f32(row, handle, old + delta, endian)?;
                        }
                    }
                    put_f32(row, at, value, endian)?;
                }
                Ok(())
            }
            Self::Float(field, positive) => {
                put_f32(row, field.offset, if positive { values[0].max(0.) } else { values[0] }, endian)
            }
            Self::Byte(field, mask) => {
                let at = field.offset + if endian == Endian::Big { field.size - 1 } else { 0 };
                if mask { row[at] = (row[at] & !1) | u8::from(values[0] != 0.); }
                else { row[at] = values[0] as i32 as u8; }
                Ok(())
            }
        }
    }
}

fn put_optional_uint(
    dst: &mut [u8],
    base: usize,
    field: Option<FieldOffset>,
    value: u64,
    endian: Endian,
) -> Result<()> {
    if let Some(field) = field {
        put_uint(dst, base + field.offset, field.size, value, endian)?;
    }
    Ok(())
}

fn is_auto_handle(ty: u8) -> bool {
    matches!(ty, 1 | 4)
}

fn create_bezts(e: &mut Edit<'_>, namespace_owner: u64, keys: &[KeyData]) -> Result<Key> {
    create_bezts_for(e, namespace_owner, keys, true, false, true)
}

/// `create_bezts` for a curve whose handle settings differ from a new curve's.
fn create_bezts_for(
    e: &mut Edit<'_>, namespace_owner: u64, keys: &[KeyData], smoothing: bool, cycle: bool, constant: bool,
) -> Result<Key> {
    let (layout, payload) = encode_bezts(|| bez_layout(e.file), e.file.header().endian, keys, smoothing, cycle, constant)?;
    e.add_shared_data(namespace_owner, layout.sdna, keys.len(), payload.into())
}

fn encode_bezts(
    layout: impl FnOnce() -> Result<BezLayout>, endian: Endian, keys: &[KeyData],
    smoothing: bool, cycle: bool, constant: bool,
) -> Result<(BezLayout, Vec<u8>)> {
    if keys.is_empty() {
        return Err(ShimError::range("invalid keyframe count"));
    }
    if keys.iter().any(|k| {
        !k.frame.is_finite()
            || !k.value.is_finite()
            || !k.back.is_finite()
            || !k.amplitude.is_finite()
            || !k.period.is_finite()
    }) {
        return Err(ShimError::value("non-finite keyframe"));
    }
    let layout = layout()?;
    Ok((layout, write_bezts(layout, endian, keys, smoothing, cycle, constant, None)?))
}

fn write_bezts(
    layout: BezLayout, endian: Endian, keys: &[KeyData],
    smoothing: bool, cycle: bool, constant: bool, template: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let len = layout.size.checked_mul(keys.len()).ok_or_else(|| ShimError::range("block size overflow"))?;
    if i64::try_from(len).is_err() || i64::try_from(keys.len()).is_err() {
        return Err(ShimError::range("invalid block size"));
    }
    let mut payload = Vec::new();
    payload.try_reserve_exact(len).map_err(|_| ShimError::range("out of memory allocating block"))?;
    if template.is_none() {
        payload.resize(len, 0);
    }
    let handles = fcurve_handles(keys, smoothing, cycle, constant);
    for (i, key) in keys.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|j| keys.get(j));
        let next = keys.get(i + 1);
        let dx0 = prev.map_or_else(
            || next.map_or(1.0, |q| q.frame - key.frame),
            |q| key.frame - q.frame,
        );
        let dx1 = next.map_or(dx0, |q| q.frame - key.frame);
        if dx0 < 0.0 || dx1 < 0.0 {
            return Err(ShimError::range("unordered keyframes"));
        }
        if let Some(row) = template {
            payload.extend_from_slice(row);
        }
        let row = &mut payload[i * layout.size..][..layout.size];
        let [left, right] = handles[i];
        let coords = [
            left[0], left[1], 0.0, key.frame, key.value, 0.0, right[0], right[1], 0.0,
        ];
        let at = layout.vec.offset;
        let end = at.checked_add(36).ok_or_else(|| ShimError::invalid("field offset overflow"))?;
        let destination = row.get_mut(at..end).ok_or_else(|| ShimError::invalid("field outside block"))?;
        if matches!(endian, Endian::Little) == cfg!(target_endian = "little") {
            destination.copy_from_slice(bytemuck::cast_slice(&coords));
        } else {
            for (slot, value) in destination.chunks_exact_mut(4).zip(coords) {
                let encoded = match endian {
                    Endian::Little => value.to_le_bytes(),
                    Endian::Big => value.to_be_bytes(),
                };
                slot.copy_from_slice(&encoded);
            }
        }
        if template.is_none() {
            write_bezt_metadata(row, layout, key, endian)?;
        }
    }
    Ok(payload)
}

fn write_bezt_metadata(row: &mut [u8], layout: BezLayout, key: &KeyData, endian: Endian) -> Result<()> {
    for (field, value) in [
        (layout.ipo, key.interpolation), (layout.h1, key.handle_left_type),
        (layout.h2, key.handle_right_type), (layout.f1, key.f1), (layout.f2, key.f2), (layout.f3, key.f3),
        (layout.key_type, key.key_type), (layout.easing, key.easing),
    ] {
        put_optional_uint(row, 0, field, u64::from(value), endian)?;
    }
    for (field, value) in [
        (layout.back, key.back), (layout.amplitude, key.amplitude), (layout.period, key.period),
    ] {
        if let Some(field) = field {
            put_f32(row, field.offset, value, endian)?;
        }
    }
    Ok(())
}

/// A run of ascending inserts on existing curves. Store key data, not another
/// full serialized BezTriple array at every edit. Only the final arrays survive.
pub(super) struct PendingKeyframes {
    handle: Handle,
    path: String,
    index: i32,
    owner: AnimOwner,
    container: Container,
    curves: Vec<usize>,
    covers_sample: bool,
    calls: usize,
    last_frame: f32,
}

fn render_curve_flags(path: &str) -> i64 {
    const INTEGER: i64 = 1 << 11;
    const DISCRETE: i64 = 1 << 12;
    match path {
        "render.motion_blur_position" => INTEGER | DISCRETE,
        "cycles.samples" => INTEGER,
        _ => 0,
    }
}

/// Reuse immutable BezTriple bytes while appending a batch of independent curves.
#[derive(Default)]
pub struct BakedFcurveKeys(HashSet<SharedKeyBytes>);

#[derive(PartialEq)]
struct SharedKeyBytes(BlockPayload);

impl Eq for SharedKeyBytes {}

impl Borrow<[u8]> for SharedKeyBytes {
    fn borrow(&self) -> &[u8] {
        &self.0
    }
}

impl Hash for SharedKeyBytes {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0[..].hash(state);
    }
}

impl BakedFcurveKeys {
    fn share(&mut self, bytes: Vec<u8>) -> BlockPayload {
        if let Some(keys) = self.0.get(bytes.as_slice()) {
            return keys.0.clone();
        }
        let keys = BlockPayload::from(bytes);
        self.0.insert(SharedKeyBytes(keys.clone()));
        keys
    }
}

fn create_fcurve(
    e: &mut Edit<'_>,
    namespace_owner: u64,
    path: &str,
    array_index: i32,
    keys: &[KeyData],
) -> Result<NewCurve> {
    let path_field = fcurve_path_field(e.file)?;
    let bezt_old = if keys.is_empty() { 0 } else { create_bezts(e, namespace_owner, keys)?.old };
    write_new_fcurve(e, namespace_owner, path, path_field, array_index, keys.len(), bezt_old)
}

fn write_new_fcurve(
    e: &mut Edit<'_>, namespace_owner: u64, path: &str, path_field: &str,
    array_index: i32, count: usize, bezt_old: u64,
) -> Result<NewCurve> {
    let curve = e.add(namespace_owner, "FCurve", 1)?;
    let path_old = write_text_field(e, namespace_owner, curve, "FCurve", path_field, path)?;
    e.ptr(curve, "bezt", bezt_old)?;
    e.int(curve, "totvert", count as i64)?;
    e.int(curve, "array_index", i64::from(array_index))?;
    if has_field(e.file, "FCurve", "flag") {
        e.int(curve, "flag", 7 | render_curve_flags(path))?;
    }
    if has_field(e.file, "FCurve", "auto_smoothing") {
        e.int(curve, "auto_smoothing", 1)?;
    }
    Ok(NewCurve {
        key: curve,
        path_old,
        bezt_old,
    })
}

// A fresh layered action links a pointer array, so the finished curves and
// paths do not have to be addressable through Edit's staged record maps.
struct CurveBatch {
    sdna: usize,
    size: usize,
    path: usize,
    bezt: usize,
    count: usize,
    index: usize,
    flag: Option<FieldOffset>,
    smoothing: Option<usize>,
}

impl CurveBatch {
    fn layout(file: &Blend<'_>, path: &str) -> Option<Self> {
        let dna = file.dna();
        let sdna = dna.find("FCurve")?;
        let size = dna.structure(sdna)?.size;
        let field = |name: &str, width, pointer| {
            let field = dna.field(sdna, name)?;
            (field.pointer == pointer && field.size == width && field.count == 1
                && field.offset.checked_add(width)? <= size).then_some(field.offset)
        };
        let flag = match dna.field(sdna, "flag") {
            Some(f) if matches!(f.size, 2 | 4 | 8) => {
                Some(FieldOffset { offset: field("flag", f.size, false)?, size: f.size })
            }
            Some(_) => return None,
            None => None,
        };
        let smoothing = if dna.field(sdna, "auto_smoothing").is_some() {
            Some(field("auto_smoothing", 1, false)?)
        } else {
            None
        };
        if file.header().endian != Endian::Little || file.header().pointer_size != 8 {
            return None;
        }
        Some(Self {
            sdna, size,
            path: field(path, 8, true)?,
            bezt: field("bezt", 8, true)?,
            count: field("totvert", 4, false)?,
            index: field("array_index", 4, false)?,
            flag,
            smoothing,
        })
    }

    fn append(
        &self, edit: &mut Edit<'_>, owner: u64, bez: usize,
        columns: impl Iterator<Item = Result<(usize, usize, Vec<u8>)>>,
        paths: impl Iterator<Item = impl AsRef<str>>,
        addrs: &mut Vec<u64>,
    ) -> Result<()> {
        let mut blocks = Vec::new();
        let mut next = edit.next_address();
        for (column, path) in columns.zip(paths) {
            let (component, count, payload) = column?;
            let path = path.as_ref();
            let end = next.checked_add(24).ok_or_else(|| ShimError::range("address space exhausted"))?;
            let mut curve = vec![0; self.size];
            curve[self.path..][..8].copy_from_slice(&(next + 16).to_le_bytes());
            curve[self.bezt..][..8].copy_from_slice(&next.to_le_bytes());
            let count_field = u32::try_from(count).map_err(|_| ShimError::range("integer outside totvert"))?;
            curve[self.count..][..4].copy_from_slice(&count_field.to_le_bytes());
            curve[self.index..][..4].copy_from_slice(&(component as u32).to_le_bytes());
            if let Some(flag) = self.flag {
                curve[flag.offset..][..flag.size].copy_from_slice(&(7 | render_curve_flags(path)).to_le_bytes()[..flag.size]);
            }
            if let Some(smoothing) = self.smoothing {
                curve[smoothing] = 1;
            }
            let mut text = vec![0; (path.len() + 1).next_multiple_of(4)];
            text[..path.len()].copy_from_slice(path.as_bytes());
            blocks.extend([(bez, count, payload.into()), (self.sdna, 1, curve.into()), (0, 1, text.into())]);
            addrs.push(next + 8);
            next = end;
        }
        edit.append_data_columns(owner, blocks.into_iter())?;
        Ok(())
    }
}

fn update_fcurve(e: &mut Edit<'_>, namespace_owner: u64, curve: &mut CurveSpec) -> Result<()> {
    let key = Key::data(namespace_owner, curve.addr);
    // Staged records read as before this edit, which leaves the handle settings alone.
    let raw = e.value(key)?;
    let bezt = create_bezts_for(
        e, namespace_owner, &curve.keys,
        raw.int("auto_smoothing") != 0, author::cycle_kind(raw) != 0, raw.int("extend") == 0,
    )?;
    e.ptr(key, "bezt", bezt.old)?;
    e.int(key, "totvert", curve.keys.len() as i64)?;
    if curve.bezt_old != 0 {
        let _ = e.delete(Key::data(namespace_owner, curve.bezt_old));
    }
    curve.bezt_old = bezt.old;
    Ok(())
}

fn insert_key(keys: &mut Vec<KeyData>, key: KeyData) {
    if keys.last().is_none_or(|last| last.frame < key.frame) {
        keys.push(key);
        return;
    }
    let index = keys.partition_point(|k| k.frame != key.frame && k.frame.total_cmp(&key.frame).is_lt());
    if let Some(existing) = keys.get_mut(index).filter(|k| k.frame == key.frame) {
        // `replace_bezt_keyframe_ypos`: the handles move with the value and take its selection.
        let dy = key.value - existing.value;
        existing.handle_left[1] += dy;
        existing.handle_right[1] += dy;
        existing.value = key.value;
        (existing.f1, existing.f2, existing.f3) = (key.f1, key.f2, key.f3);
        if key.interpolation == 0 {
            existing.interpolation = 0;
        }
    } else {
        keys.insert(index, key);
    }
}

fn curve_matches(curve_index: i32, wanted: i32) -> bool {
    wanted == -1 || curve_index == wanted || (wanted == 0 && curve_index == -1)
}

fn upsert_curve(
    e: &mut Edit<'_>,
    container: &mut Container,
    path: &str,
    array_index: i32,
    key: KeyData,
) -> Result<()> {
    if let Some(index) = container
        .curves
        .iter()
        .position(|curve| curve.path == path && curve_matches(curve.array_index, array_index))
    {
        let curve = &mut container.curves[index];
        insert_key(&mut curve.keys, key);
        update_fcurve(e, container.namespace_owner, curve)?;
        let flags = render_curve_flags(path);
        if flags != 0 {
            let key = Key::data(container.namespace_owner, curve.addr);
            let old = e.value(key)?.int("flag");
            e.int(key, "flag", old | flags)?;
        }
    } else {
        let keys = vec![key];
        let curve = create_fcurve(e, container.namespace_owner, path, array_index, &keys)?;
        if !container.layered {
            e.push(container.owner_key, "curves", curve.key)?;
        }
        container.curves.push(CurveSpec {
            addr: curve.key.old,
            path_old: curve.path_old,
            bezt_old: curve.bezt_old,
            path: path.to_owned(),
            array_index,
            keys,
        });
    }
    Ok(())
}

const FMODIFIER_TYPE_CYCLES: i64 = 4;

/// Repeat a curve after its last key, or no longer.
fn set_repeating(e: &mut Edit<'_>, namespace_owner: u64, curve: u64, repeat: bool) -> Result<()> {
    let key = Key::data(namespace_owner, curve);
    let file = e.file;
    // A curve added in this edit has no authored modifiers to remove.
    if let Some(authored) = file.get(curve) {
        for modifier in authored.list("modifiers").filter(|m| m.int("type") == FMODIFIER_TYPE_CYCLES) {
            let modifier_key = Key::data(namespace_owner, modifier.old());
            e.unlink(key, "modifiers", modifier_key)?;
            e.delete(modifier_key)?;
            let data = modifier.ptr("data");
            if data != 0 {
                e.delete(Key::data(namespace_owner, data))?;
            }
        }
    }
    if repeat {
        let data = e.add(namespace_owner, "FMod_Cycles", 1)?;
        e.int(data, "after_mode", 1)?; // FCM_EXTRAPOLATE_CYCLIC
        let modifier = e.add(namespace_owner, "FModifier", 1)?;
        e.int(modifier, "type", FMODIFIER_TYPE_CYCLES)?;
        e.floats(modifier, "influence", &[1.])?;
        e.ptr(modifier, "data", data.old)?;
        // Cycles affects evaluation only when it is first in the stack.
        e.prepend(key, "modifiers", modifier)?;
    }
    Ok(())
}

/// Add linear (or held, for discrete properties) keys to one component.
/// `keys` are (frame, value) in rising frame order, one per frame.
/// With `replace`, they become the curve's only keys.
fn upsert_curve_keys(
    e: &mut Edit<'_>,
    container: &mut Container,
    path: &str,
    array_index: i32,
    keys: &[(f32, f32)],
    discrete: bool,
    replace: bool,
) -> Result<()> {
    let keys = keys.iter().map(|&(frame, value)| KeyData {
        interpolation: u8::from(!discrete),
        ..KeyData::new(frame, value)
    }).collect();
    insert_curve_keys(e, container, path, array_index, keys, replace)
}

fn insert_curve_keys(
    e: &mut Edit<'_>,
    container: &mut Container,
    path: &str,
    array_index: i32,
    keys: Vec<KeyData>,
    replace: bool,
) -> Result<()> {
    if let Some(index) = container
        .curves
        .iter()
        .position(|curve| curve.path == path && curve_matches(curve.array_index, array_index))
    {
        let curve = &mut container.curves[index];
        if replace {
            curve.keys = keys;
        } else {
            curve.keys.retain(|old| !keys.iter().any(|key| key.frame == old.frame));
            curve.keys.extend(keys);
            curve.keys.sort_by(|a, b| a.frame.total_cmp(&b.frame));
        }
        update_fcurve(e, container.namespace_owner, curve)?;
    } else {
        let curve = create_fcurve(e, container.namespace_owner, path, array_index, &keys)?;
        if !container.layered {
            e.push(container.owner_key, "curves", curve.key)?;
        }
        container.curves.push(CurveSpec {
            addr: curve.key.old,
            path_old: curve.path_old,
            bezt_old: curve.bezt_old,
            path: path.to_owned(),
            array_index,
            keys,
        });
    }
    Ok(())
}
fn read_edit_int(e: &mut Edit<'_>, key: Key, field: &str) -> Result<i64> {
    let endian = e.file.header().endian;
    let bytes = e.field(key, field)?;
    let len = bytes.len();
    if len > 8 {
        return Err(ShimError::invalid("integer field too wide"));
    }
    let mut buf = [0u8; 8];
    buf[..len].copy_from_slice(bytes);
    Ok(match (endian, len) {
        (Endian::Little, 1) => i64::from(buf[0] as i8),
        (Endian::Little, 2) => i64::from(i16::from_le_bytes([buf[0], buf[1]])),
        (Endian::Little, 4) => i64::from(i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])),
        (Endian::Little, 8) => i64::from_le_bytes(buf),
        (Endian::Big, 1) => i64::from(buf[0] as i8),
        (Endian::Big, 2) => i64::from(i16::from_be_bytes([buf[0], buf[1]])),
        (Endian::Big, 4) => i64::from(i32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]])),
        (Endian::Big, 8) => i64::from_be_bytes(buf),
        _ => return Err(ShimError::invalid("invalid integer field width")),
    })
}

fn read_edit_ptr(e: &mut Edit<'_>, key: Key, field: &str) -> Result<u64> {
    let endian = e.file.header().endian;
    let width = e.file.header().pointer_size;
    let bytes = e.field(key, field)?;
    decode_ptr(bytes, endian, width)
        .ok_or_else(|| ShimError::invalid(format!("invalid pointer field {field}")))
}

fn update_channel_bag_groups(
    e: &mut Edit<'_>,
    bag_key: Key,
    namespace_owner: u64,
    removed_idx: usize,
) -> Result<()> {
    let group_addrs = {
        let bag = e.value(bag_key)?;
        value_addr_array(e.file, bag, "group_array", "group_array_num")
    };
    let removed = removed_idx as i64;
    for group_old in group_addrs {
        let group_key = Key::data(namespace_owner, group_old);
        let start = read_edit_int(e, group_key, "fcurve_range_start")?;
        let length = read_edit_int(e, group_key, "fcurve_range_length")?;
        if start <= removed && removed < start + length {
            e.int(group_key, "fcurve_range_length", length - 1)?;
        } else if start > removed {
            e.int(group_key, "fcurve_range_start", start - 1)?;
        }
    }
    Ok(())
}

fn update_legacy_groups_on_unlink(
    e: &mut Edit<'_>,
    namespace_owner: u64,
    curve_old: u64,
) -> Result<()> {
    let action = e.value(Key::id(namespace_owner))?;
    if action.ty() != "bAction" {
        return Ok(());
    }
    let group_addrs: Vec<u64> = action.list("groups").map(|group| group.old()).collect();
    if group_addrs.is_empty() {
        return Ok(());
    }
    let curve_key = Key::data(namespace_owner, curve_old);
    let prev = read_edit_ptr(e, curve_key, "prev")?;
    let next = read_edit_ptr(e, curve_key, "next")?;
    for group_old in group_addrs {
        let group_key = Key::data(namespace_owner, group_old);
        let first = read_edit_ptr(e, group_key, "channels.first")?;
        let last = read_edit_ptr(e, group_key, "channels.last")?;
        if first == curve_old && last == curve_old {
            e.ptr(group_key, "channels.first", 0)?;
            e.ptr(group_key, "channels.last", 0)?;
        } else if first == curve_old {
            e.ptr(group_key, "channels.first", next)?;
        } else if last == curve_old {
            e.ptr(group_key, "channels.last", prev)?;
        }
    }
    Ok(())
}

fn delete_curve_children(e: &mut Edit<'_>, namespace_owner: u64, key: Key) -> Result<()> {
    let value = e.value(key)?;
    let fpt = value.ptr("fpt");
    if fpt != 0 {
        let _ = e.delete(Key::data(namespace_owner, fpt));
    }
    let modifiers: Vec<_> = value.list("modifiers").map(Value::old).collect();
    for modifier_old in modifiers {
        author::delete_modifier(e, Key::data(namespace_owner, modifier_old))?;
    }
    Ok(())
}

fn delete_curve_blocks(
    e: &mut Edit<'_>,
    namespace_owner: u64,
    layered: bool,
    aliased: bool,
    addr: u64,
    bezt_old: u64,
    path_old: u64,
) -> Result<()> {
    let key = Key::data(namespace_owner, addr);
    if !layered || aliased {
        update_legacy_groups_on_unlink(e, namespace_owner, addr)?;
        e.unlink(Key::id(namespace_owner), "curves", key)?;
    }
    delete_curve_children(e, namespace_owner, key)?;
    if bezt_old != 0 {
        let _ = e.delete(Key::data(namespace_owner, bezt_old));
    }
    if path_old != 0 {
        let _ = e.delete(Key::data(namespace_owner, path_old));
    }
    e.delete(key)?;
    Ok(())
}

fn delete_keys(
    e: &mut Edit<'_>,
    container: &mut Container,
    path: &str,
    array_index: i32,
    frame: f32,
) -> Result<bool> {
    let mut removed = false;
    let mut index = 0;
    while index < container.curves.len() {
        let matches = container.curves[index].path == path
            && curve_matches(container.curves[index].array_index, array_index);
        if !matches {
            index += 1;
            continue;
        }
        let before = container.curves[index].keys.len();
        container.curves[index]
            .keys
            .retain(|key| key.frame != frame);
        if container.curves[index].keys.len() == before {
            index += 1;
            continue;
        }
        removed = true;
        if container.curves[index].keys.is_empty() {
            let curve = container.curves.remove(index);
            if container.layered {
                update_channel_bag_groups(
                    e,
                    container.owner_key,
                    container.namespace_owner,
                    index,
                )?;
            }
            delete_curve_blocks(
                e,
                container.namespace_owner,
                container.layered,
                container.alias_curves.contains(&curve.addr),
                curve.addr,
                curve.bezt_old,
                curve.path_old,
            )?;
        } else {
            update_fcurve(e, container.namespace_owner, &mut container.curves[index])?;
            index += 1;
        }
    }
    Ok(removed)
}

fn extend_channel_group(
    e: &mut Edit<'_>,
    bag: Key,
    first_new: usize,
    curves: impl ExactSizeIterator<Item = u64>,
    name: &str,
) -> Result<usize> {
    let count = curves.len();
    let mut groups = bag.value(e.file).map_or_else(
        |_| Vec::new(),
        |value| value_addr_array(e.file, value, "group_array", "group_array_num"),
    );
    let mut at = 0;
    let mut matched = None;
    for (index, &old) in groups.iter().enumerate() {
        let key = Key::data(bag.owner, old);
        let group = e.value(key)?;
        let len=read_edit_int(e,key,"fcurve_range_length")?;
        at += len;
        if group.string("name") == name {
            matched = Some(index);
            e.int(key, "fcurve_range_length", len + count as i64)?;
            break;
        }
    }
    let group = if let Some(index) = matched {
        for &old in &groups[index + 1..] {
            let key = Key::data(bag.owner, old);
            let start = read_edit_int(e, key, "fcurve_range_start")?;
            e.int(key, "fcurve_range_start", start + count as i64)?;
        }
        Key::data(bag.owner, groups[index])
    } else {
        let key = e.add(bag.owner, "bActionGroup", 1)?;
        e.string(key, "name", name)?;
        e.ptr(key, "channel_bag", bag.old)?;
        e.int(key, "flag", 1)?;
        e.int(key, "fcurve_range_start", at)?;
        e.int(key, "fcurve_range_length", count as i64)?;
        groups.push(key.old);
        write_ptr_array(e, bag.owner, bag, "group_array", "group_array_num", &groups)?;
        key
    };
    let at = usize::try_from(at).ok().filter(|&at| at <= first_new)
        .ok_or_else(|| ShimError::invalid("invalid channel group range"))?;
    for curve in curves {
        e.ptr(Key::data(bag.owner, curve), "grp", group.old)?;
    }
    Ok(at)
}

fn finalize_container(e: &mut Edit<'_>, container: &Container) -> Result<()> {
    if container.layered {
        let addrs: Vec<u64> = container.curves.iter().map(|curve| curve.addr).collect();
        write_ptr_array(
            e,
            container.namespace_owner,
            container.owner_key,
            "fcurve_array",
            "fcurve_array_num",
            &addrs,
        )?;
    }
    Ok(())
}

fn curve_spec_from_file(
    action_value: Value<'_>,
    curve: &ba_blend::rig::FCurve,
    path_field: &str,
) -> CurveSpec {
    let (path_old, bezt_old) = action_value
        .get(curve.old)
        .map_or((0, 0), |value| (value.ptr(path_field), value.ptr("bezt")));
    CurveSpec {
        addr: curve.old,
        path_old,
        bezt_old,
        path: curve.rna_path.clone(),
        array_index: curve.array_index,
        keys: decoded_keys(action_value.get(curve.old), curve).collect(),
    }
}

fn plan_layered(
    file: &Blend<'_>,
    action: Option<(Value<'_>, &ba_blend::rig::Action)>,
    slot_hint: i32,
    code: &str,
    owner_name: &str,
) -> Result<LayeredPlan> {
    let Some((action_value, parsed)) = action else {
        return Ok(LayeredPlan {
            action_is_new: true,
            action_old: 0,
            idroot: 0,
            last_slot_handle: 0,
            slot_addrs: Vec::new(),
            chosen_slot: None,
            new_slot_handle: 1,
            layer_addrs: Vec::new(),
            chosen_layer: None,
            strip_data_addrs: Vec::new(),
            chosen_strip: None,
            chosen_bag: None,
            curves: Vec::new(),
            alias_curves: HashSet::new(),
        });
    };
    let action_old = action_value.old();
    let path_field = fcurve_path_field(file)?;
    let slot_addrs = value_addr_array(file, action_value, "slot_array", "slot_array_num");
    let layer_addrs = value_addr_array(file, action_value, "layer_array", "layer_array_num");
    let strip_data_addrs = value_addr_array(
        file,
        action_value,
        "strip_keyframe_data_array",
        "strip_keyframe_data_array_num",
    );
    let alias_curves: HashSet<u64> = action_value.list("curves").map(|v| v.old()).collect();
    let desired = format!("{code}{owner_name}");
    let chosen_slot = if slot_hint != 0 {
        parsed
            .slots
            .iter()
            .find(|slot| slot.handle == slot_hint)
    } else {
        None
    }
    .or_else(|| {
        parsed.slots.iter().find(|slot| slot.name == desired)
    });
    let last_slot_handle = action_value.int("last_slot_handle") as i32;
    let max_handle = parsed
        .slots
        .iter()
        .map(|slot| slot.handle)
        .max()
        .unwrap_or(0);
    let new_slot_handle = last_slot_handle.max(max_handle).max(0).saturating_add(1);
    let handle_for_bag = chosen_slot
        .as_ref()
        .map_or(new_slot_handle, |slot| slot.handle);

    let chosen_layer_parsed = parsed
        .layers
        .iter()
        .find(|layer| {
            layer.strips.iter().any(|strip| {
                strip.strip_type == 0
                    && strip.data_index >= 0
                    && (strip.data_index as usize) < strip_data_addrs.len()
            })
        })
        .or_else(|| parsed.layers.first());
    let mut chosen_layer = None;
    let mut chosen_strip = None;
    let mut chosen_bag = None;
    let mut curves = Vec::new();
    if let Some(layer) = chosen_layer_parsed {
        let layer_value = action_value
            .get(layer.old)
            .ok_or_else(|| ShimError::invalid("missing action layer"))?;
        let strip_addrs = value_addr_array(file, layer_value, "strip_array", "strip_array_num");
        chosen_layer = Some((layer.old, strip_addrs));
        if let Some(strip) = layer.strips.iter().find(|strip| {
            strip.strip_type == 0
                && strip.data_index >= 0
                && (strip.data_index as usize) < strip_data_addrs.len()
        }) {
            let strip_data_old = strip_data_addrs[strip.data_index as usize];
            let strip_data_value = action_value
                .get(strip_data_old)
                .ok_or_else(|| ShimError::invalid("missing strip keyframe data"))?;
            let channelbag_addrs = value_addr_array(
                file,
                strip_data_value,
                "channelbag_array",
                "channelbag_array_num",
            );
            if let Some(bag) = strip
                .channelbags
                .iter()
                .find(|bag| bag.slot_handle == handle_for_bag)
            {
                chosen_bag = Some(bag.old);
                curves = bag
                    .fcurves
                    .iter()
                    .map(|curve| curve_spec_from_file(action_value, curve, path_field))
                    .collect();
            }
            chosen_strip = Some(ChosenStripPlan {
                old: strip.old,
                strip_data_old,
                channelbag_addrs,
            });
        }
    }
    Ok(LayeredPlan {
        action_is_new: false,
        action_old,
        idroot: action_value.int("idroot") as i32,
        last_slot_handle,
        slot_addrs,
        chosen_slot: chosen_slot.map(|slot| SlotInfo {
            old: slot.old,
            handle: slot.handle,
        }),
        new_slot_handle,
        layer_addrs,
        chosen_layer,
        strip_data_addrs,
        chosen_strip,
        chosen_bag,
        curves,
        alias_curves,
    })
}

fn id_code(ty: &str) -> Result<&'static str> {
    let code = Kind::from_type(ty).code();
    if !code.is_empty() {
        return Ok(code);
    }
    match ty {
        "bNodeTree" => Ok("NT"),
        "Material" => Ok("MA"),
        "Armature" | "bArmature" => Ok("AR"),
        "Collection" => Ok("GR"),
        "World" => Ok("WO"),
        _ => Err(ShimError::unsupported(format!(
            "unsupported animation owner {ty}"
        ))),
    }
}

fn escape_rna_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn join_rna_path(prefix: &str, path: &str) -> String {
    if path.starts_with('[') {
        format!("{prefix}{path}")
    } else {
        format!("{prefix}.{path}")
    }
}

pub(super) fn object_child_animation_path(owner: Value<'_>, child: Value<'_>) -> Option<String> {
    if owner.ty() != "Object" {
        return None;
    }
    match child.ty() {
        "RigidBodyOb" if owner.ptr("rigidbody_object") == child.old() => return Some("rigid_body".into()),
        "RigidBodyCon" if owner.ptr("rigidbody_constraint") == child.old() => return Some("rigid_body_constraint".into()),
        "PartDeflect" if owner.ptr("pd") == child.old() => return Some("field".into()),
        _ => {}
    }
    let item = |list: &str, name: &str| format!("{list}[\"{}\"]", escape_rna_name(name));
    if matches!(child.ty(), "GreasePencilDashModifierSegment" | "GreasePencilTimeModifierSegment") {
        let modifier = owner.list("modifiers").find(|m| m.ptr("segments_array") == child.old())?;
        return Some(format!("{}.{}", item("modifiers", modifier.string("modifier.name")),
            item("segments", child.string("name"))));
    }
    if child.ty().ends_with("ModifierData") {
        return owner.list("modifiers").find(|m| m.old() == child.old())
            .map(|m| item("modifiers", m.string("modifier.name")));
    }
    if child.ty() != "bConstraint" {
        return None;
    }
    let name = item("constraints", child.string("name"));
    if owner.list("constraints").any(|c| c.old() == child.old()) {
        return Some(name);
    }
    let bone = owner.follow("pose")?.list("chanbase")
        .find(|bone| bone.list("constraints").any(|c| c.old() == child.old()))?;
    Some(format!("{}.{}", item("pose.bones", bone.string("name")), name))
}

impl NativeEngine {
    fn animation_owner(&self, h: Handle, path: &str) -> Result<AnimOwner> {
        let value = self.value(h)?;
        let file = self.document();
        let mut target = value;
        let mut namespace_owner = h.key.owner;
        let mut action_path = path.to_owned();
        let ty = value.ty();
        if ty == "Bone" {
            let armature = h.key.owner;
            let object = file
                .ids("OB")
                .find(|object| object.ptr("data") == armature)
                .ok_or_else(|| ShimError::missing("no object using this armature"))?;
            target = object;
            namespace_owner = object.old();
            if !action_path.starts_with("pose.bones") {
                let bone = value.string("name");
                action_path = join_rna_path(
                    &format!("pose.bones[\"{}\"]", escape_rna_name(bone)),
                    &action_path,
                );
            }
        } else if ty == "bPoseChannel" {
            let object = file
                .get(h.key.owner)
                .filter(|owner| owner.ty() == "Object")
                .or_else(|| {
                    file.ids("OB").find(|object| {
                        object.follow("pose").is_some_and(|pose| {
                            pose.list("chanbase")
                                .any(|channel| channel.old() == value.old())
                        })
                    })
                })
                .ok_or_else(|| ShimError::missing("no object owning this pose channel"))?;
            target = object;
            namespace_owner = object.old();
            if !action_path.starts_with("pose.bones") {
                let name = value.string("name");
                action_path = join_rna_path(
                    &format!("pose.bones[\"{}\"]", escape_rna_name(name)),
                    &action_path,
                );
            }
        } else if let Some((scene, prefix)) = file.get(h.key.owner).and_then(|owner| {
            super::nested::vse::animation_path(owner, value).map(|prefix| (owner, prefix))
        }) {
            target = scene;
            action_path = join_rna_path(&prefix, &action_path);
        } else if matches!(ty, "bConstraint" | "RigidBodyOb" | "RigidBodyCon"
            | "GreasePencilDashModifierSegment" | "GreasePencilTimeModifierSegment") || ty.ends_with("ModifierData") {
            target = file.get(h.key.owner).filter(|owner| owner.ty() == "Object")
                .ok_or_else(|| ShimError::missing("no object owning this animated property"))?;
            let prefix = object_child_animation_path(target, value)
                .ok_or_else(|| ShimError::missing("property owner is no longer on this object"))?;
            action_path = join_rna_path(&prefix, &action_path);
        } else if ty == "KeyBlock" {
            let key = file
                .get(h.key.owner)
                .filter(|owner| owner.ty() == "Key")
                .ok_or_else(|| ShimError::missing("no shape key container owning this key block"))?;
            target = key;
            namespace_owner = key.old();
            if !action_path.starts_with("key_blocks") {
                let name = value.string("name");
                action_path = join_rna_path(
                    &format!("key_blocks[\"{}\"]", escape_rna_name(name)),
                    &action_path,
                );
            }
        } else if !matches!(ty, "bNodeTree") && target.field("adt").is_none() {
            // Animating a shader node or socket targets the containing node
            // tree (the embedded tree lives in its owner's DATA namespace).
            let owner = file
                .get(h.key.owner)
                .ok_or_else(|| ShimError::removed("missing owning ID"))?;
            let (tree, tree_namespace) = if matches!(
                owner.ty(),
                "Material" | "World" | "Lamp" | "Light" | "Scene"
            ) {
                let tree = owner
                    .follow("nodetree")
                    .filter(|tree| tree.ty() == "bNodeTree")
                    .ok_or_else(|| {
                        ShimError::missing(format!("{} has no node tree", owner.ty()))
                    })?;
                (tree, owner.old())
            } else if owner.ty() == "bNodeTree" {
                (owner, owner.old())
            } else {
                return Err(ShimError::unsupported(format!(
                    "{ty} has no animation data"
                )));
            };
            target = tree;
            namespace_owner = tree_namespace;
            if !action_path.starts_with("nodes[") {
                let node_path = |node: Value<'_>| {
                    let name = node.string("name");
                    format!("nodes[\"{}\"]", escape_rna_name(if name.is_empty() { node.string("label") } else { name }))
                };
                if ty == "bNodeSocket" {
                    let found = tree.list("nodes").filter(|node| node.ty() == "bNode").find_map(|node| {
                        ["inputs", "outputs"].into_iter().find(|section| {
                            node.list(section).any(|socket| socket.old() == value.old())
                        }).map(|section| (node, section))
                    });
                    if let Some((node, section)) = found {
                        let identifier = value.string("identifier");
                        let socket = if identifier.is_empty() { value.string("name") } else { identifier };
                        let prefix = format!("{}.{section}[\"{}\"]", node_path(node), escape_rna_name(socket));
                        action_path = join_rna_path(&prefix, path);
                    }
                } else if ty == "bNode" {
                    action_path = join_rna_path(&node_path(value), path);
                }
            }
        }
        if target.field("adt").is_none() {
            return Err(ShimError::unsupported(format!(
                "{} has no animation data",
                target.ty()
            )));
        }
        let target_old = target.old();
        if file.id_block_meta(target_old).is_some() {
            namespace_owner = target_old;
        }
        let code = id_code(target.ty())?;
        let owner_name = target.id_name().to_owned();
        if owner_name.is_empty() {
            return Err(ShimError::value("animation owner has no name"));
        }
        let idtype =
            u16::from_le_bytes(code.as_bytes().try_into().map_err(|_| {
                ShimError::unsupported("animation owner ID code must be two bytes")
            })?);
        let adt_old = target.ptr("adt");
        let (action_old, slot_handle) = if adt_old != 0 {
            let adt = target
                .follow("adt")
                .filter(|adt| adt.ty() == "AnimData")
                .ok_or_else(|| ShimError::invalid("invalid animation data"))?;
            let slot_field = if adt.field("slot_handle").is_some() {
                "slot_handle"
            } else {
                "action_slot_handle"
            };
            (adt.ptr("action"), adt.int(slot_field) as i32)
        } else {
            (0, 0)
        };
        let action_old = if action_old != 0
            && file
                .get(action_old)
                .is_some_and(|action| action.ty() == "bAction")
        {
            action_old
        } else {
            0
        };
        let target_key = if namespace_owner == target_old {
            Key::id(target_old)
        } else {
            Key::data(namespace_owner, target_old)
        };
        if action_old != 0
            && target.ty() == "bNodeTree"
            && let Ok(owner_handle) = self.handle(target_key)
            && let Ok((record, leaf)) = self.resolve_record(owner_handle, &action_path)
            && let Some(action) = file.get(action_old).and_then(ba_blend::rig::action)
            && !action
                .slot_fcurves(slot_handle)
                .any(|c| c.rna_path == action_path)
            && let Some(existing) = action.slot_fcurves(slot_handle).find(|c| {
                self.resolve_record(owner_handle, &c.rna_path)
                    .is_ok_and(|(found, rest)| found.key == record.key && rest == leaf)
            })
        {
            action_path = existing.rna_path.clone();
        }
        Ok(AnimOwner {
            namespace_owner,
            target_key,
            code,
            idtype,
            owner_name,
            adt_old,
            action_old,
            slot_handle,
            action_path,
            bind_datablock: true,
        })
    }

    fn read_property_components(
        &self,
        h: Handle,
        path: &str,
        index: i32,
    ) -> Result<Vec<(i32, f32)>> {
        let values = self.property_values(h, path)?;
        if values.is_empty() {
            return Err(ShimError::missing(format!("property {path:?}")));
        }
        if values.iter().any(|value| !value.is_finite()) {
            return Err(ShimError::value(format!("non-finite property {path:?}")));
        }
        if index < -1 {
            return Err(ShimError::range(format!("invalid array index {index}")));
        }
        if index == -1 {
            return Ok(values
                .into_iter()
                .enumerate()
                .map(|(i, value)| (i as i32, value))
                .collect());
        }
        let i = index as usize;
        values
            .get(i)
            .copied()
            .map(|value| vec![(index, value)])
            .ok_or_else(|| ShimError::range(format!("array index {index} out of range")))
    }

    pub(super) fn pose_property_values(
        &self,
        h: Handle,
        value: Value<'_>,
        path: &str,
    ) -> Option<Vec<f32>> {
        match value.ty() {
            "bPoseChannel" if pose_property_name(path) => {
                simple_property_values(self.document(), value, path)
            }
            "Bone" if pose_property_name(path) => {
                let armature = h.key.owner;
                let name = value.string("name");
                self.document()
                    .get(armature)
                    .filter(|data| data.ty() == "bArmature" && armature_has_bone(*data, name))?;
                let object = self
                    .document()
                    .ids("OB")
                    .find(|object| object.ptr("data") == armature)?;
                if let Some(channel) = find_pose_channel(object, name)
                    && let Some(values) = simple_property_values(self.document(), channel, path)
                {
                    return Some(values);
                }
                pose_rest_values(path)
            }
            "Object" => {
                let steps = parse_rna_steps(path).ok()?;
                if let [
                    RnaStep::Field(pose),
                    RnaStep::Field(bones),
                    RnaStep::Key(name),
                    RnaStep::Field(prop),
                ] = steps.as_slice()
                    && pose == "pose"
                    && bones == "bones"
                    && pose_property_name(prop)
                {
                    if !value.follow("data").is_some_and(|data| {
                        data.ty() == "bArmature" && armature_has_bone(data, name)
                    }) {
                        return None;
                    }
                    if let Some(channel) = find_pose_channel(value, name)
                        && let Some(values) = simple_property_values(self.document(), channel, prop)
                    {
                        return Some(values);
                    }
                    return pose_rest_values(prop);
                }
                None
            }
            _ => None,
        }
    }

    fn relative_property_json(&self, h: Handle, path: &str) -> Result<serde_json::Value> {
        let steps = parse_rna_steps(path)?;
        let (handle, rest) = self.relative_resolve_base(h, &steps)?;
        self.relative_read_property(handle, &rest)
    }

    /// Split a path relative to `h` into the record it addresses and the
    /// property path on that record.
    pub fn resolve_record(&self, h: Handle, path: &str) -> Result<(Handle, String)> {
        let steps = parse_rna_steps(path)?;
        let (record, rest) = self.relative_resolve_base(h, &steps)?;
        let mut leaf = String::new();
        for step in &rest {
            match step {
                RnaStep::Field(name) => {
                    if !leaf.is_empty() {
                        leaf.push('.');
                    }
                    leaf.push_str(name);
                }
                RnaStep::Key(key) => {
                    leaf.push_str("[\"");
                    leaf.push_str(&escape_rna_name(key));
                    leaf.push_str("\"]");
                }
                RnaStep::Index(index) => leaf.push_str(&format!("[{index}]")),
            }
        }
        Ok((record, leaf))
    }

    fn relative_resolve_base(
        &self,
        mut handle: Handle,
        steps: &[RnaStep],
    ) -> Result<(Handle, Vec<RnaStep>)> {
        let mut pos = 0;
        while pos < steps.len() {
            match &steps[pos] {
                RnaStep::Field(key) => {
                    if matches!(
                        steps.get(pos + 1),
                        Some(RnaStep::Index(_) | RnaStep::Key(_))
                    ) && let Some(items) = self.relative_collection_items(handle, key)?
                    {
                        handle = self.relative_select_item(&items, &steps[pos + 1], key)?;
                        pos += 2;
                        continue;
                    }
                    match self.ptr(handle, key) {
                        Ok(Some(target)) => {
                            handle = target;
                            pos += 1;
                            continue;
                        }
                        Ok(None) => {
                            return Err(ShimError::missing(format!(
                                "null pointer '{key}' in RNA path"
                            )));
                        }
                        Err(_) => {}
                    }
                    break;
                }
                RnaStep::Key(_) | RnaStep::Index(_) => break,
            }
        }
        Ok((handle, steps[pos..].to_vec()))
    }

    fn relative_collection_items(&self, handle: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
        let value = self.value(handle)?;
        if value.ty() == "bPose" && matches!(key, "bones" | "chanbase") {
            let owner = handle.owner();
            let mut items = Vec::new();
            for item in value.list("chanbase") {
                if item.ty() == "bPoseChannel"
                    && item.old() != 0
                    && let Ok(item_handle) = self.handle(Key::data(owner, item.old()))
                {
                    items.push(item_handle);
                }
            }
            return Ok(Some(items));
        }
        match self.collection_items(handle, key) {
            Ok(items) => Ok(Some(items)),
            Err(_) => Ok(None),
        }
    }

    fn relative_select_item(&self, items: &[Handle], step: &RnaStep, what: &str) -> Result<Handle> {
        match step {
            RnaStep::Index(index) => {
                let resolved = resolve_relative_index(*index, items.len())?;
                Ok(items[resolved])
            }
            RnaStep::Key(wanted) => {
                for &handle in items {
                    if self.relative_item_matches_name(handle, wanted)? {
                        return Ok(handle);
                    }
                }
                Err(ShimError::missing(format!(
                    "{what} has no item named {wanted:?}"
                )))
            }
            RnaStep::Field(_) => Err(ShimError::invalid(format!("{what} needs an index or key"))),
        }
    }

    fn relative_item_matches_name(&self, h: Handle, wanted: &str) -> Result<bool> {
        let value = self.value(h)?;
        let document = self.document();
        let is_id = document.id_block_meta(h.old()).is_some();
        if is_id && value.id_name() == wanted {
            return Ok(true);
        }
        for field in ["name", "identifier", "idname", "modifier.name", "id.name"] {
            if value.field(field).is_some() && value.string(field) == wanted {
                return Ok(true);
            }
        }
        Ok(value.ty() == "bNode" && value.string("label") == wanted)
    }

    fn relative_read_property(
        &self,
        handle: Handle,
        steps: &[RnaStep],
    ) -> Result<serde_json::Value> {
        let Some(first) = steps.first() else {
            return Err(ShimError::missing("property path names a handle"));
        };
        match first {
            RnaStep::Key(key) => {
                let base = self.idprop_get(handle, key)?;
                fold_rna_get(base, &steps[1..])
            }
            RnaStep::Field(_) => {
                let mut count = 0;
                while matches!(steps.get(count), Some(RnaStep::Field(_))) {
                    count += 1;
                }
                let base_name = steps[..count]
                    .iter()
                    .filter_map(|step| match step {
                        RnaStep::Field(name) => Some(name.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(".");
                let base = match self.get_json(handle, &base_name) {
                    Ok(value) => value,
                    Err(error) => match simple_property_values(
                        self.document(),
                        self.value(handle)?,
                        &base_name,
                    ) {
                        Some(values) => {
                            if values.len() == 1 {
                                serde_json::json!(values[0])
                            } else {
                                serde_json::json!(values)
                            }
                        }
                        None => return Err(error),
                    },
                };
                fold_rna_get(base, &steps[count..])
            }
            RnaStep::Index(_) => Err(ShimError::invalid("cannot index a struct handle directly")),
        }
    }

    pub(super) fn property_values(&self, h: Handle, path: &str) -> Result<Vec<f32>> {
        let value = self.value(h)?;
        if let Some(values) = self.pose_property_values(h, value, path) {
            return Ok(values);
        }
        if let Some(key) = custom_property_key(path) {
            let json = self.idprop_get(h, &key)?;
            return json_components(&json);
        }
        match self.get_json(h, path) {
            Ok(json) => json_components(&json)
                .or_else(|error| simple_property_values(self.document(), value, path).ok_or(error)),
            Err(error) => {
                if let Some(values) = simple_property_values(self.document(), value, path) {
                    return Ok(values);
                }
                match self.relative_property_json(h, path) {
                    Ok(json) => json_components(&json),
                    Err(_) => Err(error),
                }
            }
        }
    }

    fn frame_f32(&self, frame: Option<f64>) -> Result<f32> {
        let frame = frame.unwrap_or_else(|| f64::from(self.frame()));
        if !frame.is_finite() {
            return Err(ShimError::value("non-finite keyframe frame"));
        }
        let frame = frame as f32;
        if !frame.is_finite() {
            return Err(ShimError::range("keyframe frame outside range"));
        }
        Ok(frame)
    }

    /// A script host may hold an append run across writes of this same transform.
    /// All document observers must flush it first.
    pub fn pending_keyframe_target(&self) -> Option<(Handle, &str, i32)> {
        self.pending_keyframes.as_ref().map(|p| (p.handle, p.path.as_str(), p.index))
    }

    /// Whether the buffered run keys every channel the owner's animation can sample.
    /// The caller must still check that the keyed components are held.
    pub fn pending_keyframes_cover_sample(&self) -> bool {
        self.pending_keyframes.as_ref().is_some_and(|batch| batch.covers_sample)
    }

    pub fn discard_pending_keyframes(&mut self) {
        self.pending_keyframes = None;
    }

    pub fn flush_pending_keyframes(&mut self) -> Result<()> {
        let Some(batch) = self.pending_keyframes.take() else { return Ok(()); };
        if batch.calls == 0 { return Ok(()); }
        let skipped = (batch.calls - 1).checked_mul(batch.curves.len())
            .ok_or_else(|| ShimError::range("address space exhausted"))?;
        let PendingKeyframes { handle, owner, mut container, curves, .. } = *batch;
        let edits = self.doc.cold_edit_basis.then(|| self.transform_keyframe_basis(handle, &owner.action_path)).flatten();
        self.edit(move |e| {
            e.skip_block_addresses(skipped)?;
            // Reuse the normal binding/slot rules on the last insert. Only the
            // old and final payloads need to exist: intermediate ones are gone.
            let mut bound = prepared_container(e, &owner)?;
            for i in curves {
                let curve = &mut bound.curves[i];
                curve.keys = std::mem::take(&mut container.curves[i].keys);
                update_fcurve(e, bound.namespace_owner, curve)?;
            }
            Ok(())
        })?;
        if self.doc.dirty && let Some((edits, cold)) = edits {
            self.doc.cold_edit_basis = cold;
            self.doc.local_edits = Some(edits);
        }
        Ok(())
    }

    pub fn append_keyframe_buffered(
        &mut self, h: Handle, path: &str, index: i32, frame: Option<f64>,
    ) -> Result<bool> {
        let at = self.frame_f32(frame)?;
        let transform = matches!(path, "location" | "rotation_euler" | "rotation_quaternion" | "scale");
        if let Some(batch) = &self.pending_keyframes
            && (batch.handle != h || batch.path != path || batch.index != index || at <= batch.last_frame)
        {
            self.flush_pending_keyframes()?;
        }
        if !transform || self.value(h)?.ty() != "Object" {
            return self.keyframe_insert_in_group(h, path, index, frame, None, false);
        }
        if self.pending_keyframes.is_none() {
            self.writable(h)?;
            self.check_driven(h, path)?;
        }
        let values = self.read_property_components(h, path, index)?;
        if self.pending_keyframes.is_none() {
            self.pending_keyframes = self.start_keyframe_run(h, path, index, at, &values)?.map(Box::new);
        }
        let Some(batch) = self.pending_keyframes.as_mut() else {
            return self.keyframe_insert_in_group(h, path, index, frame, None, false);
        };
        let calls = batch.calls + 1;
        let used = calls.checked_mul(batch.curves.len()).and_then(|n| u64::try_from(n).ok())
            .and_then(|n| n.checked_mul(8)).and_then(|n| self.doc.next_addr.checked_add(n));
        if used.is_none() { return Err(ShimError::range("address space exhausted")); }
        for (&i, (_, value)) in batch.curves.iter().zip(values) {
            batch.container.curves[i].keys.push(KeyData::new(at, value));
        }
        batch.calls = calls;
        batch.last_frame = at;
        self.acknowledge_animated_write(h, path, index);
        Ok(true)
    }

    fn start_keyframe_run(
        &self, handle: Handle, path: &str, index: i32, frame: f32, values: &[(i32, f32)],
    ) -> Result<Option<PendingKeyframes>> {
        let target = self.value(handle)?;
        if target.ptr("adt") == 0 { return Ok(None); }
        let owner = self.animation_owner(handle, path)?;
        if owner.action_old == 0 || target.follow("adt").is_some_and(|ad| {
            ad.int("flag") & 12 == 4 || ad.ptr("nla_tracks.first") != 0 && ad.int("flag") & 2 == 0
        }) {
            return Ok(None);
        }
        let file = self.document();
        // A pointer-form slot name can leave an additional C-string block on
        // every insert; only buffer schemas with an inline identifier.
        let dna = file.dna();
        if dna.find("AnimData").is_some_and(|i| {
            ["last_slot_identifier", "slot_name"].into_iter()
                .any(|field| dna.field(i, field).is_some_and(|f| f.pointer))
        }) {
            return Ok(None);
        }
        let Some((container, single_sample_source)) = existing_container(file, &owner)? else { return Ok(None); };
        let mut curves = Vec::with_capacity(values.len());
        for &(component, _) in values {
            let Some(i) = container.curves.iter().position(|c| {
                c.path == owner.action_path && curve_matches(c.array_index, component)
            }) else { return Ok(None); };
            let curve = &container.curves[i];
            if curves.contains(&i)
                || container.alias_curves.contains(&curve.addr)
                || curve.keys.last().is_none_or(|k| k.frame >= frame)
                || !curve.keys.windows(2).all(|keys| keys[0].frame < keys[1].frame)
                || curve.keys.iter().any(|k| !k.frame.is_finite() || !k.value.is_finite()
                    || !k.back.is_finite() || !k.amplitude.is_finite() || !k.period.is_finite()
                    || !is_auto_handle(k.handle_left_type) || !is_auto_handle(k.handle_right_type))
            {
                return Ok(None);
            }
            curves.push(i);
        }
        let covers_sample = single_sample_source && curves.len() == container.curves.len()
            && target.follow("adt").is_some_and(|adt| adt.ptr("drivers.first") == 0)
            && ba_anim::action::anim_data(target).is_some_and(|data| data.tracks.is_empty());
        Ok(Some(PendingKeyframes {
            handle, path: path.to_owned(), index, owner, container, curves,
            covers_sample, calls: 0, last_frame: frame,
        }))
    }

    pub fn keyframe_insert(
        &mut self,
        h: Handle,
        path: &str,
        index: i32,
        frame: Option<f64>,
    ) -> Result<()> {
        self.keyframe_insert_in_group(h, path, index, frame, None, false).map(|_| ())
    }

    fn keyframe_insert_in_group(
        &mut self, h: Handle, path: &str, index: i32, frame: Option<f64>, group: Option<&str>, editor: bool,
    ) -> Result<bool> {
        if path.is_empty() || path.contains('\0') || path.len() > 4096 {
            return Err(ShimError::value("invalid animation data path"));
        }
        self.writable(h)?;
        self.check_driven(h, path)?;
        let frame = self.frame_f32(frame)?;
        if self.value(h)?.ty() == "NlaStrip" {
            if !matches!(index, -1 | 0) { return Err(ShimError::range("NLA control is scalar")); }
            return self.nla_control_key(h, path, frame).map(|_| true);
        }
        let owner = self.animation_owner(h, path)?;
        let mut targets = self.keyframe_components(h, path, index, frame, &owner)?;
        if targets.is_empty() { return Ok(false); }
        let frame = self.keyframe_action_time(&owner, frame)?;
        let mut edited = false;
        if editor && owner.action_old != 0 {
            let action = self.handle(Key::id(owner.action_old))?;
            let mut curves = self.collection_items(action, "channelbags")?.into_iter()
                .filter(|&bag| self.value(bag).is_ok_and(|b| b.int("slot_handle") == i64::from(owner.slot_handle)))
                .map(|bag| self.collection_items(bag, "fcurves")).collect::<Result<Vec<_>>>()?
                .into_iter().flatten().collect::<Vec<_>>();
            if owner.slot_handle == 0 && curves.is_empty() { curves = self.collection_items(action, "fcurves")?; }
            for curve in curves {
                let raw = self.value(curve)?;
                if raw.string(fcurve_path_field(raw.file())?) != owner.action_path { continue; }
                let index = raw.int("array_index") as i32;
                let Some(at) = targets.iter().position(|&(i, _)| curve_matches(index, i)) else { continue; };
                let (_, value) = targets.remove(at);
                if raw.int("flag") & 8 != 0 || raw.follow("grp").is_some_and(|g| g.int("flag") & 4 != 0) { continue; }
                self.fcurve_editor_insert(curve, frame, value, 0)?;
                edited = true;
            }
            if targets.is_empty() {
                if edited { self.acknowledge_animated_write(h, path, index); }
                return Ok(edited);
            }
        }
        let value = self.value(h)?;
        let group = group.or_else(|| (value.ty() == "bPoseChannel").then(|| value.string("name"))).map(str::to_owned);
        let discrete = self.get_json(h, path).is_ok_and(|value| value.is_boolean());
        let edits = (!editor && owner.namespace_owner == h.old())
            .then(|| self.transform_keyframe_basis(h, &owner.action_path)).flatten();
        self.edit(move |e| {
            let mut container = prepared_container(e, &owner)?;
            let first_new = container.curves.len();
            for (array_index, value) in targets {
                let mut key = KeyData::new(frame, value);
                if discrete {
                    key.interpolation = 0;
                }
                upsert_curve(e, &mut container, &owner.action_path, array_index, key)?;
            }
            if let Some(name) = group
                && container.layered
                && first_new < container.curves.len()
            {
                let curves = &container.curves[first_new..];
                let count = curves.len();
                let at = extend_channel_group(
                    e, container.owner_key, first_new, curves.iter().map(|curve| curve.addr), &name,
                )?;
                container.curves[at..].rotate_right(count);
            }
            if first_new != container.curves.len() {
                finalize_container(e, &container)?;
            }
            Ok(())
        })?;
        if self.doc.dirty && let Some((edits, cold)) = edits {
            self.doc.cold_edit_basis = cold;
            self.doc.local_edits = Some(edits);
        }
        self.acknowledge_animated_write(h, path, index);
        Ok(true)
    }

    /// Key a property at many frames in one edit, holding boolean values and interpolating numbers.
    /// Each entry is a frame and every component of the property there;
    /// frames rise strictly.
    pub fn keyframes_insert(
        &mut self,
        h: Handle,
        path: &str,
        keys: &[(f64, Vec<f32>)],
    ) -> Result<()> {
        self.keyframes_insert_with_group(h, path, keys, false, None)
    }

    fn keyframes_insert_with_group(
        &mut self,
        h: Handle,
        path: &str,
        keys: &[(f64, Vec<f32>)],
        bezier: bool,
        group: Option<&str>,
    ) -> Result<()> {
        if path.is_empty() || path.contains('\0') || path.len() > 4096 {
            return Err(ShimError::value("invalid animation data path"));
        }
        self.writable(h)?;
        self.check_driven(h, path)?;
        let width = self.property_values(h, path)?.len();
        if width == 0 {
            return Err(ShimError::missing(format!("property {path:?}")));
        }
        let mut frames = Vec::with_capacity(keys.len());
        for (frame, values) in keys {
            if values.len() != width {
                return Err(ShimError::value(format!(
                    "property {path:?} has {width} component(s), a key has {}",
                    values.len()
                )));
            }
            if values.iter().any(|value| !value.is_finite()) {
                return Err(ShimError::value(format!("non-finite key of {path:?}")));
            }
            let frame = self.frame_f32(Some(*frame))?;
            if frames.last().is_some_and(|last| *last >= frame) {
                return Err(ShimError::value("keyframes must rise strictly"));
            }
            frames.push(frame);
        }
        if frames.is_empty() {
            return Ok(());
        }
        let discrete = self.get_json(h, path).is_ok_and(|value| value.is_boolean());
        let owner = self.animation_owner(h, path)?;
        let action_path = owner.action_path.clone();
        let components: Vec<Vec<(f32, f32)>> = (0..width)
            .map(|component| {
                frames
                    .iter()
                    .zip(keys)
                    .map(|(frame, (_, values))| (*frame, values[component]))
                    .collect()
            })
            .collect();
        self.edit(move |e| {
            let mut container = prepared_container(e, &owner)?;
            let first_new = container.curves.len();
            for (array_index, keys) in components.iter().enumerate() {
                let array_index = array_index as i32;
                if bezier {
                    let point = |&(frame, value): &(f32, f32)| KeyData {
                        interpolation: if discrete { 0 } else { 2 },
                        ..KeyData::new(frame, value)
                    };
                    if let Some(curve) = container.curves.iter_mut()
                        .find(|curve| curve.path == action_path && curve_matches(curve.array_index, array_index))
                    {
                        for key in keys.iter().map(point) {
                            insert_key(&mut curve.keys, key);
                        }
                        update_fcurve(e, container.namespace_owner, curve)?;
                    } else {
                        insert_curve_keys(e, &mut container, &action_path, array_index,
                            keys.iter().map(point).collect(), false)?;
                    }
                } else {
                    upsert_curve_keys(e, &mut container, &action_path, array_index, keys, discrete, false)?;
                }
            }
            if let Some(group) = group
                && container.layered && first_new < container.curves.len()
            {
                let curves = &container.curves[first_new..];
                let count = curves.len();
                let at = extend_channel_group(e, container.owner_key, first_new,
                    curves.iter().map(|curve| curve.addr), group)?;
                container.curves[at..].rotate_right(count);
            }
            finalize_container(e, &container)?;
            Ok(())
        })
    }
    /// Key multiple properties with arbitrary keyframe timelines on the same owner in ONE
    /// `Edit` pass. Eliminates O(N) full-`.blend` rewrites when importing multi-bone skeletal
    /// or multi-target morph animations.
    #[allow(clippy::type_complexity)]
    pub fn keyframes_insert_batch<K: AsRef<[f32]> + Sync>(
        &mut self,
        h: Handle,
        channels: &[(String, Vec<(f64, K)>)],
    ) -> Result<()> {
        self.write_keyframes(h, channels, None, None)
    }

    /// Set the name and persistence of a new action in the same edit as its keys.
    pub fn keyframes_insert_named_action<K: AsRef<[f32]> + Sync>(
        &mut self, h: Handle, channels: &[(String, Vec<(f64, K)>)],
        name: &str, fake_user: bool,
    ) -> Result<()> {
        self.write_keyframes(h, channels, None, Some((name, fake_user)))
    }

    /// Like [`Self::keyframes_insert_batch`] for the properties of an ID, but the given keys
    /// take the place of all that a property had. They repeat after the last one, or no longer.
    #[allow(clippy::type_complexity)]
    pub fn keyframes_replace(
        &mut self,
        h: Handle,
        channels: &[(String, Vec<(f64, Vec<f32>)>)],
        repeat: bool,
    ) -> Result<()> {
        self.write_keyframes(h, channels, Some(repeat), None)
    }

    #[allow(clippy::type_complexity)]
    fn write_keyframes<K: AsRef<[f32]> + Sync>(
        &mut self,
        h: Handle,
        channels: &[(String, Vec<(f64, K)>)],
        replacement_repeat: Option<bool>,
        new_action: Option<(&str, bool)>,
    ) -> Result<()> {
        use std::borrow::Cow;
        if channels.is_empty() {
            return Ok(());
        }
        self.writable(h)?;
        let mut first_owner: Option<AnimOwner> = None;
        let mut prepared = Vec::with_capacity(channels.len());
        let id_value = self.value(h)?;
        let is_id_owner = id_value.field("id.name").is_some();
        let has_drivers = id_value
            .follow("adt")
            .is_some_and(|adt| adt.list("drivers").next().is_some());
        for (path, keys) in channels {
            if keys.is_empty() {
                continue;
            }
            if path.is_empty() || path.contains('\0') || path.len() > 4096 {
                return Err(ShimError::value("invalid animation data path"));
            }
            if has_drivers {
                self.check_driven(h, path)?;
            }
            let width = if is_id_owner && path.starts_with("pose.bones[") {
                if path.ends_with("].location") || path.ends_with("].scale") || path.ends_with("].rotation_euler") {
                    3
                } else if path.ends_with("].rotation_quaternion") {
                    4
                } else {
                    self.property_values(h, path)?.len()
                }
            } else if is_id_owner && path.starts_with("key_blocks[") && path.ends_with("].value") {
                1
            } else {
                self.property_values(h, path)?.len()
            };
            if width == 0 {
                return Err(ShimError::missing(format!("property {path:?}")));
            }
            let mut frames = Vec::with_capacity(keys.len());
            for (frame, values) in keys {
                let values = values.as_ref();
                if values.len() != width {
                    return Err(ShimError::value(format!(
                        "property {path:?} has {width} component(s), a key has {}",
                        values.len()
                    )));
                }
                if values.iter().any(|value| !value.is_finite()) {
                    return Err(ShimError::value(format!("non-finite key of {path:?}")));
                }
                let frame = self.frame_f32(Some(*frame))?;
                if frames.last().is_some_and(|last| *last >= frame) {
                    return Err(ShimError::value("keyframes must rise strictly"));
                }
                frames.push(frame);
            }
            let action_path = if first_owner.is_none() {
                let owner = self.animation_owner(h, path)?;
                let p = owner.action_path.clone();
                first_owner = Some(owner);
                Cow::Owned(p)
            } else if is_id_owner {
                Cow::Borrowed(path.as_str())
            } else {
                Cow::Owned(self.animation_owner(h, path)?.action_path)
            };
            prepared.push((action_path, width, frames, keys.as_slice()));
        }
        let Some(owner) = first_owner else {
            return Ok(());
        };
        self.edit(move |e| {
            let mut container = prepared_container(e, &owner)?;
            let component_keys = |frames: &[f32], rows: &[(f64, K)], component| {
                frames.iter().copied().zip(rows.iter().map(move |(_, row)| row.as_ref()[component]))
                    .map(|(frame, value)| KeyData { interpolation: 1, ..KeyData::new(frame, value) })
                    .collect::<Vec<_>>()
            };
            if container.curves.is_empty() {
                // A new action needs finished blocks and their addresses, not an
                // editable copy of every curve's keys. Reuse one component buffer.
                let count = prepared.iter().map(|(_, width, _, _)| width).sum();
                let mut addrs = Vec::with_capacity(if container.layered || replacement_repeat.is_some() { count } else { 0 });
                let mut link_curve = |e: &mut Edit<'_>, curve: NewCurve| -> Result<()> {
                    if !container.layered {
                        e.push(container.owner_key, "curves", curve.key)?;
                    }
                    if container.layered || replacement_repeat.is_some() {
                        addrs.push(curve.key.old);
                    }
                    Ok(())
                };
                let path_field = fcurve_path_field(e.file)?;
                let layout = bez_layout(e.file)?;
                let endian = e.file.header().endian;
                let mut template = vec![0; layout.size];
                let defaults = KeyData { interpolation: 1, ..KeyData::new(0.0, 0.0) };
                write_bezt_metadata(&mut template, layout, &defaults, endian)?;
                let encode = |keys: &[KeyData]| write_bezts(layout, endian, keys, true, false, true, Some(&template));
                let frame_count = prepared.iter().map(|(_, width, frames, _)| width * frames.len()).sum::<usize>();
                let parallel = count > 1 && frame_count >= 4096 && rayon::current_num_threads() > 1;
                let batch = (container.layered && replacement_repeat.is_none())
                    .then(|| CurveBatch::layout(e.file, path_field)).flatten();
                if let Some(batch) = batch {
                    let encode_component = |keys: &mut Vec<KeyData>, axis, frames: &[f32], rows: &[(f64, K)]| {
                        keys.clear();
                        keys.extend(frames.iter().zip(rows).map(|(&frame, (_, row))| KeyData {
                            interpolation: 1, ..KeyData::new(frame, row.as_ref()[axis])
                        }));
                        encode(keys).map(|payload| (axis, frames.len(), payload))
                    };
                    let components = prepared.iter().flat_map(|(path, width, frames, rows)| {
                        (0..*width).map(move |axis| (&**path, axis, frames.as_slice(), *rows))
                    });
                    if parallel {
                        let components: Vec<_> = components.collect();
                        for curves in components.chunks(32) {
                            let encoded: Vec<_> = curves.par_iter().map_init(Vec::new, |keys, &(_, axis, frames, rows)| {
                                encode_component(keys, axis, frames, rows)
                            }).collect();
                            batch.append(e, container.namespace_owner, layout.sdna, encoded.into_iter(),
                                curves.iter().map(|&(path, _, _, _)| path), &mut addrs)?;
                        }
                    } else {
                        let mut keys = Vec::new();
                        batch.append(e, container.namespace_owner, layout.sdna,
                            components.clone().map(|(_, axis, frames, rows)| encode_component(&mut keys, axis, frames, rows)),
                            components.map(|(path, _, _, _)| path), &mut addrs)?;
                    }
                } else if parallel {
                    let components: Vec<_> = prepared.iter().flat_map(|(path, width, frames, rows)| {
                        (0..*width).map(move |axis| (path, axis, frames.as_slice(), *rows))
                    }).collect();
                    // Bound temporary payloads and keep the old address and
                    // error order. Only encoded rows are produced in parallel.
                    for curves in components.chunks(32) {
                        let encoded: Vec<_> = curves.par_iter().map_init(Vec::new, |keys, &(_, axis, frames, rows)| {
                            keys.clear();
                            keys.extend(frames.iter().zip(rows).map(|(&frame, (_, row))| KeyData {
                                interpolation: 1, ..KeyData::new(frame, row.as_ref()[axis])
                            }));
                            encode(keys)
                        }).collect();
                        for (&(path, axis, frames, _), payload) in curves.iter().zip(encoded) {
                            let count = frames.len();
                            let namespace = container.namespace_owner;
                            let old = e.add_shared_data(namespace, layout.sdna, count, payload?.into())?.old;
                            let curve = write_new_fcurve(e, namespace, path, path_field, axis as i32, count, old)?;
                            link_curve(e, curve)?;
                        }
                    }
                } else {
                    let mut keys = Vec::new();
                    for (path, width, frames, rows) in &prepared {
                        for component in 0..*width {
                            keys.clear();
                            keys.extend(frames.iter().zip(*rows).map(|(&frame, (_, row))| KeyData {
                                interpolation: 1, ..KeyData::new(frame, row.as_ref()[component])
                            }));
                            let namespace = container.namespace_owner;
                            let old = e.add_shared_data(namespace, layout.sdna, keys.len(), encode(&keys)?.into())?.old;
                            let curve = write_new_fcurve(e, namespace, path, path_field, component as i32, keys.len(), old)?;
                            link_curve(e, curve)?;
                        }
                    }
                }
                if let Some(repeat) = replacement_repeat {
                    for &addr in &addrs {
                        set_repeating(e, container.namespace_owner, addr, repeat)?;
                    }
                }
                if container.layered {
                    write_ptr_array(e, container.namespace_owner, container.owner_key, "fcurve_array", "fcurve_array_num", &addrs)?;
                }
                if let Some((requested, fake_user)) = new_action.filter(|_| owner.action_old == 0) {
                    let action = Key::id(container.namespace_owner);
                    let name = super::properties::unique_name_for_code(e.file, "AC", requested, 0, 0)?;
                    e.string(action, "id.name", &format!("AC{name}"))?;
                    if fake_user {
                        e.int(action, "id.flag", 512)?;
                    }
                }
                return Ok(());
            }
            for (path, width, frames, rows) in &prepared {
                for component in 0..*width {
                    let keys = component_keys(frames, rows, component);
                    insert_curve_keys(e, &mut container, path, component as i32, keys, replacement_repeat.is_some())?;
                }
            }
            if let Some(repeat) = replacement_repeat {
                let replaced: HashSet<_> = prepared.iter().map(|(path, ..)| path.as_ref()).collect();
                for curve in &container.curves {
                    if replaced.contains(curve.path.as_str()) {
                        set_repeating(e, container.namespace_owner, curve.addr, repeat)?;
                    }
                }
            }
            finalize_container(e, &container)?;
            Ok(())
        })
    }
    /// Append F-curves to a channelbag in one edit, as `fcurves.new` followed by
    /// `keyframe_points.foreach_set` of `co` and `interpolation`: each row is
    /// `(data_path, array_index, group, interpolation, [frame, value])`. Bezier
    /// keys get automatic handles; call `fcurve_update` on those afterwards.
    pub fn action_channelbag_fcurves_bake(
        &mut self,
        bag: Handle,
        curves: &[(String, i32, String, u8, Vec<[f32; 2]>)],
    ) -> Result<Vec<Handle>> {
        self.bake_channelbag_fcurves(bag, curves, None)?
            .into_iter().map(|key| self.handle(key)).collect()
    }

    pub fn action_channelbag_fcurves_bake_shared(
        &mut self,
        bag: Handle,
        curves: &[(String, i32, String, u8, Vec<[f32; 2]>)],
        keys: &mut BakedFcurveKeys,
    ) -> Result<()> {
        self.bake_channelbag_fcurves(bag, curves, Some(keys))?;
        Ok(())
    }

    fn bake_channelbag_fcurves(
        &mut self,
        bag: Handle,
        curves: &[(String, i32, String, u8, Vec<[f32; 2]>)],
        mut key_cache: Option<&mut BakedFcurveKeys>,
    ) -> Result<Vec<Key>> {
        if self.value(bag)?.ty() != "ActionChannelBag" {
            return Err(ShimError::invalid("expected an ActionChannelBag"));
        }
        if curves.iter().any(|curve| {
            curve.0.is_empty() || curve.0.contains('\0') || curve.2.contains('\0')
                || curve.4.iter().flatten().any(|v| !v.is_finite())
        }) {
            return Err(ShimError::value("invalid F-Curve data"));
        }
        self.writable(bag)?;
        self.edit(|e| {
            let owner = bag.owner();
            let mut all = bag.key.value(e.file).map_or_else(
                |_| Vec::new(),
                |value| value_addr_array(e.file, value, "fcurve_array", "fcurve_array_num"),
            );
            let keep_handles = key_cache.is_none();
            let mut created = Vec::with_capacity(if keep_handles { curves.len() } else { 0 });
            for (path, index, group, interpolation, points) in curves {
                // Constant keys keep no handles; the rest take automatic ones.
                let auto = *interpolation != 0;
                let data: Vec<KeyData> = points
                    .iter()
                    .map(|&[frame, value]| KeyData {
                        interpolation: *interpolation,
                        handle_left: if auto { [frame - 1.0, value] } else { [0.0, 0.0] },
                        handle_right: if auto { [frame + 1.0, value] } else { [0.0, 0.0] },
                        handle_left_type: u8::from(auto),
                        handle_right_type: u8::from(auto),
                        ..KeyData::new(frame, value)
                    })
                    .collect();
                let curve = if let Some(cache) = key_cache.as_deref_mut().filter(|_| !data.is_empty()) {
                    let path_field = fcurve_path_field(e.file)?;
                    let (layout, payload) = encode_bezts(
                        || bez_layout(e.file), e.file.header().endian, &data, true, false, true,
                    )?;
                    let keys = e.add_shared_data(owner, layout.sdna, data.len(), cache.share(payload))?;
                    write_new_fcurve(e, owner, path, path_field, *index, data.len(), keys.old)?
                } else {
                    create_fcurve(e, owner, path, *index, &data)?
                }.key;
                if group.is_empty() {
                    all.push(curve.old);
                } else {
                    let name = &group[..group.floor_char_boundary(group.len().min(63))];
                    let at = extend_channel_group(e, bag.key, all.len(), std::iter::once(curve.old), name)?;
                    all.insert(at, curve.old);
                }
                if keep_handles {
                    created.push(curve);
                }
            }
            write_ptr_array(e, owner, bag.key, "fcurve_array", "fcurve_array_num", &all)?;
            Ok(created)
        })
    }
    /// Insert cubic Hermite vector keys with derivatives per frame.
    pub fn cubic_vector_keys(
        &mut self,
        h: Handle,
        path: &str,
        keys: &[(f32, [[f32; 3]; 3])],
    ) -> Result<()> {
        self.writable(h)?;
        self.check_driven(h, path)?;
        if keys.is_empty() {
            return Ok(());
        }
        if keys.windows(2).any(|pair| pair[0].0 >= pair[1].0)
            || keys.iter().any(|(frame, values)| !frame.is_finite() || values.iter().flatten().any(|v| !v.is_finite()))
            || self.property_values(h, path)?.len() != 3
        {
            return Err(ShimError::value("invalid cubic vector keys"));
        }
        let owner = self.animation_owner(h, path)?;
        let action_path = owner.action_path.clone();
        self.edit(move |e| {
            let mut container = prepared_container(e, &owner)?;
            for axis in 0..3 {
                let component = keys.iter().enumerate().map(|(i, &(frame, [incoming, value, outgoing]))| {
                    let left = (frame - keys[i.saturating_sub(1)].0) / 3.;
                    let right = (keys[(i + 1).min(keys.len() - 1)].0 - frame) / 3.;
                    KeyData {
                        handle_left: [frame - left, value[axis] - incoming[axis] * left],
                        handle_right: [frame + right, value[axis] + outgoing[axis] * right],
                        handle_left_type: 0,
                        handle_right_type: 0,
                        ..KeyData::new(frame, value[axis])
                    }
                }).collect();
                insert_curve_keys(e, &mut container, &action_path, axis as i32, component, false)?;
            }
            finalize_container(e, &container)
        })
    }
    /// Key multiple properties on the same owner at a single frame in ONE `Edit` pass.
    pub fn keyframes_insert_frame_batch(
        &mut self,
        h: Handle,
        frame: f64,
        channels: &[(String, Vec<f32>)],
    ) -> Result<()> {
        if channels.is_empty() {
            return Ok(());
        }
        self.writable(h)?;
        let frame_f = self.frame_f32(Some(frame))?;
        let first_owner = self.animation_owner(h, &channels[0].0)?;
        let mut prepared = Vec::with_capacity(channels.len());
        for (path, values) in channels {
            if path.is_empty() || path.contains('\0') || path.len() > 4096 {
                return Err(ShimError::value("invalid animation data path"));
            }
            if values.is_empty() || values.iter().any(|v| !v.is_finite()) {
                return Err(ShimError::value(format!("invalid key values for {path:?}")));
            }
            let owner = self.animation_owner(h, path)?;
            prepared.push((owner.action_path, values.clone()));
        }
        self.edit(move |e| {
            let mut container = prepared_container(e, &first_owner)?;
            for (action_path, values) in &prepared {
                for (array_index, &val) in values.iter().enumerate() {
                    upsert_curve(e, &mut container, action_path, array_index as i32, KeyData::new(frame_f, val))?;
                }
            }
            finalize_container(e, &container)?;
            Ok(())
        })
    }
    pub fn set_animation_property_default_provider(&mut self, provider: fn(&str, &str, usize) -> Option<f32>) {
        self.animation_property_default = Some(provider);
    }

    fn keyframe_components(&self, h: Handle, path: &str, index: i32, frame: f32, owner: &AnimOwner) -> Result<Vec<(i32, f32)>> {
        if owner.adt_old != 0 && owner.action_old != 0 {
            let ad = self.value(self.handle(Key::data(owner.namespace_owner, owner.adt_old))?)?;
            if ad.ptr("nla_tracks.first") != 0 && ad.int("flag") & 2 == 0 {
                let values = self.property_values(h, path)?;
                if values.is_empty() { return Err(ShimError::missing(format!("property {path:?}"))); }
                if values.iter().any(|v| !v.is_finite()) { return Err(ShimError::value(format!("non-finite property {path:?}"))); }
                if index < -1 || index >= values.len() as i32 { return Err(ShimError::range(format!("invalid array index {index}"))); }
                let target = std::cell::OnceCell::new();
                let default = |i| {
                    let provide = self.animation_property_default?;
                    let (ty, property) = target.get_or_init(|| {
                        let (record, property) = self.resolve_record(h, path).ok()?;
                        Some((self.value(record).ok()?.ty(), property))
                    }).as_ref()?;
                    provide(ty, property, i)
                };
                if let Some(remapped) = ba_anim::action::remap_nla_keyframe_values(ad, frame, &owner.action_path, index, &values, default)
                    .map_err(ShimError::value)?
                {
                    return Ok(remapped);
                }
                return Ok(values.into_iter().enumerate().filter(|(i, _)| index == -1 || *i as i32 == index)
                    .map(|(i, value)| (i as i32, value)).collect());
            }
        }
        self.read_property_components(h, path, index)
    }

    fn keyframe_action_time(&self, owner: &AnimOwner, frame: f32) -> Result<f32> {
        if owner.adt_old == 0 { return Ok(frame); }
        let ad = self.handle(Key::data(owner.namespace_owner, owner.adt_old))?;
        Ok(self.nla_edit_time(ad)?.map_or(frame, |mapping| mapping.action(frame)))
    }

    pub fn keyframe_delete(
        &mut self,
        h: Handle,
        path: &str,
        index: i32,
        frame: Option<f64>,
    ) -> Result<bool> {
        if path.is_empty() || path.contains('\0') || path.len() > 4096 {
            return Err(ShimError::value("invalid animation data path"));
        }
        if index < -1 {
            return Err(ShimError::range(format!("invalid array index {index}")));
        }
        self.writable(h)?;
        self.check_driven(h, path)?;
        let frame = self.frame_f32(frame)?;
        let owner = self.animation_owner(h, path)?;
        let frame = self.keyframe_action_time(&owner, frame)?;
        let action_path = owner.action_path.clone();
        self.edit(move |e| {
            let Some((mut container, _)) = existing_container(e.file, &owner)? else {
                return Ok(false);
            };
            let removed = delete_keys(e, &mut container, &action_path, index, frame)?;
            if removed {
                finalize_container(e, &container)?;
            }
            Ok(removed)
        })
    }

    /// Create or return the `AnimData` record on an ID datablock (`ob.animation_data_create()`).
    pub fn animation_data_create(&mut self, h: Handle) -> Result<Handle> {
        let existing = {
            let v = self.value(h)?;
            if v.field("adt").is_none() {
                return Err(ShimError::unsupported(format!(
                    "{} has no animation data",
                    v.ty()
                )));
            }
            v.ptr("adt")
        };
        let owner = h.owner();
        if existing != 0 {
            return self.handle(Key::data(owner, existing));
        }
        self.writable(h)?;
        let target_key = h.key;
        let adt_old = self.edit(move |e| {
            let adt = e.add(owner, "AnimData", 1)?;
            if has_field(e.file, "AnimData", "act_influence") {
                e.floats(adt, "act_influence", &[1.0])?;
            }
            e.ptr(target_key, "adt", adt.old)?;
            Ok(adt.old)
        })?;
        self.handle(Key::data(owner, adt_old))
    }

    /// Set the active action's blend mode (`AnimData.act_blendmode`).
    pub fn animation_data_set_blend_mode(&mut self, h: Handle, blend_mode: i32) -> Result<()> {
        let adt = self.animation_data_create(h)?;
        let key = adt.key;
        let value = i64::from(blend_mode);
        self.edit(move |e| {
            if has_field(e.file, "AnimData", "act_blendmode") {
                e.int(key, "act_blendmode", value)?;
            }
            Ok(())
        })
    }

    /// Create or replace a named NLA layer on an Object: an `NlaTrack` with one
    /// `NlaStrip` named `layer_name` and its own layered `bAction` holding
    /// `channels`. `combine` selects the Combine blend mode (4) instead of
    /// Replace (0). The strip starts at `first_frame`, maps the action range
    /// `first_frame..=last_frame`, and uses Hold Forward so frames before
    /// `first_frame` are untouched and frames after `last_frame` hold the last
    /// key. A strip with the same name is replaced in place. Returns the strip
    /// address.
    #[allow(clippy::type_complexity)]
    pub fn upsert_nla_layer(
        &mut self,
        obj: u64,
        layer_name: &str,
        combine: bool,
        first_frame: f32,
        last_frame: f32,
        channels: &[(String, Vec<(f64, Vec<f32>)>)],
    ) -> Result<u64> {
        if layer_name.is_empty()
            || layer_name.len() > 63
            || layer_name.contains('\0')
        {
            return Err(ShimError::value("invalid NLA layer name"));
        }
        if !first_frame.is_finite() || !last_frame.is_finite() || last_frame < first_frame {
            return Err(ShimError::value("invalid NLA layer frame range"));
        }
        let object = self.handle(Key::id(obj))?;
        if self.value(object)?.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        self.writable(object)?;
        let mut prepared: Vec<(String, Vec<Vec<(f32, f32)>>)> = Vec::new();
        for (path, keys) in channels {
            if path.is_empty() || path.contains('\0') || path.len() > 4096 {
                return Err(ShimError::value("invalid animation data path"));
            }
            if keys.is_empty() {
                continue;
            }
            let width = keys[0].1.len();
            if width == 0 {
                return Err(ShimError::value(format!(
                    "channel {path:?} has no components"
                )));
            }
            let mut frames = Vec::with_capacity(keys.len());
            for (frame, values) in keys {
                if values.len() != width {
                    return Err(ShimError::value(format!(
                        "channel {path:?} has {width} component(s), a key has {}",
                        values.len()
                    )));
                }
                if values.iter().any(|value| !value.is_finite()) {
                    return Err(ShimError::value(format!(
                        "non-finite key of {path:?}"
                    )));
                }
                let frame = self.frame_f32(Some(*frame))?;
                if frames.last().is_some_and(|last| *last >= frame) {
                    return Err(ShimError::value("keyframes must rise strictly"));
                }
                frames.push(frame);
            }
            let components: Vec<Vec<(f32, f32)>> = (0..width)
                .map(|component| {
                    frames
                        .iter()
                        .zip(keys)
                        .map(|(frame, (_, values))| (*frame, values[component]))
                        .collect()
                })
                .collect();
            prepared.push((path.clone(), components));
        }
        let first_frame = self.frame_f32(Some(f64::from(first_frame)))?;
        let last_frame = self.frame_f32(Some(f64::from(last_frame)))?;
        let blend_mode: i64 = if combine { 4 } else { 0 };
        self.transaction(move |engine| {
            let object = engine.handle(Key::id(obj))?;
            let adt = engine.animation_data_create(object)?;
            let adt_old = adt.old();
            let adt_key = Key::data(obj, adt_old);
            let mut existing: Option<(u64, u64, i32)> = None;
            {
                let adt_value = engine.value(adt)?;
                'tracks: for track in adt_value.list("nla_tracks") {
                    for strip in track.list("strips") {
                        if strip.ty() == "NlaStrip" && strip.string("name") == layer_name {
                            existing = Some((
                                strip.old(),
                                strip.ptr("act"),
                                strip.int("action_slot_handle") as i32,
                            ));
                            break 'tracks;
                        }
                    }
                }
            }
            let mut action_old = 0u64;
            let mut slot_hint = 0i32;
            if let Some((_, act, slot)) = existing
                && act != 0
                && engine
                    .document()
                    .get(act)
                    .and_then(ba_blend::rig::action)
                    .is_some_and(|action| !action.slots.is_empty())
            {
                action_old = act;
                slot_hint = slot;
            }
            let owner = engine.animation_owner(object, "location")?;
            let action_old = engine.edit(move |e| -> Result<u64> {
                let mut container = prepare_unbound_action_container(
                    e,
                    &owner,
                    if action_old != 0 {
                        Some(action_old)
                    } else {
                        None
                    },
                    slot_hint,
                )?;
                if action_old != 0 {
                    let old_curves: Vec<CurveSpec> = std::mem::take(&mut container.curves);
                    for curve in old_curves {
                        delete_curve_blocks(
                            e,
                            container.namespace_owner,
                            container.layered,
                            false,
                            curve.addr,
                            curve.bezt_old,
                            curve.path_old,
                        )?;
                    }
                    finalize_container(e, &container)?;
                }
                for (path, components) in &prepared {
                    for (array_index, keys) in components.iter().enumerate() {
                        upsert_curve_keys(
                            e,
                            &mut container,
                            path,
                            array_index as i32,
                            keys,
                            false,
                            true,
                        )?;
                    }
                }
                finalize_container(e, &container)?;
                Ok(container.namespace_owner)
            })?;
            let action_value = engine
                .document()
                .get(action_old)
                .filter(|value| value.ty() == "bAction")
                .ok_or_else(|| ShimError::missing("new NLA action is missing"))?;
            let parsed = ba_blend::rig::action(action_value)
                .ok_or_else(|| ShimError::invalid("invalid NLA action block"))?;
            let slot = parsed
                .slots
                .iter()
                .find(|slot| slot.handle == slot_hint)
                .or_else(|| parsed.slots.first())
                .ok_or_else(|| ShimError::invalid("NLA action has no slot"))?;
            let slot_handle = slot.handle;
            let slot_name = slot.name.clone();
            let existing_strip = existing.map(|(strip, _, _)| strip);
            let end = if last_frame > first_frame {
                last_frame
            } else {
                first_frame + 1.0
            };
            let layer_name = layer_name.to_owned();
            engine.edit(move |e| -> Result<u64> {
                let strip_old = match existing_strip {
                    Some(strip_old) => strip_old,
                    None => {
                        let track_index = e.value(adt_key)?.list("nla_tracks").count() as i64;
                        let track = e.add(obj, "NlaTrack", 1)?;
                        if has_field(e.file, "NlaTrack", "flag") {
                            e.int(track, "flag", 0)?;
                        }
                        if has_field(e.file, "NlaTrack", "index") {
                            e.int(track, "index", track_index)?;
                        }
                        if has_field(e.file, "NlaTrack", "name") {
                            e.string(track, "name", &layer_name)?;
                        }
                        e.push(adt_key, "nla_tracks", track)?;
                        let strip = e.add(obj, "NlaStrip", 1)?;
                        if has_field(e.file, "NlaStrip", "name") {
                            e.string(strip, "name", &layer_name)?;
                        }
                        e.push(track, "strips", strip)?;
                        strip.old
                    }
                };
                let strip_key = Key::data(obj, strip_old);
                e.ptr(strip_key, "act", action_old)?;
                let slot_field = if has_field(e.file, "NlaStrip", "action_slot_handle") {
                    "action_slot_handle"
                } else {
                    "slot_handle"
                };
                e.int(strip_key, slot_field, i64::from(slot_handle))?;
                if has_field(e.file, "NlaStrip", "action_slot_name") {
                    e.string(strip_key, "action_slot_name", &slot_name)?;
                }
                for (field, value) in [
                    ("influence", 1.0_f32),
                    ("strip_time", 0.0_f32),
                    ("start", first_frame),
                    ("end", end),
                    ("actstart", first_frame),
                    ("actend", end),
                    ("repeat", 1.0_f32),
                    ("scale", 1.0_f32),
                    ("blendin", 0.0_f32),
                    ("blendout", 0.0_f32),
                ] {
                    if has_field(e.file, "NlaStrip", field) {
                        e.floats(strip_key, field, &[value])?;
                    }
                }
                for (field, value) in [
                    ("blendmode", blend_mode),
                    ("extendmode", 1_i64),
                    ("type", 0_i64),
                    ("flag", 0_i64),
                ] {
                    if has_field(e.file, "NlaStrip", field) {
                        e.int(strip_key, field, value)?;
                    }
                }
                Ok(strip_old)
            })
        })
    }

    /// Ensure an F-Curve exists in `action` for `(datablock, data_path, index)`, creating the
    /// action's layered slot/layer/strip/channelbag (and binding `datablock.animation_data`'s
    /// slot if bound to `action`) when needed.
    pub fn action_fcurve_ensure_for_datablock(
        &mut self,
        action: Handle,
        datablock: Handle,
        path: &str,
        index: i32,
    ) -> Result<Handle> {
        if self.value(action)?.ty() != "bAction" {
            return Err(ShimError::invalid("expected an Action"));
        }
        if path.is_empty() || path.contains('\0') || path.len() > 4096 {
            return Err(ShimError::value("invalid animation data path"));
        }
        let array_index = index.max(0);
        self.writable(action)?;
        let mut owner = self.animation_owner(datablock, path)?;
        owner.bind_datablock = owner.action_old == action.old();
        owner.action_old = action.old();
        if !owner.bind_datablock {
            owner.slot_handle = 0;
        } else {
            self.writable(datablock)?;
        }
        let action_path = owner.action_path.clone();
        let action_owner = action.old();
        let curve_old = self.edit(move |e| {
            let mut container = prepared_container(e, &owner)?;
            if let Some(found) = container
                .curves
                .iter()
                .find(|c| c.path == action_path && c.array_index == array_index)
            {
                return Ok(found.addr);
            }
            let new = create_fcurve(e, container.namespace_owner, &action_path, array_index, &[])?;
            let curve = new.key;
            let path_old = new.path_old;
            if !container.layered {
                e.push(container.owner_key, "curves", curve)?;
            }
            container.curves.push(CurveSpec {
                addr: curve.old,
                path_old,
                bezt_old: 0,
                path: action_path,
                array_index,
                keys: Vec::new(),
            });
            finalize_container(e, &container)?;
            Ok(curve.old)
        })?;
        self.handle(Key::data(action_owner, curve_old))
    }

    pub fn fcurve_keyframe_count(&self, curve: Handle) -> Result<usize> {
        let v = self.value(curve)?;
        if v.ty() != "FCurve" {
            return Err(ShimError::invalid("expected an FCurve"));
        }
        Ok(if v.ptr("fpt") != 0 { 0 } else { usize::try_from(v.int("totvert").max(0)).unwrap_or(0) })
    }

    pub fn fcurve_keyframe_points_add(&mut self, curve: Handle, count: usize) -> Result<()> {
        let v = self.value(curve)?;
        if v.ty() != "FCurve" {
            return Err(ShimError::invalid("expected an FCurve"));
        }
        self.writable(curve)?;
        if v.ptr("fpt") != 0 { return Err(ShimError::value("cannot add keys to a sampled F-Curve")); }
        if count == 0 {
            return Ok(());
        }
        let existing = usize::try_from(v.int("totvert").max(0)).unwrap_or(0);
        let total = existing
            .checked_add(count)
            .ok_or_else(|| ShimError::range("invalid keyframe count"))?;
        let old_bezt = v.ptr("bezt");
        let owner = curve.owner();
        let curve_key = curve.key;
        self.edit(move |e| {
            let layout = bez_layout(e.file)?;
            let endian = e.file.header().endian;
            let new_block = e.add(owner, "BezTriple", total)?;
            let old_bytes = if old_bezt != 0 && existing > 0 {
                e.bytes(Key::data(owner, old_bezt))
                    .ok()
                    .and_then(|b| b.get(..existing * layout.size))
                    .map(|s| s.to_vec())
            } else {
                None
            };
            {
                let dst = e.bytes_mut(new_block)?;
                let copy_n = if let Some(src) = &old_bytes {
                    dst[..src.len()].copy_from_slice(src);
                    existing
                } else {
                    0
                };
                for i in copy_n..total {
                    let base = i * layout.size;
                    let key = KeyData::new(0.0, 0.0);
                    let coords = [
                        key.handle_left[0],
                        key.handle_left[1],
                        0.0,
                        key.frame,
                        key.value,
                        0.0,
                        key.handle_right[0],
                        key.handle_right[1],
                        0.0,
                    ];
                    for (j, val) in coords.into_iter().enumerate() {
                        put_f32(dst, base + layout.vec.offset + j * 4, val, endian)?;
                    }
                    put_optional_uint(dst, base, layout.ipo, u64::from(key.interpolation), endian)?;
                    put_optional_uint(
                        dst,
                        base,
                        layout.h1,
                        u64::from(key.handle_left_type),
                        endian,
                    )?;
                    put_optional_uint(
                        dst,
                        base,
                        layout.h2,
                        u64::from(key.handle_right_type),
                        endian,
                    )?;
                    put_optional_uint(dst, base, layout.f1, u64::from(key.f1), endian)?;
                    put_optional_uint(dst, base, layout.f2, u64::from(key.f2), endian)?;
                    put_optional_uint(dst, base, layout.f3, u64::from(key.f3), endian)?;
                }
            }
            e.ptr(curve_key, "bezt", new_block.old)?;
            e.int(curve_key, "totvert", total as i64)?;
            if old_bezt != 0 {
                let _ = e.delete(Key::data(owner, old_bezt));
            }
            Ok(())
        })
    }

    pub fn fcurve_foreach_key_points(&mut self, curve: Handle, attr: &str, values: &mut [u8], write: bool) -> Result<()> {
        let count = self.fcurve_keyframe_count(curve)?;
        let layout = bez_layout(self.document())?;
        let column = BezColumn::from_attr(&layout, attr)?;
        let width = column.width();
        if values.len() != count * width * 4 {
            return Err(ShimError::value(format!("foreach({attr:?}): expected {} floats, got {}", count * width, values.len() / 4)));
        }
        if count == 0 { return Ok(()); }
        let raw = self.value(curve)?;
        let endian = self.document().header().endian;
        let bytes = raw.data("bezt").filter(|b| b.len() >= count * layout.size)
            .ok_or_else(|| ShimError::invalid("truncated BezTriple array"))?;
        if !write {
            for (row, dst) in bytes.chunks_exact(layout.size).zip(values.chunks_exact_mut(width * 4)) {
                for (i, item) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    *item = column.read(row, endian, i).to_le_bytes();
                }
            }
            return Ok(());
        }
        let floats = |b: &[u8]| f32::from_le_bytes(b.try_into().unwrap());
        if values.chunks_exact(4).any(|b| !floats(b).is_finite()) {
            return Err(ShimError::value("non-finite Keyframe value"));
        }
        self.writable(curve)?;
        let key = Key::data(curve.owner(), raw.ptr("bezt"));
        self.edit(|e| {
            for (row, src) in e.bytes_mut(key)?.chunks_exact_mut(layout.size).zip(values.chunks_exact(width * 4)) {
                let pair = [floats(&src[..4]), if width == 2 { floats(&src[4..]) } else { 0. }];
                column.write(row, endian, &pair[..width])?;
            }
            Ok(())
        })
    }

    pub fn fcurve_keyframe_points_get_co(&self, curve: Handle) -> Result<Vec<f32>> {
        let v = self.value(curve)?;
        if v.ty() != "FCurve" {
            return Err(ShimError::invalid("expected an FCurve"));
        }
        let total = usize::try_from(v.int("totvert").max(0)).unwrap_or(0);
        if total == 0 {
            return Ok(Vec::new());
        }
        let layout = bez_layout(self.document())?;
        let endian = self.document().header().endian;
        let bytes = v
            .data("bezt")
            .ok_or_else(|| ShimError::missing("FCurve has no BezTriple block"))?;
        let read_f32 = |off: usize| -> Result<f32> {
            let chunk = bytes
                .get(off..off + 4)
                .ok_or_else(|| ShimError::invalid("truncated BezTriple"))?;
            let raw: [u8; 4] = chunk.try_into().unwrap();
            Ok(f32::from_bits(endian.u32(raw)))
        };
        let mut out = Vec::with_capacity(total * 2);
        for i in 0..total {
            let base = i * layout.size + layout.vec.offset;
            out.push(read_f32(base + 12)?);
            out.push(read_f32(base + 16)?);
        }
        Ok(out)
    }

    pub fn fcurve_keyframe_points_set_co(&mut self, curve: Handle, co: &[f32]) -> Result<()> {
        let v = self.value(curve)?;
        if v.ty() != "FCurve" {
            return Err(ShimError::invalid("expected an FCurve"));
        }
        self.writable(curve)?;
        let total = usize::try_from(v.int("totvert").max(0)).unwrap_or(0);
        if co.len() != total * 2 {
            return Err(ShimError::value(format!(
                "foreach_set('co'): expected {} floats, got {}",
                total * 2,
                co.len()
            )));
        }
        if co.iter().any(|x| !x.is_finite()) {
            return Err(ShimError::value("non-finite keyframe coordinate"));
        }
        if total == 0 {
            return Ok(());
        }
        let bezt_old = v.ptr("bezt");
        if bezt_old == 0 {
            return Err(ShimError::missing("FCurve has no BezTriple block"));
        }
        let owner = curve.owner();
        let bezt_key = Key::data(owner, bezt_old);
        let co = co.to_vec();
        self.edit(move |e| {
            let layout = bez_layout(e.file)?;
            let endian = e.file.header().endian;
            let dst = e.bytes_mut(bezt_key)?;
            for i in 0..total {
                let frame = co[i * 2];
                let val = co[i * 2 + 1];
                let base = i * layout.size + layout.vec.offset;
                let coords = [
                    frame - 1.0 / 3.0,
                    val,
                    0.0,
                    frame,
                    val,
                    0.0,
                    frame + 1.0 / 3.0,
                    val,
                    0.0,
                ];
                for (j, x) in coords.into_iter().enumerate() {
                    put_f32(dst, base + j * 4, x, endian)?;
                }
            }
            Ok(())
        })
    }

    pub fn fcurve_update(&mut self, curve: Handle) -> Result<()> {
        let v = self.value(curve)?;
        if v.ty() != "FCurve" {
            return Err(ShimError::invalid("expected an FCurve"));
        }
        self.writable(curve)?;
        let total = usize::try_from(v.int("totvert").max(0)).unwrap_or(0);
        let bezt_old = v.ptr("bezt");
        let owner = curve.owner();
        if total <= 1 || bezt_old == 0 {
            return Ok(());
        }
        let bezt_key = Key::data(owner, bezt_old);
        self.transaction(|engine| {
        engine.edit(move |e| {
            let layout = bez_layout(e.file)?;
            let endian = e.file.header().endian;
            let time = layout.vec.offset + 12;
            let bytes = e.bytes_mut(bezt_key)?;
            let mut rows: Vec<_> = bytes.chunks_exact(layout.size).take(total).map(<[u8]>::to_vec).collect();
            rows.sort_by(|a, b| {
                let frame = |row: &[u8]| {
                    f32::from_bits(endian.u32([row[time], row[time + 1], row[time + 2], row[time + 3]]))
                };
                frame(a).total_cmp(&frame(b))
            });
            for (row, sorted) in bytes.chunks_exact_mut(layout.size).zip(rows) {
                row.copy_from_slice(&sorted);
            }
            Ok(())
        })?;
        // The handle pass reads the sorted keys, so it needs its own edit.
        engine.edit(|e| author::recalculate_editor_handles(e, curve.key))
        })?;
        // Blender tags the Action, not just the edited F-Curve, for animation evaluation.
        Ok(())
    }
}

fn json_number(value: &serde_json::Value) -> Option<f32> {
    match value {
        serde_json::Value::Number(number) => number.as_f64().map(|value| value as f32),
        serde_json::Value::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn json_components(value: &serde_json::Value) -> Result<Vec<f32>> {
    match value {
        serde_json::Value::Number(_) | serde_json::Value::Bool(_) => json_number(value)
            .map(|v| vec![v])
            .ok_or_else(|| ShimError::value("invalid scalar property")),
        serde_json::Value::Array(values) => values
            .iter()
            .map(|value| {
                json_number(value).ok_or_else(|| ShimError::value("invalid vector property"))
            })
            .collect(),
        serde_json::Value::Object(map) => {
            if let (Some(w), Some(x), Some(y), Some(z)) =
                (map.get("w"), map.get("x"), map.get("y"), map.get("z"))
            {
                return [w, x, y, z]
                    .into_iter()
                    .map(|value| {
                        json_number(value)
                            .ok_or_else(|| ShimError::value("invalid quaternion property"))
                    })
                    .collect();
            }
            if let (Some(x), Some(y), Some(z)) = (map.get("x"), map.get("y"), map.get("z")) {
                return [x, y, z]
                    .into_iter()
                    .map(|value| {
                        json_number(value)
                            .ok_or_else(|| ShimError::value("invalid vector property"))
                    })
                    .collect();
            }
            Err(ShimError::value("property is not numeric"))
        }
        _ => Err(ShimError::value("property is not numeric")),
    }
}

fn read_field_floats(file: &Blend<'_>, value: Value<'_>, field: &str) -> Option<Vec<f32>> {
    let field_value = value.field(field)?;
    let endian = file.header().endian;
    let bytes = field_value.bytes();
    match field_value.ty() {
        "float" => Some(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&chunk| endian.f32(chunk))
                .collect(),
        ),
        "double" => Some(
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|&chunk| f64::from_bits(endian.u64(chunk)) as f32)
                .collect(),
        ),
        "int" => {
            let chunk: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
            Some(vec![endian.u32(chunk) as i32 as f32])
        }
        "uint" => {
            let chunk: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
            Some(vec![endian.u32(chunk) as f32])
        }
        "short" => {
            let chunk: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
            Some(vec![endian.u16(chunk) as i16 as f32])
        }
        "ushort" => {
            let chunk: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
            Some(vec![endian.u16(chunk) as f32])
        }
        "char" => Some(vec![*bytes.first()? as i8 as f32]),
        "uchar" | "bool" => Some(vec![f32::from(*bytes.first()?)]),
        _ => None,
    }
}

fn simple_property_values(file: &Blend<'_>, value: Value<'_>, path: &str) -> Option<Vec<f32>> {
    if path.is_empty() || path.contains('[') {
        return None;
    }
    let ty = value.ty();
    if ty == "Scene" {
        match path {
            "render.compositor_device" => return read_field_floats(file, value, "r.compositor_device"),
            "render.motion_blur_position" => return read_field_floats(file, value, "r.motion_blur_position"),
            _ => {}
        }
    }
    if ty == "Object" {
        match path {
            "location" => return read_field_floats(file, value, "loc"),
            "rotation_euler" => return read_field_floats(file, value, "rot"),
            "rotation_quaternion" => return read_field_floats(file, value, "quat"),
            "rotation_axis_angle" => {
                let angle = read_field_floats(file, value, "rotAngle")?
                    .first()
                    .copied()?;
                let axis = read_field_floats(file, value, "rotAxis")?;
                if axis.len() < 3 {
                    return None;
                }
                return Some(vec![angle, axis[0], axis[1], axis[2]]);
            }
            "scale" => {
                return read_field_floats(file, value, "scale")
                    .or_else(|| read_field_floats(file, value, "size"));
            }
            "delta_location" => return read_field_floats(file, value, "dloc"),
            "delta_rotation_euler" => return read_field_floats(file, value, "drot"),
            "delta_rotation_quaternion" => return read_field_floats(file, value, "dquat"),
            "delta_scale" => return read_field_floats(file, value, "dscale"),
            "rotation_mode" => return read_field_floats(file, value, "rotmode"),
            _ => {}
        }
    }
    if ty == "bPoseChannel" {
        match path {
            "location" => return read_field_floats(file, value, "loc"),
            "rotation_euler" => return read_field_floats(file, value, "eul"),
            "rotation_quaternion" => return read_field_floats(file, value, "quat"),
            "rotation_axis_angle" => {
                let angle = read_field_floats(file, value, "rotAngle")?
                    .first()
                    .copied()?;
                let axis = read_field_floats(file, value, "rotAxis")?;
                if axis.len() < 3 {
                    return None;
                }
                return Some(vec![angle, axis[0], axis[1], axis[2]]);
            }
            "scale" => return read_field_floats(file, value, "size"),
            "rotation_mode" => return read_field_floats(file, value, "rotmode"),
            _ => {}
        }
    }
    if ty == "KeyBlock" && path == "value" {
        return read_field_floats(file, value, "curval");
    }
    if ty == "bNodeSocket"
        && path == "default_value"
        && let Some(default) = value.follow("default_value")
    {
        return read_field_floats(file, default, "value");
    }
    if ty == "Camera" {
        let field = match path {
            "sensor_width" => Some("sensor_x"),
            "sensor_height" => Some("sensor_y"),
            _ => None,
        };
        if let Some(field) = field {
            return read_field_floats(file, value, field);
        }
        match path {
            "dof.focus_distance"
            | "dof.aperture_fstop"
            | "dof.aperture_blades"
            | "dof.aperture_rotation"
            | "dof.aperture_ratio" => return read_field_floats(file, value, path),
            "dof.use_dof" => {
                return Some(vec![if value.int("dof.flag") & 1 != 0 {
                    1.0
                } else {
                    0.0
                }]);
            }
            _ => {}
        }
    }
    if (ty == "Lamp" || ty == "Light") && path == "energy" {
        return read_field_floats(file, value, "energy_new")
            .or_else(|| read_field_floats(file, value, "energy"));
    }
    read_field_floats(file, value, path)
}

fn attach_adt(
    e: &mut Edit<'_>,
    owner: &AnimOwner,
    action_old: u64,
    slot_handle: i32,
) -> Result<()> {
    if !owner.bind_datablock { return Ok(()); }
    let new_adt = owner.adt_old == 0;
    let adt_key = if owner.adt_old != 0 {
        Key::data(owner.namespace_owner, owner.adt_old)
    } else {
        let adt = e.add(owner.namespace_owner, "AnimData", 1)?;
        e.ptr(owner.target_key, "adt", adt.old)?;
        adt
    };
    let previous = if new_adt { 0 } else { read_edit_ptr(e, adt_key, "action")? };
    if previous != action_old {
        author::action_users(e, previous, -1)?;
        author::action_users(e, action_old, 1)?;
    }
    e.ptr(adt_key, "action", action_old)?;
    let slot_field = if has_field(e.file, "AnimData", "slot_handle") {
        "slot_handle"
    } else if has_field(e.file, "AnimData", "action_slot_handle") {
        "action_slot_handle"
    } else {
        return Err(ShimError::unsupported("AnimData has no slot handle"));
    };
    e.int(adt_key, slot_field, i64::from(slot_handle))?;
    if new_adt && has_field(e.file, "AnimData", "act_influence") {
        e.floats(adt_key, "act_influence", &[1.0])?;
    }
    let identifier_field = ["last_slot_identifier", "slot_name"].into_iter().find(|f| has_field(e.file, "AnimData", f));
    if slot_handle != 0 && let Some(field) = identifier_field {
        let slot_name = e.file.get(action_old).and_then(|action| action.pointers("slot_array")
            .filter_map(|old| action.get(old)).find(|slot| slot.int("handle") == i64::from(slot_handle)))
            .map_or_else(|| format!("{}{}", owner.code, owner.owner_name), |s| s.string(slot_name_field(s.file())).to_owned());
        write_text_field(e, owner.namespace_owner, adt_key, "AnimData", field, &slot_name)?;
    }
    Ok(())
}

// Resolve an existing binding through the Action's RNA pointers, not a decode
// of every user's keys. Most authored slot handles are in allocation order;
// keep the verified lookup and the same handle lookup for reordered arrays.
fn action_item<'a>(
    owner: Value<'a>, array: &str, count: &str, field: &str, handle: i32,
) -> Option<Value<'a>> {
    let len = owner.int(count).max(0) as usize;
    let item = |old| owner.get(old).filter(|item| item.int(field) == i64::from(handle));
    let first = owner.get(owner.pointers(array).next()?)?;
    if let Ok(index) = usize::try_from(i64::from(handle) - first.int(field))
        && index < len
        && let Some(found) = owner.pointers(array).nth(index).and_then(item)
    {
        return Some(found);
    }
    owner.pointers(array).take(len).find_map(item)
}

fn bound_layered_container(
    file: &Blend<'_>, action: Value<'_>, owner: &AnimOwner,
) -> Option<(Container, u64)> {
    if !owner.bind_datablock || owner.slot_handle <= 0 || action.int("layer_array_num") != 1
        || action.ptr("curves.first") != 0
    {
        return None;
    }
    let slot = action_item(action, "slot_array", "slot_array_num", "handle", owner.slot_handle)?;
    let layer = action.get(action.pointers("layer_array").next()?)?;
    if layer.int("strip_array_num") != 1 { return None; }
    let strip = action.get(layer.pointers("strip_array").next()?)?;
    let index = usize::try_from(strip.int("data_index")).ok()?;
    if strip.int("strip_type") != 0 || index >= action.int("strip_keyframe_data_array_num") as usize {
        return None;
    }
    let data = action.get(action.pointers("strip_keyframe_data_array").nth(index)?)?;
    let bag = action_item(data, "channelbag_array", "channelbag_array_num", "slot_handle", owner.slot_handle)?;
    let path = fcurve_path_field(file).ok()?;
    let count = usize::try_from(bag.int("fcurve_array_num")).ok()?;
    let mut curves = Vec::with_capacity(count);
    for old in bag.pointers("fcurve_array").take(count) {
        let curve = ba_blend::rig::driver_curve(action.get(old)?)?;
        curves.push(curve_spec_from_file(action, &curve, path));
    }
    if curves.len() != count { return None; }
    let container = Container {
        namespace_owner: action.old(),
        owner_key: Key::data(action.old(), bag.old()),
        layered: true,
        curves,
        alias_curves: HashSet::new(),
    };
    Some((container, slot.old()))
}

fn prepared_container(e: &mut Edit<'_>, owner: &AnimOwner) -> Result<Container> {
    let file = e.file;
    let supported = layered_supported(file);
    if owner.action_old != 0 {
        let action_value = file
            .get(owner.action_old)
            .filter(|value| value.ty() == "bAction");
        let Some(action_value) = action_value else {
            return Err(ShimError::missing(format!(
                "missing action {:#x}",
                owner.action_old
            )));
        };
        if supported && let Some((container, slot)) = bound_layered_container(file, action_value, owner) {
            let action = Key::id(owner.action_old);
            if action_value.field("idroot").is_some() && action_value.int("idroot") == 0 {
                e.int(action, "idroot", i64::from(owner.idtype))?;
            }
            if action_value.field("last_slot_handle").is_some()
                && action_value.int("last_slot_handle") < i64::from(owner.slot_handle)
            {
                e.int(action, "last_slot_handle", i64::from(owner.slot_handle))?;
            }
            let adt = Key::data(owner.namespace_owner, owner.adt_old);
            let slot = e.value(Key::data(owner.action_old, slot))?;
            if let Some(field) = ["last_slot_identifier", "slot_name"].into_iter()
                .find(|field| has_field(file, "AnimData", field))
            {
                let identifier = slot.string(slot_name_field(file));
                if e.value(adt)?.string(field) != identifier {
                    write_text_field(e, owner.namespace_owner, adt, "AnimData", field, identifier)?;
                }
            }
            return Ok(container);
        }
        let parsed = e.read_action(action_value)
            .ok_or_else(|| ShimError::invalid("invalid action block"))?;
        let use_layered = !parsed.layers.is_empty() || (parsed.fcurves.is_empty() && supported);
        if !use_layered {
            let path_field = fcurve_path_field(file)?;
            let curves = parsed
                .fcurves
                .iter()
                .map(|curve| curve_spec_from_file(action_value, curve, path_field))
                .collect();
            attach_adt(e, owner, owner.action_old, owner.slot_handle)?;
            return Ok(Container {
                namespace_owner: owner.action_old,
                owner_key: Key::id(owner.action_old),
                layered: false,
                curves,
                alias_curves: HashSet::new(),
            });
        }
        if !supported {
            return Err(ShimError::unsupported(
                "layered actions are not supported by this blend schema",
            ));
        }
        let plan = plan_layered(
            file,
            Some((action_value, &parsed)),
            owner.slot_handle,
            owner.code,
            &owner.owner_name,
        )?;
        return prepare_layered(e, owner, plan);
    }
    if supported {
        let plan = plan_layered(file, None, 0, owner.code, &owner.owner_name)?;
        return prepare_layered(e, owner, plan);
    }
    // Very old files without layered action fields get a legacy curves list.
    let name = unique_name(file, Kind::Action, &format!("{}Action", owner.owner_name))?;
    let action = e.add_id(Kind::Action, &name)?;
    if has_field(file, "bAction", "idroot") {
        e.int(action, "idroot", i64::from(owner.idtype))?;
    }
    attach_adt(e, owner, action.old, 0)?;
    Ok(Container {
        namespace_owner: action.old,
        owner_key: action,
        layered: false,
        curves: Vec::new(),
        alias_curves: HashSet::new(),
    })
}

fn prepare_layered(e: &mut Edit<'_>, owner: &AnimOwner, plan: LayeredPlan) -> Result<Container> {
    prepare_layered_with(e, owner, plan, true)
}

fn prepare_layered_with(
    e: &mut Edit<'_>,
    owner: &AnimOwner,
    plan: LayeredPlan,
    attach: bool,
) -> Result<Container> {
    let file = e.file;
    let action_key = if plan.action_is_new {
        let name = unique_name(file, Kind::Action, &format!("{}Action", owner.owner_name))?;
        let action = e.add_id(Kind::Action, &name)?;
        if has_field(file, "bAction", "idroot") {
            e.int(action, "idroot", i64::from(owner.idtype))?;
        }
        if has_field(e.file, "bAction", "last_slot_handle") {
            e.int(action, "last_slot_handle", 0)?;
        }
        action
    } else {
        Key::id(plan.action_old)
    };
    let action_old = action_key.old;
    if plan.idroot == 0 && has_field(e.file, "bAction", "idroot") {
        e.int(action_key, "idroot", i64::from(owner.idtype))?;
    }
    let (_slot_old, handle) = if let Some(slot) = &plan.chosen_slot {
        (slot.old, slot.handle)
    } else {
        let handle = plan.new_slot_handle.max(1);
        let slot = e.add(action_old, "ActionSlot", 1)?;
        let name_field = slot_name_field(e.file);
        let slot_name = format!("{}{}", owner.code, owner.owner_name);
        write_text_field(e, action_old, slot, "ActionSlot", name_field, &slot_name)?;
        if has_field(e.file, "ActionSlot", "idtype") {
            e.int(slot, "idtype", i64::from(owner.idtype))?;
        }
        e.int(slot, "handle", i64::from(handle))?;
        if has_field(e.file, "ActionSlot", "slot_flags") {
            e.int(slot, "slot_flags", 1)?;
        } else if has_field(e.file, "ActionSlot", "flag") {
            e.int(slot, "flag", 1)?;
        }
        let mut addrs = plan.slot_addrs;
        addrs.push(slot.old);
        write_ptr_array(
            e,
            action_old,
            action_key,
            "slot_array",
            "slot_array_num",
            &addrs,
        )?;
        (slot.old, handle)
    };
    if has_field(e.file, "bAction", "last_slot_handle") {
        let last = plan.last_slot_handle.max(handle);
        e.int(action_key, "last_slot_handle", i64::from(last))?;
    }
    let (layer_key, layer_strips) = if let Some((old, addrs)) = plan.chosen_layer {
        (Key::data(action_old, old), addrs)
    } else {
        let layer = e.add(action_old, "ActionLayer", 1)?;
        if has_field(e.file, "ActionLayer", "name") {
            write_text_field(e, action_old, layer, "ActionLayer", "name", "Layer")?;
        }
        if has_field(e.file, "ActionLayer", "influence") {
            e.floats(layer, "influence", &[1.0])?;
        }
        let mut addrs = plan.layer_addrs;
        addrs.push(layer.old);
        write_ptr_array(
            e,
            action_old,
            action_key,
            "layer_array",
            "layer_array_num",
            &addrs,
        )?;
        (layer, Vec::new())
    };
    let (_strip_key, strip_data_key, channelbag_addrs) = if let Some(strip) = plan.chosen_strip {
        (
            Key::data(action_old, strip.old),
            Key::data(action_old, strip.strip_data_old),
            strip.channelbag_addrs,
        )
    } else {
        let data_index = plan.strip_data_addrs.len() as i32;
        let strip = e.add(action_old, "ActionStrip", 1)?;
        e.int(strip, "strip_type", 0)?;
        e.int(strip, "data_index", i64::from(data_index))?;
        if has_field(e.file, "ActionStrip", "frame_start") {
            e.floats(strip, "frame_start", &[DEFAULT_FRAME_START])?;
        }
        if has_field(e.file, "ActionStrip", "frame_end") {
            e.floats(strip, "frame_end", &[DEFAULT_FRAME_END])?;
        }
        if has_field(e.file, "ActionStrip", "frame_offset") {
            e.floats(strip, "frame_offset", &[0.0])?;
        }
        let mut strip_addrs = layer_strips;
        strip_addrs.push(strip.old);
        write_ptr_array(
            e,
            action_old,
            layer_key,
            "strip_array",
            "strip_array_num",
            &strip_addrs,
        )?;
        let strip_data = e.add(action_old, "ActionStripKeyframeData", 1)?;
        let mut data_addrs = plan.strip_data_addrs;
        data_addrs.push(strip_data.old);
        write_ptr_array(
            e,
            action_old,
            action_key,
            "strip_keyframe_data_array",
            "strip_keyframe_data_array_num",
            &data_addrs,
        )?;
        (strip, strip_data, Vec::new())
    };
    let (bag_key, curves) = if let Some(bag_old) = plan.chosen_bag {
        (Key::data(action_old, bag_old), plan.curves)
    } else {
        let bag = e.add(action_old, "ActionChannelBag", 1)?;
        e.int(bag, "slot_handle", i64::from(handle))?;
        let mut addrs = channelbag_addrs;
        addrs.push(bag.old);
        write_ptr_array(
            e,
            action_old,
            strip_data_key,
            "channelbag_array",
            "channelbag_array_num",
            &addrs,
        )?;
        (bag, Vec::new())
    };
    if attach {
        attach_adt(e, owner, action_old, handle)?;
    }
    Ok(Container {
        namespace_owner: action_old,
        owner_key: bag_key,
        layered: true,
        curves,
        alias_curves: plan.alias_curves,
    })
}

/// The prefix includes the escaped name and closing collection bracket.
pub(super) fn vse_curve_prefix(path: &str) -> Option<&str> {
    const PREFIX: &str = "sequence_editor.strips_all[\"";
    let prefix = if path.starts_with(PREFIX) { PREFIX } else { "sequence_editor.sequences_all[\"" };
    let rest = path.strip_prefix(prefix)?;
    let mut escaped = false;
    for (i, byte) in rest.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return (rest.as_bytes().get(i + 1) == Some(&b']'))
                .then(|| &path[..prefix.len() + i + 2]);
        }
    }
    None
}

type VseCurveList = (Key, bool, Vec<u64>);

fn vse_slot_curves(action: Value<'_>, slot: i64, lists: &mut Vec<VseCurveList>) {
    if action.ptr("id.lib") != 0 { return; }
    let owner = action.old();
    let legacy: Vec<_> = action.list("curves").map(|fc| fc.old()).collect();
    if !legacy.is_empty() {
        lists.push((Key::id(owner), false, legacy));
    }
    let mut seen = HashSet::new();
    for data in action.pointers("strip_keyframe_data_array").filter_map(|p| action.local_get(p)) {
        for bag in data.pointers("channelbag_array").filter_map(|p| action.local_get(p)) {
            if bag.int("slot_handle") == slot && seen.insert(bag.old()) {
                lists.push((Key::data(owner, bag.old()), true,
                    value_addr_array(action.file(), bag, "fcurve_array", "fcurve_array_num")));
            }
        }
    }
}

fn vse_bound_curves(scene: Value<'_>) -> impl Iterator<Item = VseCurveList> {
    let mut lists = Vec::new();
    if let Some(adt) = scene.follow("adt") && let Some(action) = adt.follow("action") {
        vse_slot_curves(action, adt.int("slot_handle"), &mut lists);
    }
    lists.into_iter()
}

pub(super) fn vse_remove_curves(e:&mut Edit<'_>,scene:Value<'_>,prefixes:&HashSet<String>)->Result<()>{
    if scene.ptr("adt")==0 || prefixes.is_empty(){return Ok(());}
    let path_field=fcurve_path_field(e.file)?;
    let mut remove=std::collections::BTreeMap::new();
    for (list,layered,mut curves) in vse_bound_curves(scene) {
        let action=Key::id(list.owner).value(e.file)?;
        let mut indices=Vec::new();
        for (i,&old) in curves.iter().enumerate() {
            let Some(curve)=action.local_get(old) else{continue;};
            if !vse_curve_prefix(curve.string(path_field)).is_some_and(|p|prefixes.contains(p)){continue;}
            let entry=remove.entry((list.owner,old)).or_insert((false,curve.ptr("bezt"),curve.ptr(path_field)));
            entry.0|=!layered;
            if layered{indices.push(i);}
        }
        if !indices.is_empty(){
            for i in indices.into_iter().rev(){
                update_channel_bag_groups(e,list,list.owner,i)?;
                curves.remove(i);
            }
            write_ptr_array(e,list.owner,list,"fcurve_array","fcurve_array_num",&curves)?;
        }
    }
    for ((owner,curve),(legacy,bezt,path)) in remove {
        delete_curve_blocks(e,owner,!legacy,false,curve,bezt,path)?;
    }
    Ok(())
}

pub(super) fn vse_rename_curves(e:&mut Edit<'_>,scene:Value<'_>,before:&str,after:&str)->Result<()>{
    if before == after { return Ok(()); }
    super::drivers::rename_driver_targets(e, scene.old(), before, after)?;
    let Some(adt) = scene.follow("adt") else { return Ok(()); };
    let field=fcurve_path_field(e.file)?;
    let mut seen=HashSet::new();
    let mut rename=|e:&mut Edit<'_>,owner,curve:Value<'_>|->Result<()> {
        if !seen.insert((owner,curve.old())){return Ok(());}
        let Some(tail)=curve.string(field).strip_prefix(before)else{return Ok(());};
        let old=curve.ptr(field);
        write_text_field(e,owner,Key::data(owner,curve.old()),"FCurve",field,&format!("{after}{tail}"))?;
        if old!=0{e.delete(Key::data(owner,old))?;}
        Ok(())
    };
    let mut lists = Vec::new();
    for (action, slot) in [("action", "slot_handle"), ("tmpact", "tmp_slot_handle")] {
        if let Some(action) = adt.follow(action) {
            vse_slot_curves(action, adt.int(slot), &mut lists);
        }
    }
    let mut nla: Vec<_> = adt.list("nla_tracks").flat_map(|track| track.list("strips")).collect();
    while let Some(strip) = nla.pop() {
        if let Some(action) = strip.follow("act") {
            vse_slot_curves(action, strip.int("action_slot_handle"), &mut lists);
        }
        nla.extend(strip.list("strips"));
    }
    for (list,_,curves) in lists {
        let action=Key::id(list.owner).value(e.file)?;
        for curve in curves.into_iter().filter_map(|id|action.local_get(id)){rename(e,list.owner,curve)?;}
    }
    for curve in adt.list("drivers"){rename(e,scene.old(),curve)?;}
    Ok(())
}

pub(super) fn vse_shift_curve_times(
    e: &mut Edit<'_>, scene: Value<'_>, offsets: &std::collections::HashMap<String, f32>,
) -> Result<()> {
    if offsets.is_empty() { return Ok(()); }
    let path_field = fcurve_path_field(e.file)?;
    let mut seen = HashSet::new();
    for (list, _, curves) in vse_bound_curves(scene) {
        let action = Key::id(list.owner).value(e.file)?;
        for old in curves {
            if !seen.insert((list.owner, old)) { continue; }
            let Some(curve) = action.local_get(old) else { continue; };
            let Some(offset) = vse_curve_prefix(curve.string(path_field)).and_then(|p| offsets.get(p)) else { continue; };
            shift_curve_time(e, Key::data(list.owner, old), curve.int("totvert").max(0) as usize, *offset)?;
        }
    }
    Ok(())
}

fn shift_curve_time(e: &mut Edit<'_>, curve: Key, count: usize, offset: f32) -> Result<()> {
    if offset == 0. { return Ok(()); }
    let endian = e.file.header().endian;
    for (field, ty, xs) in [("bezt", "BezTriple", &[0, 12, 24][..]), ("fpt", "FPoint", &[0][..])] {
        let key = Key::data(curve.owner, read_edit_ptr(e, curve, field)?);
        if key.old == 0 { continue; }
        let dna = e.file.dna();
        let sdna = dna.find(ty).ok_or_else(|| ShimError::missing(ty))?;
        let size = dna.structure(sdna).ok_or_else(|| ShimError::missing(ty))?.size;
        let vec = dna.field(sdna, "vec").ok_or_else(|| ShimError::missing("point coordinates"))?.offset;
        for point in e.bytes_mut(key)?.chunks_exact_mut(size).take(count) {
            for &x in xs {
                let i = vec + x;
                let coord = point.get(i..i+4).ok_or_else(|| ShimError::invalid("truncated animation point"))?;
                let time = endian.f32(coord.try_into().unwrap()) + offset;
                put_f32(point, i, time, endian)?;
            }
        }
    }
    Ok(())
}

fn clone_curve_record(e: &mut Edit<'_>, owner: u64, src: Value<'_>) -> Result<Key> {
    let block = src.block(src.old()).ok_or_else(|| ShimError::missing("animation payload"))?;
    let key = e.add(owner, src.ty(), block.count)?;
    let target = e.bytes_mut(key)?;
    let source = src.file().payload(block);
    if target.len() != source.len() { return Err(ShimError::invalid("invalid animation block size")); }
    target.copy_from_slice(source);
    Ok(key)
}

fn copy_curve_points(e:&mut Edit<'_>,dest:Key,src:Value<'_>,replace:bool,flip:bool)->Result<()>{
    for field in ["bezt","fpt"] {
        let old=if replace{read_edit_ptr(e,dest,field)?}else{0};
        let new=if let Some(block)=src.follow(field){
            let new=clone_curve_record(e,dest.owner,block)?;
            if flip&&field=="bezt"{
                let dna=e.file.dna();
                let sdna=dna.find("BezTriple").ok_or_else(||ShimError::missing("BezTriple"))?;
                let size=dna.structure(sdna).ok_or_else(||ShimError::missing("BezTriple layout"))?.size;
                let vec=dna.field(sdna,"vec").ok_or_else(||ShimError::missing("BezTriple.vec"))?.offset;
                let endian=e.file.header().endian;
                for bytes in e.bytes_mut(new)?.chunks_exact_mut(size).take(src.int("totvert").max(0) as usize){
                    for y in [vec+4,vec+16,vec+28]{
                        let value=endian.f32(bytes[y..y+4].try_into().unwrap());
                        put_f32(bytes,y,-value,endian)?;
                    }
                }
            }
            new.old
        }else{0};
        e.ptr(dest,field,new)?;
        if old!=0{e.delete(Key::data(dest.owner,old))?;}
    }
    e.int(dest,"totvert",src.int("totvert"))?;
    Ok(())
}

fn copy_curve(
    e:&mut Edit<'_>,owner:u64,src:Value<'_>,path:&str,flip:bool,
    retarget:impl Fn(u64,&str)->(u64, Option<String>),
)->Result<Key>{
        let path_field=fcurve_path_field(e.file)?;
        let dest = clone_curve_record(e, owner, src)?;
        for field in ["next", "prev", "grp", "runtime", "modifiers.first", "modifiers.last"] {
            if src.field(field).is_some() { e.ptr(dest, field, 0)?; }
        }
        write_text_field(e, owner, dest, "FCurve", path_field, path)?;
        copy_curve_points(e,dest,src,false,flip)?;
        for modifier in src.list("modifiers") {
            let copy = clone_curve_record(e, owner, modifier)?;
            for field in ["next", "prev"] { e.ptr(copy, field, 0)?; }
            e.ptr(copy, "curve", dest.old)?;
            if let Some(data) = modifier.follow("data") {
                let new = clone_curve_record(e, owner, data)?;
                if let Some(field) = match data.ty() {
                    "FMod_Generator" => Some("coefficients"),
                    "FMod_Envelope" => Some("data"),
                    _ => None,
                } && let Some(bytes) = data.data(field) {
                    let payload = if let Some(typed) = data.follow(field) {
                        clone_curve_record(e, owner, typed)?
                    } else {
                        e.raw(owner, bytes)?
                    };
                    e.ptr(new, field, payload.old)?;
                }
                e.ptr(copy, "data", new.old)?;
            }
            e.push(dest, "modifiers", copy)?;
        }
        if let Some(driver) = src.follow("driver") {
            let new = clone_curve_record(e, owner, driver)?;
            for field in ["variables.first", "variables.last", "expr_comp", "expr_simple"] {
                if driver.field(field).is_some() { e.ptr(new, field, 0)?; }
            }
            let dna = e.file.dna();
            let member = |ty, field| dna.find(ty).and_then(|t| dna.field(t, field)).map(|f| f.offset);
            let targets = member("DriverVar", "targets").ok_or_else(|| ShimError::missing("driver targets"))?;
            let target_path = member("DriverTarget", "rna_path").ok_or_else(|| ShimError::missing("driver target path"))?;
            let target_id = member("DriverTarget", "id").ok_or_else(|| ShimError::missing("driver target ID"))?;
            let stride = dna.find("DriverTarget").and_then(|t| dna.structure(t))
                .ok_or_else(|| ShimError::missing("driver target type"))?.size;
            let header = e.file.header();
            for var in driver.list("variables") {
                let copy = clone_curve_record(e, owner, var)?;
                for field in ["next", "prev"] { e.ptr(copy, field, 0)?; }
                for i in 0..8 {
                    let Some(target) = var.field("targets").and_then(|t| t.at(i)) else { break; };
                    let original = target.string("rna_path");
                    let (id, path) = retarget(target.ptr("id"), original);
                    let start = targets + i * stride + target_id;
                    encode_ptr(id, header.endian, &mut e.bytes_mut(copy)?[start..start + header.pointer_size]);
                    if target.ptr("rna_path") == 0 { continue; }
                    let value = path.as_deref().unwrap_or(original);
                    let mut bytes = value.as_bytes().to_vec();
                    bytes.push(0);
                    let new_path = e.raw(owner, &bytes)?;
                    let start = targets + i * stride + target_path;
                    encode_ptr(new_path.old, header.endian, &mut e.bytes_mut(copy)?[start..start + header.pointer_size]);
                }
                e.push(new, "variables", copy)?;
            }
            e.ptr(dest, "driver", new.old)?;
        }
        Ok(dest)
}

/// Driver target paths on `id`, in any local data-block or its embedded node tree, that `rename`
/// changes: the variable record, the target slot and the new path.
pub(super) fn renamed_driver_targets(
    file:&Blend<'_>,id:u64,rename:impl Fn(&str)->Option<String>,
)->Vec<(Key,usize,String)>{
    let mut out=Vec::new();
    let codes=super::library::LINKABLE.iter().map(|(code,_)|*code).chain(["KE","LS"]);
    let mut seen=HashSet::new();
    for code in codes{
        for owner in file.ids(code){
            if !seen.insert(owner.old())||owner.ptr("id.lib")!=0{continue;}
            for holder in std::iter::once(owner).chain(owner.follow("nodetree")){
                let Some(animation)=holder.follow("adt") else{continue;};
                for curve in animation.list("drivers"){
                    let Some(driver)=curve.follow("driver") else{continue;};
                    for var in driver.list("variables"){
                        for slot in 0..8{
                            let Some(target)=var.field("targets").and_then(|t|t.at(slot)) else{break;};
                            if target.ptr("id")==id&&target.ptr("rna_path")!=0
                                &&let Some(path)=rename(target.string("rna_path"))
                            {
                                out.push((Key::data(owner.old(),var.old()),slot,path));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

pub(super) fn write_driver_target_path(e:&mut Edit<'_>,var:Key,slot:usize,path:&str)->Result<()>{
    let dna=e.file.dna();
    let member=|ty,field|dna.find(ty).and_then(|t|dna.field(t,field)).map(|f|f.offset);
    let target_path=member("DriverTarget","rna_path").ok_or_else(||ShimError::missing("driver target path"))?;
    let stride=dna.find("DriverTarget").and_then(|t|dna.structure(t))
        .ok_or_else(||ShimError::missing("driver target type"))?.size;
    let header=e.file.header();
    let start=slot*stride+target_path;
    let range=start..start+header.pointer_size;
    let old=decode_ptr(&e.field(var,"targets")?[range.clone()],header.endian,header.pointer_size).unwrap_or(0);
    let mut bytes=path.as_bytes().to_vec();
    bytes.push(0);
    let new=e.raw(var.owner,&bytes)?;
    encode_ptr(new.old,header.endian,&mut e.field(var,"targets")?[range]);
    if old!=0{e.delete(Key::data(var.owner,old))?;}
    Ok(())
}

pub(super) fn mirror_action_slot(
    e:&mut Edit<'_>,action:Value<'_>,slot:i64,source:&str,destination:&str,
)->Result<()>{
    if action.ptr("id.lib")!=0||source==destination{return Ok(());}
    let Some(bag)=action.pointers("strip_keyframe_data_array").filter_map(|p|action.local_get(p))
        .flat_map(|data|data.pointers("channelbag_array").filter_map(|p|action.local_get(p)))
        .find(|bag|bag.int("slot_handle")==slot)else{return Ok(());};
    let key=Key::data(action.old(),bag.old());
    let path_field=fcurve_path_field(e.file)?;
    let mut curves=value_addr_array(e.file,bag,"fcurve_array","fcurve_array_num");
    let copies=curves.iter().filter_map(|&old|{
        let curve=action.local_get(old)?;
        let (bone,suffix)=super::apimesh::animation::pose_path(curve.string(path_field))?;
        (bone==source).then_some((curve,suffix))
    }).collect::<Vec<_>>();
    if copies.is_empty(){return Ok(());}
    let mut grouped=Vec::new();
    let dest=serde_json::to_string(destination).map_err(|err|ShimError::value(err.to_string()))?;
    for (from,suffix) in copies{
        let path=format!("pose.bones[{dest}]{suffix}");
        let array=from.int("array_index");
        let flip=(suffix.ends_with("location")&&array==0)||
            ((suffix.ends_with("rotation_quaternion")||suffix.ends_with("rotation_axis_angle"))&&matches!(array,2|3))||
            (suffix.ends_with("rotation_euler")&&matches!(array,1|2));
        let found=curves.iter().enumerate().find_map(|(i,&id)|{
            let f=action.local_get(id)?;
            (f.string(path_field)==path&&f.int("array_index")==array).then_some((i,f))
        });
        if let Some((i,to))=found{
            let curve=Key::data(action.old(),to.old());
            copy_curve_points(e,curve,from,true,flip)?;
            if to.follow("grp").is_none_or(|g|g.string("name")!=destination){
                update_channel_bag_groups(e,key,action.old(),i)?;
                grouped.push(curves.remove(i));
            }
        }else{
            grouped.push(copy_curve(e,action.old(),from,&path,flip,|id,_|(id,None))?.old);
        }
    }
    if !grouped.is_empty(){
        let at=extend_channel_group(e,key,curves.len(),grouped.iter().copied(),destination)?;
        curves.splice(at..at,grouped);
        write_ptr_array(e,key.owner,key,"fcurve_array","fcurve_array_num",&curves)?;
    }
    Ok(())
}

pub(super) fn vse_duplicate_curves(
    e:&mut Edit<'_>,scene:Value<'_>,paths:&std::collections::HashMap<String,String>,
)->Result<()>{
    if paths.is_empty(){return Ok(());}
    let path_field=fcurve_path_field(e.file)?;
    let new_path=|path:&str|{
        let prefix=vse_curve_prefix(path)?;
        paths.get(prefix).map(|new|format!("{new}{}",&path[prefix.len()..]))
    };
    let retarget=|owner,path:&str|(owner, (owner==scene.old()).then(||new_path(path)).flatten());
    let mut mirrored = std::collections::HashMap::new();
    for (list, layered, mut curves) in vse_bound_curves(scene) {
        let action = Key::id(list.owner).value(e.file)?;
        let mut copies = Vec::new();
        for &old in &curves {
            let Some(src) = action.local_get(old) else { continue; };
            let Some(path) = new_path(src.string(path_field)) else { continue; };
            let copy = if let Some(&copy) = mirrored.get(&(list.owner, old)) { copy } else {
                let copy = copy_curve(e,list.owner,src,&path,false,retarget)?;
                mirrored.insert((list.owner, old), copy);
                copy
            };
            if layered { copies.push(copy.old); } else { e.push(list, "curves", copy)?; }
        }
        if !copies.is_empty() {
            curves.extend(copies);
            write_ptr_array(e, list.owner, list, "fcurve_array", "fcurve_array_num", &curves)?;
        }
    }
    if let Some(adt) = scene.follow("adt") {
        let key = Key::data(scene.old(), adt.old());
        for src in adt.list("drivers") {
            if let Some(path) = new_path(src.string(path_field)) {
                let copy = copy_curve(e,scene.old(),src,&path,false,retarget)?;
                e.push(key, "drivers", copy)?;
            }
        }
    }
    Ok(())
}

pub(super) fn vse_animation_prefix(label: &str) -> String {
    format!("sequence_editor.strips_all[\"{}\"]", escape_rna_name(label))
}

fn vse_canonical_prefix(prefix: &str) -> String {
    prefix.replacen("sequence_editor.sequences_all[", "sequence_editor.strips_all[", 1)
}

pub(super) fn vse_clipboard_curves<'a>(
    scene: Value<'a>, prefixes: &HashSet<String>,
) -> Result<Vec<(Value<'a>, bool)>> {
    let path_field = fcurve_path_field(scene.file())?;
    let matches = |curve: Value<'_>| vse_curve_prefix(curve.string(path_field))
        .is_some_and(|p| prefixes.contains(p) || prefixes.contains(&vse_canonical_prefix(p)));
    let mut curves = Vec::new();
    let mut seen = HashSet::new();
    for (list, _, ids) in vse_bound_curves(scene) {
        let Some(action) = scene.get(list.owner) else { continue; };
        for id in ids {
            if seen.insert((list.owner, id)) && let Some(curve) = action.local_get(id) && matches(curve) {
                curves.push((curve, false));
            }
        }
    }
    if let Some(adt) = scene.follow("adt") {
        curves.extend(adt.list("drivers").filter(|&curve| matches(curve)).map(|curve| (curve, true)));
    }
    Ok(curves)
}

pub(super) fn vse_paste_curves(
    e: &mut Edit<'_>, source: Value<'_>, destination: Value<'_>, shift: f32,
    paths: &std::collections::HashMap<String, String>,
    ids: &std::collections::HashMap<u64, Handle>,
) -> Result<()> {
    let prefixes = paths.keys().cloned().collect();
    let curves = vse_clipboard_curves(source, &prefixes)?;
    if curves.is_empty() { return Ok(()); }
    let path_field = fcurve_path_field(source.file())?;
    let new_path = |path:&str| {
        let prefix = vse_curve_prefix(path)?;
        let new = paths.get(prefix).or_else(|| paths.get(&vse_canonical_prefix(prefix)))?;
        Some(format!("{new}{}", &path[prefix.len()..]))
    };
    let retarget = |id, path: &str| {
        if id == source.old() { (destination.old(), new_path(path)) }
        else { (ids.get(&id).map_or(0, |h| h.old()), None) }
    };
    let adt = destination.follow("adt");
    let owner = AnimOwner {
        namespace_owner: destination.old(),
        target_key: Key::id(destination.old()),
        code: "SC",
        idtype: u16::from_le_bytes(*b"SC"),
        owner_name: destination.id_name().to_owned(),
        adt_old: adt.map_or(0, |a| a.old()),
        action_old: adt.map_or(0, |a| a.ptr("action")),
        slot_handle: adt.map_or(0, |a| a.int("slot_handle") as i32),
        action_path: String::new(),
        bind_datablock: true,
    };
    let mut container = curves.iter().any(|(_, driver)| !driver)
        .then(|| prepared_container(e, &owner)).transpose()?;
    let adt = read_edit_ptr(e, owner.target_key, "adt")?;
    let adt = if adt != 0 { Key::data(owner.namespace_owner, adt) } else {
        attach_adt(e, &owner, 0, 0)?;
        Key::data(owner.namespace_owner, read_edit_ptr(e, owner.target_key, "adt")?)
    };
    for (src, driver) in curves {
        let Some(path) = new_path(src.string(path_field)) else { continue; };
        if driver {
            let curve = copy_curve(e, owner.namespace_owner, src, &path, false, retarget)?;
            e.push(adt, "drivers", curve)?;
        } else if let Some(container) = &mut container {
            let curve = copy_curve(e, container.namespace_owner, src, &path, false, retarget)?;
            shift_curve_time(e, curve, src.int("totvert").max(0) as usize, shift)?;
            if !container.layered { e.push(container.owner_key, "curves", curve)?; }
            container.curves.push(CurveSpec {
                addr: curve.old, path_old: 0, bezt_old: 0, path,
                array_index: src.int("array_index") as i32, keys: Vec::new(),
            });
        }
    }
    if let Some(container) = container { finalize_container(e, &container)?; }
    Ok(())
}

fn prepare_unbound_action_container(
    e: &mut Edit<'_>,
    owner: &AnimOwner,
    action_old: Option<u64>,
    slot_hint: i32,
) -> Result<Container> {
    if !layered_supported(e.file) {
        return Err(ShimError::unsupported(
            "layered actions are not supported by this blend schema",
        ));
    }
    let action = action_old
        .map(|old| {
            let value = e.file.get(old).filter(|value| value.ty() == "bAction")
                .ok_or_else(|| ShimError::missing(format!("missing action {old:#x}")))?;
            let parsed = ba_blend::rig::action(value)
                .ok_or_else(|| ShimError::invalid("invalid action block"))?;
            Ok::<_, ShimError>((value, parsed))
        })
        .transpose()?;
    let plan = plan_layered(
        e.file,
        action.as_ref().map(|(value, parsed)| (*value, parsed)),
        slot_hint,
        owner.code,
        &owner.owner_name,
    )?;
    prepare_layered_with(e, owner, plan, false)
}

fn existing_container(file: &Blend<'_>, owner: &AnimOwner) -> Result<Option<(Container, bool)>> {
    if owner.action_old == 0 {
        return Ok(None);
    }
    let action_value = file
        .get(owner.action_old)
        .filter(|value| value.ty() == "bAction")
        .ok_or_else(|| ShimError::missing(format!("missing action {:#x}", owner.action_old)))?;
    let parsed = ba_blend::rig::action(action_value)
        .ok_or_else(|| ShimError::invalid("invalid action block"))?;
    let path_field = fcurve_path_field(file)?;
    if parsed.layers.is_empty() && !parsed.fcurves.is_empty() {
        let curves = parsed
            .fcurves
            .iter()
            .map(|curve| curve_spec_from_file(action_value, curve, path_field))
            .collect();
        return Ok(Some((Container {
            namespace_owner: owner.action_old,
            owner_key: Key::id(owner.action_old),
            layered: false,
            curves,
            alias_curves: HashSet::new(),
        }, true)));
    }
    if parsed.layers.is_empty() {
        return Ok(None);
    }
    if !layered_supported(file) {
        return Ok(None);
    }
    let plan = plan_layered(
        file,
        Some((action_value, &parsed)),
        owner.slot_handle,
        owner.code,
        &owner.owner_name,
    )?;
    let Some(bag_old) = plan.chosen_bag else {
        return Ok(None);
    };
    // A layered action may sample another bag in the same slot.
    let single_sample_source = parsed.fcurves.is_empty()
        && matches!(parsed.layers.as_slice(), [layer]
            if matches!(layer.strips.as_slice(), [strip]
                if matches!(strip.channelbags.as_slice(), [bag] if bag.old == bag_old)));
    Ok(Some((Container {
        namespace_owner: owner.action_old,
        owner_key: Key::data(owner.action_old, bag_old),
        layered: true,
        curves: plan.curves,
        alias_curves: plan.alias_curves,
    }, single_sample_source)))
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum RnaStep {
    Field(String),
    Key(String),
    Index(i64),
}

fn parse_rna_steps(path: &str) -> Result<Vec<RnaStep>> {
    let bytes = path.as_bytes();
    let mut steps = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(ShimError::invalid(format!(
                    "unterminated subscript in RNA path '{path}'"
                )));
            }
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                let quote = bytes[i];
                i += 1;
                let mut out = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let b = bytes[i];
                    if b == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if b == b'\\' {
                        i += 1;
                        if i >= bytes.len() {
                            return Err(ShimError::invalid(format!(
                                "unterminated escape in RNA path '{path}'"
                            )));
                        }
                        match bytes[i] {
                            b'"' => out.push('"'),
                            b'\'' => out.push('\''),
                            b'\\' => out.push('\\'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            _ => {
                                let ch = path[i..].chars().next().ok_or_else(|| {
                                    ShimError::invalid(format!(
                                        "invalid escape in RNA path '{path}'"
                                    ))
                                })?;
                                out.push(ch);
                                i += ch.len_utf8();
                                continue;
                            }
                        }
                        i += 1;
                    } else {
                        let ch = path[i..].chars().next().ok_or_else(|| {
                            ShimError::invalid(format!("invalid UTF-8 in RNA path '{path}'"))
                        })?;
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
                if !closed {
                    return Err(ShimError::invalid(format!(
                        "unterminated quoted key in RNA path '{path}'"
                    )));
                }
                steps.push(RnaStep::Key(out));
            } else {
                let start = i;
                if bytes[i] == b'+' || bytes[i] == b'-' {
                    i += 1;
                }
                let digits = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if digits == i {
                    return Err(ShimError::invalid(format!(
                        "invalid subscript in RNA path '{path}'"
                    )));
                }
                let number = path[start..i].parse::<i64>().map_err(|_| {
                    ShimError::invalid(format!("subscript out of range in RNA path '{path}'"))
                })?;
                steps.push(RnaStep::Index(number));
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b']' {
                return Err(ShimError::invalid(format!(
                    "expected ']' in RNA path '{path}'"
                )));
            }
            i += 1;
        } else if bytes[i] == b'.' {
            return Err(ShimError::invalid(format!(
                "unexpected '.' in RNA path '{path}'"
            )));
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                i += 1;
            }
            if start == i {
                return Err(ShimError::invalid(format!(
                    "empty property name in RNA path '{path}'"
                )));
            }
            let name = path[start..i].trim().to_owned();
            if name.is_empty() {
                return Err(ShimError::invalid(format!(
                    "invalid property name in RNA path '{path}'"
                )));
            }
            steps.push(RnaStep::Field(name));
        }
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            if i == bytes.len() {
                return Err(ShimError::invalid(format!(
                    "trailing '.' in RNA path '{path}'"
                )));
            }
        }
    }
    if steps.is_empty() {
        return Err(ShimError::invalid("empty RNA path"));
    }
    Ok(steps)
}

fn resolve_relative_index(index: i64, len: usize) -> Result<usize> {
    let len_i =
        i64::try_from(len).map_err(|_| ShimError::range("collection is too large to index"))?;
    let adjusted = if index < 0 { len_i + index } else { index };
    if adjusted < 0 || adjusted >= len_i {
        return Err(ShimError::range(format!(
            "index {index} is out of range for {len} items"
        )));
    }
    usize::try_from(adjusted).map_err(|_| ShimError::range("invalid collection index"))
}

fn fold_rna_get(mut value: serde_json::Value, steps: &[RnaStep]) -> Result<serde_json::Value> {
    for step in steps {
        value = match step {
            RnaStep::Field(key) | RnaStep::Key(key) => {
                let object = value.as_object().ok_or_else(|| {
                    ShimError::invalid(format!("expected an object for property '{key}'"))
                })?;
                object
                    .get(key)
                    .cloned()
                    .ok_or_else(|| ShimError::missing(format!("missing property '{key}'")))?
            }
            RnaStep::Index(index) => {
                let array = value.as_array().ok_or_else(|| {
                    ShimError::invalid(format!("expected an array for index {index}"))
                })?;
                let resolved = resolve_relative_index(*index, array.len())?;
                array[resolved].clone()
            }
        };
    }
    Ok(value)
}

fn custom_property_key(path: &str) -> Option<String> {
    let steps = parse_rna_steps(path).ok()?;
    match steps.as_slice() {
        [RnaStep::Key(key)] => Some(key.clone()),
        _ => None,
    }
}

fn pose_property_name(path: &str) -> bool {
    matches!(
        path,
        "location"
            | "rotation_euler"
            | "rotation_quaternion"
            | "rotation_axis_angle"
            | "scale"
            | "rotation_mode"
    )
}

fn pose_rest_values(path: &str) -> Option<Vec<f32>> {
    Some(match path {
        "location" | "rotation_euler" => vec![0.0; 3],
        "rotation_quaternion" => vec![1.0, 0.0, 0.0, 0.0],
        "rotation_axis_angle" => vec![0.0, 0.0, 1.0, 0.0],
        "scale" => vec![1.0; 3],
        "rotation_mode" => vec![0.0],
        _ => return None,
    })
}

fn find_pose_channel<'a>(object: Value<'a>, name: &str) -> Option<Value<'a>> {
    let pose = object.follow("pose")?;
    pose.list("chanbase")
        .find(|channel| channel.ty() == "bPoseChannel" && channel.string("name") == name)
}

fn armature_has_bone(armature: Value<'_>, name: &str) -> bool {
    fn visit(bone: Value<'_>, name: &str) -> bool {
        bone.ty() == "Bone"
            && (bone.string("name") == name
                || bone.list("childbase").any(|child| visit(child, name)))
    }
    armature.list("bonebase").any(|bone| visit(bone, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::ResetSpec;
    use serde_json::json;

    fn translation(engine: &NativeEngine) -> [f32; 3] {
        let snapshot = engine.snapshot();
        let entities: Vec<_> = crate::scene::entities(&snapshot).collect();
        assert_eq!(entities.len(), 1, "expected one evaluated object");
        let transform = entities[0].transform;
        [transform[3], transform[7], transform[11]]
    }

    fn action_curves(engine: &NativeEngine, slot: i32) -> Vec<ba_blend::rig::FCurve> {
        let action = engine.document().actions().next().expect("action exists");
        action.slot_fcurves(slot).cloned().collect()
    }

    #[test]
    fn shared_baked_keys_save_identically_and_edit_independently() -> Result<()> {
        fn add_curves(engine: &mut NativeEngine, mut cache: Option<&mut BakedFcurveKeys>) -> Result<Vec<Handle>> {
            let mut handles = Vec::new();
            for name in ["First", "Second"] {
                let action = engine.create(Kind::Action, name)?;
                let slot = engine.action_slot_new(action, "OBJECT", name)?;
                let layer = engine.action_layer_new(action, "Layer")?;
                let strip = engine.action_strip_new(layer, "KEYFRAME")?;
                let bag = engine.action_channelbag(strip, slot, true)?.unwrap();
                let curves = [("location".into(), 0, "Object".into(), 1, vec![[1., 2.], [5., -1.], [9., 0.]])];
                if let Some(keys) = cache.as_deref_mut() {
                    engine.action_channelbag_fcurves_bake_shared(bag, &curves, keys)?;
                    let bag = engine.value(bag)?;
                    let keys = value_addr_array(bag.file(), bag, "fcurve_array", "fcurve_array_num");
                    handles.push(engine.handle(Key::data(action.owner(), keys[0]))?);
                } else {
                    handles.extend(engine.action_channelbag_fcurves_bake(bag, &curves)?);
                }
            }
            Ok(handles)
        }
        let mut plain = NativeEngine::new()?;
        let mut shared = NativeEngine::from_bytes(plain.exact_save())?;
        let controls = add_curves(&mut plain, None)?;
        let mut cache = BakedFcurveKeys::default();
        let curves = add_curves(&mut shared, Some(&mut cache))?;
        let [a, b] = [shared.value(curves[0])?, shared.value(curves[1])?];
        assert_ne!(a.ptr("bezt"), b.ptr("bezt"));
        assert!(std::ptr::eq(a.data("bezt").unwrap(), b.data("bezt").unwrap()));
        assert_eq!(plain.exact_save(), shared.exact_save());

        let original = plain.fcurve_keyframe_points_get_co(controls[1])?;
        let edited = [1., 2., 5., 8., 9., 0.];
        plain.fcurve_keyframe_points_set_co(controls[0], &edited)?;
        shared.fcurve_keyframe_points_set_co(curves[0], &edited)?;
        assert_eq!(shared.fcurve_keyframe_points_get_co(curves[0])?, edited);
        assert_eq!(shared.fcurve_keyframe_points_get_co(curves[1])?, original);
        assert_eq!(plain.exact_save(), shared.exact_save());
        Ok(())
    }

    #[test]
    fn parallel_keyframe_batch_has_serial_save_bytes() -> Result<()> {
        let engine = NativeEngine::new()?;
        let layout = bez_layout(engine.document())?;
        let endian = engine.document().header().endian;
        let keys = [(-0.5, -0.0), (8.5, 4.0), (22.0, 2.0)]
            .map(|(frame, value)| KeyData { interpolation: 1, ..KeyData::new(frame, value) });
        let mut template = vec![0; layout.size];
        write_bezt_metadata(&mut template, layout, &keys[0], endian)?;
        assert_eq!(
            write_bezts(layout, endian, &keys, true, false, true, Some(&template))?,
            encode_bezts(|| Ok(layout), endian, &keys, true, false, true)?.1,
        );

        let write = |threads, replace, named: bool| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| -> Result<Vec<u8>> {
                let mut engine = NativeEngine::new()?;
                let object = engine.create_object("Probe", None)?;
                let (location, rotation, scale) = ([1., -0., 0.1], [0.2, -0.3, 0.4], [1., 2., 3.]);
                if named {
                    engine.set_object_placement(object, location, rotation, scale)?;
                } else {
                    engine.set_vec(object, "location", &location)?;
                    engine.set_vec(object, "rotation_euler", &rotation)?;
                    engine.set_vec(object, "scale", &scale)?;
                }
                engine.create(Kind::Action, "Take")?;
                let keys = (1..=1400).map(|frame| {
                    let f = frame as f32;
                    (f64::from(frame), [f * 0.125, -(f % 23.), f % 3.])
                }).collect();
                engine.write_keyframes(object, &[("location".to_owned(), keys)], replace,
                    named.then_some(("Take", true)))?;
                if !named {
                    let (action, _) = engine.bound_action(object)?.unwrap();
                    engine.set_json(action, "name", serde_json::json!("Take"))?;
                    engine.set_json(action, "use_fake_user", serde_json::json!(true))?;
                }
                Ok(engine.exact_save().to_vec())
            })
        };
        let staged = write(1, Some(false), false)?;
        assert_eq!(write(1, None, true)?, staged);
        assert_eq!(write(2, None, true)?, staged);
        Ok(())
    }

    #[test]
    fn parity_animation_authored_slots_modifiers_and_collection_round_trip() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Probe", None)?;
        let action = engine.create(Kind::Action, "Shared")?;
        let other = engine.action_slot_new(action, "OBJECT", "Other")?;
        let slot = engine.action_slot_new(action, "OBJECT", "Probe")?;
        let layer = engine.action_layer_new(action, "Layer")?;
        let strip = engine.action_strip_new(layer, "KEYFRAME")?;
        let a = engine.action_channelbag(strip, other, true)?.unwrap();
        let b = engine.action_channelbag(strip, slot, true)?.unwrap();
        let first = engine.action_channelbag_fcurve_new(a, "location", 0, None)?;
        let second = engine.action_channelbag_fcurve_new(b, "location", 0, None)?;
        engine.fcurve_insert_key(first, 5., 25.)?;
        engine.fcurve_insert_key(second, 5., 1.)?;
        engine.fcurve_point_set(second, 0, "type", &json!("EXTREME"))?;
        engine.fcurve_point_set(second, 0, "select_control_point", &json!(false))?;
        engine.fcurve_insert_key(second, 15., 2.)?;
        let modifier = engine.fmodifier_new(second, "GENERATOR")?;
        engine.set_json(modifier, "coefficients", json!([2., 0.66]))?;
        let adt = engine.animation_data_create(object)?;
        engine.action_binding_set(adt, Some(action), false)?;
        assert_eq!(engine.action_binding_get(adt, true)?, Some(slot));
        let arm = engine.create(Kind::Armature, "Rig")?;
        let joint = engine.create_bone(arm, "Joint", [0., 0., 0.], [0., 1., 0.], None)?;
        let root = engine.bone_collection_new(arm, "Root", None)?;
        let child = engine.bone_collection_new(arm, "Controls", Some(root))?;
        assert!(engine.bone_collection_assign(child, joint, true)?);
        engine.frame_set(10)?;
        let mut reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let object = reopened.find(Kind::Object, "Probe")?;
        let adt = reopened.ptr(object, "animation_data")?.unwrap();
        let slot = reopened.action_binding_get(adt, true)?.unwrap();
        assert_eq!(reopened.get_json(slot, "identifier")?, json!("OBProbe"));
        let action = reopened.find(Kind::Action, "Shared")?;
        let layer = reopened.collection_items(action, "layers")?[0];
        let strip = reopened.collection_items(layer, "strips")?[0];
        let bag = reopened.action_channelbag(strip, slot, false)?.unwrap();
        let curve = reopened.collection_items(bag, "fcurves")?[0];
        assert_eq!(reopened.fcurve_point_get(curve, 0, "type")?, json!("EXTREME"));
        assert_eq!(reopened.fcurve_point_get(curve, 0, "select_control_point")?, json!(false));
        for (frame, value) in [(5., 5.30), (15., 11.90)] {
            assert!((reopened.fcurve_evaluate(curve, frame)? - value).abs() < 2e-5);
            reopened.frame_set(frame as i32)?;
            let matrix = reopened.get_json(object, "matrix_world")?;
            assert!((matrix[12].as_f64().unwrap() - f64::from(value)).abs() < 2e-5);
        }
        let arm = reopened.find(Kind::Armature, "Rig")?;
        let roots = reopened.bone_collection_items(arm, "collections")?;
        let children = reopened.bone_collection_items(roots[0], "children")?;
        assert_eq!(reopened.bone_collection_parent(children[0])?, Some(roots[0]));
        let bones = reopened.bone_collection_items(children[0], "bones")?;
        assert_eq!(bones, vec![reopened.find_bone(arm, "Joint")?]);
        let other = reopened.collection_items(action, "slots")?[0];
        reopened.action_slot_remove(action, other)?;
        assert!(reopened.action_channelbag(strip, other, false).is_err());
        assert_eq!(reopened.action_channelbag(strip, slot, false)?, Some(bag));
        reopened.action_strip_remove(layer, strip)?;
        assert!(reopened.value(curve).is_err());
        let replacement = reopened.action_strip_new(layer, "KEYFRAME")?;
        assert!(reopened.action_channelbag(replacement, slot, true)?.is_some());
        reopened.action_layer_remove(action, layer)?;
        assert!(reopened.value(replacement).is_err());
        Ok(())
    }

    #[test]
    fn parity_animation_authored_nla_controls_survive_reopen() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let a = engine.create_object("Influence", None)?;
        let b = engine.create_object("Timing", None)?;
        engine.keyframes_insert(a, "location", &[(1., vec![3., 0., 0.]), (19., vec![12., 0., 0.])])?;
        let adt = engine.ptr(a, "animation_data")?.unwrap();
        let action = engine.action_binding_get(adt, false)?.unwrap();
        engine.action_binding_set(adt, None, false)?;
        for (object, path, range) in [(a, "influence", [0.1, 1.]), (b, "strip_time", [19., 1.])] {
            let adt = engine.animation_data_create(object)?;
            let track = engine.nla_track_new(adt, None)?;
            let clip = engine.nla_strip_new(track, "Clip", 1, action)?;
            for (frame, value) in [1.0, 19.0].into_iter().zip(range) {
                engine.set_json(clip, path, json!(value))?;
                engine.keyframe_insert(clip, path, -1, Some(frame))?;
            }
        }
        engine.frame_set(10)?;
        let mut reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let influence = reopened.find(Kind::Object, "Influence")?;
        let timing = reopened.find(Kind::Object, "Timing")?;
        for (frame, x, y) in [(5, 1.06790, 10.86420), (15, 8.86420, 4.13580)] {
            reopened.frame_set(frame)?;
            let x_out = reopened.get_json(influence, "matrix_world")?[12].as_f64().unwrap();
            let y_out = reopened.get_json(timing, "matrix_world")?[12].as_f64().unwrap();
            assert!((x_out - x).abs() < 2e-5, "influence at {frame}: {x_out}");
            assert!((y_out - y).abs() < 2e-5, "strip time at {frame}: {y_out}");
        }
        Ok(())
    }

    #[test]
    fn parity_nla_editors_preserve_clip_bounds_and_action_users() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let ob = engine.create_object("Split", None)?;
        engine.keyframes_insert(ob, "location", &[(2., vec![3., 0., 0.]), (8., vec![12., 0., 0.])])?;
        let adt = engine.ptr(ob, "animation_data")?.unwrap();
        let action = engine.action_binding_get(adt, false)?.unwrap();
        engine.action_binding_set(adt, None, false)?;
        let track = engine.nla_track_new(adt, None)?;
        let original = engine.nla_strip_new(track, "Clip", 12, action)?;
        engine.nla_strip_split(adt, track, original, 15.)?;
        let clips = engine.collection_items(track, "strips")?;
        let bounds = |e: &NativeEngine, strip| {
            let s = e.value(strip).unwrap();
            [s.float("start"), s.float("end"), s.float("actstart"), s.float("actend")]
        };
        assert_eq!(bounds(&engine, clips[0]), [12., 15., 2., 5.]);
        assert_eq!(bounds(&engine, clips[1]), [15., 18., 5., 8.]);
        engine.nla_strip_group_selected(adt, track)?;
        let meta = engine.collection_items(track, "strips")?[0];
        assert_eq!(engine.collection_items(meta, "strips")?, clips);
        assert_eq!(engine.get_json(action, "users")?, json!(2));
        engine.nla_strip_split(adt, track, meta, 15.)?;
        assert_eq!(engine.collection_items(track, "strips")?, clips);
        engine.nla_strip_make_single_user(clips[1], false)?;
        let copy = engine.action_binding_get(clips[1], false)?.unwrap();
        assert_ne!(copy, action);
        assert_eq!(engine.get_json(action, "users")?, json!(1));
        assert_eq!(engine.get_json(copy, "users")?, json!(1));
        Ok(())
    }

    #[test]
    fn parity_nla_pushdown_and_unlink_preserve_slot_and_influence() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Pushdown", None)?;
        engine.keyframes_insert(object, "location", &[(3.25, vec![1., 0., 0.]), (8.5, vec![5., 0., 0.])])?;
        let ad = engine.ptr(object, "animation_data")?.unwrap();
        let action = engine.action_binding_get(ad, false)?.unwrap();
        let slot = engine.action_binding_get(ad, true)?.unwrap();
        engine.set_json(ad, "action_influence", json!(0.5))?;
        engine.set_json(ad, "action_blend_type", json!("ADD"))?;
        engine.set_json(ad, "action_extrapolation", json!("NOTHING"))?;
        engine.nla_push_active_action(ad, action)?;
        assert_eq!(engine.action_binding_get(ad, false)?, None);
        let track = engine.collection_items(ad, "nla_tracks")?[0];
        let clip = engine.collection_items(track, "strips")?[0];
        assert_eq!(engine.action_binding_get(clip, true)?, Some(slot));
        assert_eq!(engine.get_json(clip, "frame_start")?, json!(3.25));
        assert_eq!(engine.get_json(clip, "frame_end")?, json!(8.5));
        let mut reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let object = reopened.find(Kind::Object, "Pushdown")?;
        let ad = reopened.ptr(object, "animation_data")?.unwrap();
        let track = reopened.collection_items(ad, "nla_tracks")?[0];
        let clip = reopened.collection_items(track, "strips")?[0];
        let control = reopened.collection_items(clip, "fcurves")?[0];
        assert_eq!(reopened.get_json(clip, "blend_type")?, json!("ADD"));
        assert_eq!(reopened.get_json(clip, "extrapolation")?, json!("NOTHING"));
        assert_eq!(reopened.fcurve_point_get(control, 0, "co")?, json!([3.25, 0.5]));
        let action = reopened.action_binding_get(clip, false)?.unwrap();
        reopened.action_binding_set(ad, Some(action), false)?;
        reopened.nla_unlink_active_action(ad, true)?;
        assert_eq!(reopened.get_json(action, "users")?, json!(1));
        assert_eq!(reopened.action_binding_get(clip, false)?, Some(action));
        Ok(())
    }

    #[test]
    fn buffered_key_appends_save_the_same_curves_and_block_addresses() -> Result<()> {
        let build = |buffered| -> Result<NativeEngine> {
            let mut engine = NativeEngine::from_bytes(&ResetSpec {
                factory: true,
                ..Default::default()
            }.encode()?)?;
            let object = engine.find(Kind::Object, "Cube")?;
            for i in 1..=29 {
                engine.set_vec(object, "location", &[(i % 16) as f32, (i * i) as f32, 0.])?;
                if buffered {
                    engine.append_keyframe_buffered(object, "location", -1, Some(i as f64))?;
                } else {
                    engine.keyframe_insert(object, "location", -1, Some(i as f64))?;
                }
            }
            if buffered {
                assert!(engine.pending_keyframe_target().is_some());
                engine.flush_pending_keyframes()?;
            }
            // Check the next allocation too, not only the curves.
            engine.create(Kind::Mesh, "After keys")?;
            Ok(engine)
        };
        let eager = build(false)?;
        let buffered = build(true)?;
        assert_eq!(eager.exact_save(), buffered.exact_save());
        Ok(())
    }

    #[test]
    fn layered_keyframes_insert_update_and_evaluate_bsg1() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        engine.set_json(object, "location", json!([0.0, 0.0, 0.0]))?;
        engine.keyframe_insert(object, "location", -1, Some(1.0))?;
        engine.set_json(object, "location", json!([10.0, 4.0, -2.0]))?;
        engine.keyframe_insert(object, "location", -1, Some(11.0))?;

        let actions: Vec<_> = engine.document().actions().collect();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].slots.len(), 1);
        assert_eq!(actions[0].slots[0].handle, 1);
        assert_eq!(actions[0].layers.len(), 1);
        let curves = action_curves(&engine, 1);
        assert_eq!(curves.len(), 3);
        for (index, curve) in curves.iter().enumerate() {
            assert_eq!(curve.rna_path, "location");
            assert_eq!(curve.array_index, index as i32);
            assert_eq!(curve.keyframes.len(), 2);
            assert_eq!(curve.keyframes[0].frame, 1.0);
            assert_eq!(curve.keyframes[1].frame, 11.0);
        }

        engine.frame_set(1)?;
        assert_eq!(translation(&engine), [0.0, 0.0, 0.0]);
        engine.frame_set(11)?;
        assert_eq!(translation(&engine), [10.0, 4.0, -2.0]);

        // Re-keying an existing frame updates just that key rather than
        // duplicating it or creating another F-Curve.
        engine.set_json(object, "location", json!([3.0, 4.0, -2.0]))?;
        engine.keyframe_insert(object, "location", 0, Some(1.0))?;
        let curves = action_curves(&engine, 1);
        assert_eq!(curves.len(), 3);
        assert_eq!(curves[0].keyframes.len(), 2);
        assert_eq!(curves[0].keyframes[0].value, 3.0);
        engine.frame_set(1)?;
        assert_eq!(translation(&engine)[0], 3.0);

        // A second property reuses the existing layered action, slot, layer,
        // strip, channel bag and array.
        engine.set_json(object, "scale", json!([1.0, 2.0, 3.0]))?;
        engine.keyframe_insert(object, "scale", -1, Some(1.0))?;
        engine.set_json(object, "scale", json!([2.0, 3.0, 4.0]))?;
        engine.keyframe_insert(object, "scale", -1, Some(5.0))?;
        let actions: Vec<_> = engine.document().actions().collect();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].slots.len(), 1);
        assert_eq!(actions[0].slots[0].name, "OBCube");
        assert_eq!(actions[0].slot_fcurves(1).count(), 6);
        engine.frame_set(5)?;
        let snapshot = engine.snapshot();
        let entity = crate::scene::entities(&snapshot).next().unwrap();
        assert_eq!(
            [
                entity.transform[0],
                entity.transform[5],
                entity.transform[10]
            ],
            [2.0, 3.0, 4.0]
        );
        Ok(())
    }

    #[test]
    fn keyframe_delete_removes_keys_and_empty_curves() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        engine.set_json(object, "location", json!([0.0, 0.0, 0.0]))?;
        engine.keyframe_insert(object, "location", 0, Some(2.0))?;
        engine.set_json(object, "location", json!([8.0, 0.0, 0.0]))?;
        engine.keyframe_insert(object, "location", 0, Some(8.0))?;
        assert_eq!(action_curves(&engine, 1)[0].keyframes.len(), 2);

        assert!(engine.keyframe_delete(object, "location", 0, Some(2.0))?);
        let curves = action_curves(&engine, 1);
        assert_eq!(curves.len(), 1);
        assert_eq!(curves[0].keyframes.len(), 1);
        assert_eq!(curves[0].keyframes[0].frame, 8.0);
        assert!(!engine.keyframe_delete(object, "location", 0, Some(99.0))?);

        // Removing the final key removes the F-Curve from the channel bag.
        assert!(engine.keyframe_delete(object, "location", 0, Some(8.0))?);
        assert!(action_curves(&engine, 1).is_empty());

        // None uses the current scene frame.
        engine.set_json(object, "location", json!([1.0, 0.0, 0.0]))?;
        engine.frame_set(6)?;
        engine.keyframe_insert(object, "location", 0, None)?;
        engine.frame_set(6)?;
        assert!(engine.keyframe_delete(object, "location", 0, None)?);
        assert!(action_curves(&engine, 1).is_empty());
        Ok(())
    }

    #[test]
    fn keyframe_insert_rejects_bad_paths_indices_and_stale_handles() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        assert!(
            engine
                .keyframe_insert(object, "location", 9, Some(1.0))
                .is_err()
        );
        assert!(
            engine
                .keyframe_insert(object, "not_a_property", 0, Some(1.0))
                .is_err()
        );
        assert!(
            engine
                .keyframe_insert(object, "location", 0, Some(f64::NAN))
                .is_err()
        );
        engine.remove(object)?;
        let err = engine
            .keyframe_insert(object, "location", 0, Some(1.0))
            .unwrap_err();
        assert_eq!(err.kind, super::super::RNA_REMOVED);
        Ok(())
    }

    #[test]
    fn layered_group_ranges_follow_fcurve_removal() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        engine.keyframe_insert(object, "location", -1, Some(1.0))?;
        let action = engine.document().actions().next().expect("action");
        let action_old = action.old;
        let bag_old = action.channelbags().next().expect("bag").old;
        engine.edit(move |e| {
            let first = e.add(action_old, "bActionGroup", 1)?;
            e.string(first, "name", "A")?;
            e.int(first, "fcurve_range_start", 0)?;
            e.int(first, "fcurve_range_length", 1)?;
            e.ptr(first, "channel_bag", bag_old)?;
            let second = e.add(action_old, "bActionGroup", 1)?;
            e.string(second, "name", "B")?;
            e.int(second, "fcurve_range_start", 1)?;
            e.int(second, "fcurve_range_length", 2)?;
            e.ptr(second, "channel_bag", bag_old)?;
            write_ptr_array(
                e,
                action_old,
                Key::data(action_old, bag_old),
                "group_array",
                "group_array_num",
                &[first.old, second.old],
            )?;
            Ok(())
        })?;
        assert!(engine.keyframe_delete(object, "location", 0, Some(1.0))?);
        let action = engine.document().actions().next().expect("action");
        let bag = action.channelbags().next().expect("bag");
        assert_eq!(bag.fcurves.len(), 2);
        assert_eq!(bag.groups.len(), 2);
        assert_eq!(bag.groups[0].fcurve_range_start, 0);
        assert_eq!(bag.groups[0].fcurve_range_length, 0);
        assert_eq!(bag.groups[1].fcurve_range_start, 0);
        assert_eq!(bag.groups[1].fcurve_range_length, 2);
        Ok(())
    }

    #[test]
    fn legacy_group_channels_and_fcurve_children_are_deleted() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        let object_old = object.old();
        let (action_old, curve_old, fpt_old, modifier_old, data_old) = engine.edit(move |e| {
            let action = e.add_id(Kind::Action, "Legacy")?;
            let keys = [KeyData::new(1.0, 0.0)];
            let curve = create_fcurve(e, action.old, "location", 0, &keys)?;
            e.push(action, "curves", curve.key)?;
            let fpt = e.raw(action.old, &[1, 2, 3, 4])?;
            e.ptr(curve.key, "fpt", fpt.old)?;
            let modifier = e.add(action.old, "FModifier", 1)?;
            e.int(modifier, "type", 5)?;
            let data = e.raw(action.old, &[9, 8, 7, 6])?;
            e.ptr(modifier, "data", data.old)?;
            e.push(curve.key, "modifiers", modifier)?;
            let group = e.add(action.old, "bActionGroup", 1)?;
            e.string(group, "name", "Grp")?;
            e.ptr(group, "channels.first", curve.key.old)?;
            e.ptr(group, "channels.last", curve.key.old)?;
            e.ptr(curve.key, "grp", group.old)?;
            e.push(action, "groups", group)?;
            let adt = e.add(object_old, "AnimData", 1)?;
            e.ptr(Key::id(object_old), "adt", adt.old)?;
            e.ptr(adt, "action", action.old)?;
            e.int(adt, "slot_handle", 0)?;
            e.floats(adt, "act_influence", &[1.0])?;
            Ok((action.old, curve.key.old, fpt.old, modifier.old, data.old))
        })?;
        assert!(engine.keyframe_delete(object, "location", 0, Some(1.0))?);
        let document = engine.document();
        let action = document.get(action_old).expect("action");
        assert!(action.list("curves").next().is_none());
        let group = action.list("groups").next().expect("group");
        assert_eq!(group.ptr("channels.first"), 0);
        assert_eq!(group.ptr("channels.last"), 0);
        for removed in [curve_old, fpt_old, modifier_old, data_old] {
            assert!(
                document.blocks().iter().all(|block| block.old != removed),
                "block {removed:#x} was not deleted"
            );
        }
        Ok(())
    }

    #[test]
    fn auto_clamped_handles_do_not_overshoot() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        engine.set_json(object, "location", json!([0.0, 0.0, 0.0]))?;
        engine.keyframe_insert(object, "location", 0, Some(1.0))?;
        engine.set_json(object, "location", json!([9.0, 0.0, 0.0]))?;
        engine.keyframe_insert(object, "location", 0, Some(2.0))?;
        engine.set_json(object, "location", json!([10.0, 0.0, 0.0]))?;
        engine.keyframe_insert(object, "location", 0, Some(11.0))?;
        let curves = action_curves(&engine, 1);
        let curve = curves
            .iter()
            .find(|curve| curve.rna_path == "location" && curve.array_index == 0)
            .expect("location x curve");
        assert_eq!(curve.keyframes.len(), 3);
        assert!(
            curve.keyframes[1].handle_right[1] <= 10.0 + 1e-4,
            "auto-clamped right handle overshoots: {}",
            curve.keyframes[1].handle_right[1]
        );
        engine.frame_set(6)?;
        let x = translation(&engine)[0];
        assert!(
            (9.0 - 1e-4..=10.0 + 1e-4).contains(&x),
            "frame 6 value {x} is not monotonic between 9 and 10"
        );
        Ok(())
    }

    #[test]
    fn authored_free_handles_survive_keyframe_insert() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        let object_old = object.old();
        engine.set_json(object, "location", json!([0.0, 0.0, 0.0]))?;
        engine.edit(move |e| {
            let action = e.add_id(Kind::Action, "Legacy")?;
            let keys = [KeyData::new(1.0, 0.0), KeyData::new(8.0, 5.0)];
            let curve = create_fcurve(e, action.old, "location", 0, &keys)?;
            e.push(action, "curves", curve.key)?;
            let layout = bez_layout(e.file)?;
            let endian = e.file.header().endian;
            let bytes = e.bytes_mut(Key::data(action.old, curve.bezt_old))?;
            put_optional_uint(bytes, 0, layout.h1, 0, endian)?;
            put_optional_uint(bytes, 0, layout.h2, 0, endian)?;
            put_f32(bytes, layout.vec.offset, 0.25, endian)?;
            put_f32(bytes, layout.vec.offset + 4, -1.5, endian)?;
            put_f32(bytes, layout.vec.offset + 24, 1.75, endian)?;
            put_f32(bytes, layout.vec.offset + 28, 2.5, endian)?;
            let adt = e.add(object_old, "AnimData", 1)?;
            e.ptr(Key::id(object_old), "adt", adt.old)?;
            e.ptr(adt, "action", action.old)?;
            e.int(adt, "slot_handle", 0)?;
            Ok(())
        })?;
        let initial = engine.document().actions().next().expect("action");
        let first = &initial.fcurves[0].keyframes[0];
        assert_eq!(first.handle_left, [0.25, -1.5]);
        assert_eq!(first.handle_right, [1.75, 2.5]);
        engine.set_json(object, "location", json!([7.0, 0.0, 0.0]))?;
        engine.keyframe_insert(object, "location", 0, Some(20.0))?;
        let action = engine.document().actions().next().expect("action");
        let first = &action.fcurves[0].keyframes[0];
        assert_eq!(first.handle_left_type, 0);
        assert_eq!(first.handle_right_type, 0);
        assert_eq!(first.handle_left, [0.25, -1.5]);
        assert_eq!(first.handle_right, [1.75, 2.5]);
        Ok(())
    }

    #[test]
    fn anim_data_influence_preserved_for_existing_data() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        let object_old = object.old();
        engine.keyframe_insert(object, "location", -1, Some(1.0))?;
        engine.edit(move |e| {
            let value = e.value(Key::id(object_old))?;
            let adt = value.ptr("adt");
            e.floats(Key::data(object_old, adt), "act_influence", &[0.25])?;
            Ok(())
        })?;
        engine.set_json(object, "location", json!([2.0, 0.0, 0.0]))?;
        engine.keyframe_insert(object, "location", 0, Some(4.0))?;
        let value = engine.document().get(object_old).expect("object");
        let adt = value.follow("adt").expect("adt");
        assert_eq!(adt.float("act_influence"), 0.25);
        let other = engine.create_object("Other", None)?;
        engine.keyframe_insert(other, "location", 0, Some(1.0))?;
        let value = engine.document().get(other.old()).expect("other");
        assert_eq!(
            value.follow("adt").expect("adt").float("act_influence"),
            1.0
        );
        Ok(())
    }

    #[test]
    fn pose_bones_keyframe_from_bone_object_and_channel() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let armature = engine.create(Kind::Armature, "Arm")?;
        let bone = engine.create_bone(armature, "B", [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], None)?;
        let rig = engine.create_object("Rig", Some(armature))?;
        let rig_old = rig.old();
        engine.keyframe_insert(bone, "location", -1, Some(1.0))?;
        engine.keyframe_insert(rig, "pose.bones[\"B\"].location", 0, Some(2.0))?;
        let (pose_old, channel_old) = engine.edit(move |e| {
            let pose = e.add(rig_old, "bPose", 1)?;
            let channel = e.add(rig_old, "bPoseChannel", 1)?;
            e.string(channel, "name", "B")?;
            e.floats(channel, "loc", &[0.5, 0.0, 0.0])?;
            e.ptr(Key::id(rig_old), "pose", pose.old)?;
            e.push(Key::data(rig_old, pose.old), "chanbase", channel)?;
            Ok((pose.old, channel.old))
        })?;
        let _ = pose_old;
        let channel = engine.handle(Key::data(rig_old, channel_old))?;
        engine.keyframe_insert(channel, "location", 0, Some(3.0))?;
        let action = engine.document().actions().next().expect("action");
        let curves: Vec<_> = action.slot_fcurves(1).collect();
        let path = "pose.bones[\"B\"].location";
        let x = curves
            .iter()
            .find(|curve| curve.rna_path == path && curve.array_index == 0)
            .expect("pose bone location x curve");
        let frames: Vec<(f32, f32)> = x
            .keyframes
            .iter()
            .map(|key| (key.frame, key.value))
            .collect();
        assert_eq!(frames, vec![(1.0, 0.0), (2.0, 0.0), (3.0, 0.5)]);
        Ok(())
    }

    #[test]
    fn multi_step_and_escaped_properties_keyframe() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Cube", None)?;
        let modifier = engine.create_modifier(object, "SUBSURF", "Subsurf")?;
        engine.set_json(modifier, "levels", json!(2))?;
        engine.keyframe_insert(object, "modifiers[\"Subsurf\"].levels", -1, Some(1.0))?;
        engine.set_json(modifier, "levels", json!(3))?;
        engine.keyframe_insert(modifier, "levels", -1, Some(7.0))?;
        let constraint = engine.create_constraint(object, "COPY_LOCATION", "Copy")?;
        engine.set_json(constraint, "influence", json!(0.5))?;
        engine.keyframe_insert(object, "constraints[\"Copy\"].influence", -1, Some(1.0))?;
        engine.set_json(constraint, "influence", json!(0.75))?;
        engine.keyframe_insert(constraint, "influence", -1, Some(7.0))?;
        engine.idprop_set(object, "grp", json!({"x": 3.0}))?;
        engine.keyframe_insert(object, "[\"grp\"][\"x\"]", -1, Some(1.0))?;
        engine.idprop_set(object, "a\"b", json!(4.0))?;
        engine.keyframe_insert(object, "[\"a\\\"b\"]", -1, Some(1.0))?;
        engine.idprop_set(object, "c\\d", json!(5.0))?;
        engine.keyframe_insert(object, "[\"c\\\\d\"]", -1, Some(1.0))?;
        let camera = engine.create(Kind::Camera, "Cam")?;
        engine.keyframe_insert(camera, "dof.focus_distance", -1, Some(1.0))?;
        let material = engine.create(Kind::Material, "Mat")?;
        engine.remove_node_tree(material)?;
        let tree = engine.create_node_tree(material, "Tree")?;
        let node = engine.create_node(tree, "ShaderNodeBsdfPrincipled", "Principled BSDF")?;
        let _socket =
            engine.create_input_socket(node, "NodeSocketFloat", "Base Color", "Base Color")?;
        engine.keyframe_insert(
            tree,
            "nodes[\"Principled BSDF\"].inputs[0].default_value",
            0,
            Some(1.0),
        )?;
        let actions: Vec<_> = engine.document().actions().collect();
        let paths: Vec<String> = actions
            .iter()
            .flat_map(|action| action.all_fcurves())
            .map(|curve| curve.rna_path.clone())
            .collect();
        for (path, values) in [
            ("modifiers[\"Subsurf\"].levels", [2., 3.]),
            ("constraints[\"Copy\"].influence", [0.5, 0.75]),
        ] {
            let mut curves = actions.iter().flat_map(|action| action.all_fcurves())
                .filter(|curve| curve.rna_path == path);
            let curve = curves.next().expect(path);
            assert!(curves.next().is_none(), "duplicate channel for {path}");
            let keys: Vec<_> = curve.keyframes.iter().map(|key| (key.frame, key.value)).collect();
            assert_eq!(keys, [(1., values[0]), (7., values[1])], "{path}");
        }
        for expected in [
            "[\"grp\"][\"x\"]",
            "[\"a\\\"b\"]",
            "[\"c\\\\d\"]",
            "dof.focus_distance",
            "nodes[\"Principled BSDF\"].inputs[0].default_value",
        ] {
            assert!(
                paths.iter().any(|path| path == expected),
                "missing {expected}"
            );
        }
        Ok(())
    }

    #[test]
    fn node_tree_sockets_on_world_lamp_and_outputs_keyframe() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let world = engine.create(Kind::World, "World")?;
        engine.remove_node_tree(world)?;
        let tree = engine.create_node_tree(world, "Tree")?;
        let node = engine.create_node(tree, "ShaderNodeValue", "Value")?;
        let output = engine.create_output_socket(node, "NodeSocketFloat", "Value", "Value")?;
        engine.set_socket_float(output, 2.5)?;
        engine.keyframe_insert(output, "default_value", -1, Some(1.0))?;
        let action = engine.document().actions().next().expect("action");
        let curve = action.slot_fcurves(1).next().expect("curve");
        assert_eq!(
            curve.rna_path,
            "nodes[\"Value\"].outputs[\"Value\"].default_value"
        );
        assert_eq!(curve.keyframes[0].value, 2.5);

        let lamp = engine.create(Kind::Light, "Lamp")?;
        let lamp_old = lamp.old();
        let tree_key = engine.edit(move |e| {
            let tree = e.add(lamp_old, "bNodeTree", 1)?;
            e.string(tree, "id.name", "NTLampTree")?;
            e.int(tree, "id.us", 1)?;
            e.string(tree, "idname", "ShaderNodeTree")?;
            e.int(tree, "type", 0)?;
            e.int(tree, "next_node_identifier_seed", 1)?;
            e.ptr(Key::id(lamp_old), "nodetree", tree.old)?;
            Ok(tree)
        })?;
        let lamp_tree = engine.handle(tree_key)?;
        let lamp_node = engine.create_node(lamp_tree, "ShaderNodeValue", "Value")?;
        let lamp_output =
            engine.create_output_socket(lamp_node, "NodeSocketFloat", "Value", "Value")?;
        engine.set_socket_float(lamp_output, 1.5)?;
        engine.keyframe_insert(lamp_output, "default_value", -1, Some(1.0))?;
        let actions: Vec<_> = engine.document().actions().collect();
        let curve = actions
            .iter()
            .flat_map(|action| action.all_fcurves())
            .find(|curve| curve.keyframes[0].value == 1.5)
            .expect("lamp curve");
        assert_eq!(
            curve.rna_path,
            "nodes[\"Value\"].outputs[\"Value\"].default_value"
        );
        Ok(())
    }

    #[test]
    fn pose_bone_keyframe_requires_real_bone_and_axis_angle_rest() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let armature = engine.create(Kind::Armature, "Arm")?;
        engine.create_bone(armature, "B", [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], None)?;
        let rig = engine.create_object("Rig", Some(armature))?;
        let before = engine.exact_save().to_vec();
        let error = engine
            .keyframe_insert(rig, "pose.bones[\"Typo\"].location", -1, Some(1.0))
            .unwrap_err();
        assert_eq!(error.code, super::super::BA_ERR_NOT_FOUND);
        assert_eq!(engine.exact_save(), before.as_slice());

        let plain = engine.create_object("Plain", None)?;
        let before = engine.exact_save().to_vec();
        assert!(
            engine
                .keyframe_insert(plain, "pose.bones[\"B\"].location", -1, Some(1.0))
                .is_err()
        );
        assert_eq!(engine.exact_save(), before.as_slice());

        engine.keyframe_insert(rig, "pose.bones[\"B\"].rotation_axis_angle", -1, Some(1.0))?;
        let action = engine.document().actions().next().expect("action");
        let mut values: Vec<(i32, f32)> = action
            .slot_fcurves(1)
            .filter(|curve| curve.rna_path == "pose.bones[\"B\"].rotation_axis_angle")
            .map(|curve| (curve.array_index, curve.keyframes[0].value))
            .collect();
        values.sort_by_key(|(index, _)| *index);
        assert_eq!(values, vec![(0, 0.0), (1, 0.0), (2, 1.0), (3, 0.0)]);
        Ok(())
    }

    #[test]
    fn subrecord_custom_property_keyframe_path_has_no_extra_dot() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let armature = engine.create(Kind::Armature, "Arm")?;
        let bone = engine.create_bone(armature, "B", [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], None)?;
        let _rig = engine.create_object("Rig", Some(armature))?;
        engine.idprop_set(bone, "ctrl", json!(1.0))?;
        engine.keyframe_insert(bone, "[\"ctrl\"]", -1, Some(1.0))?;

        let material = engine.create(Kind::Material, "Mat")?;
        engine.remove_node_tree(material)?;
        let tree = engine.create_node_tree(material, "Tree")?;
        let node = engine.create_node(tree, "ShaderNodeValue", "Value")?;
        engine.idprop_set(node, "ctrl", json!(2.0))?;
        engine.keyframe_insert(node, "[\"ctrl\"]", -1, Some(2.0))?;

        let actions: Vec<_> = engine.document().actions().collect();
        let paths: Vec<String> = actions
            .iter()
            .flat_map(|action| action.all_fcurves())
            .map(|curve| curve.rna_path.clone())
            .collect();
        assert!(
            paths
                .iter()
                .any(|path| path == "pose.bones[\"B\"][\"ctrl\"]"),
            "{paths:?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path == "nodes[\"Value\"][\"ctrl\"]"),
            "{paths:?}"
        );
        assert!(!paths.iter().any(|path| path.contains(".[")), "{paths:?}");
        Ok(())
    }
}
#[cfg(test)]
mod nla_layer_tests {
    use super::*;
    use crate::dom::NativeEngine;

    #[test]
    fn nla_layer_replace_combine_and_hold() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Rig", None)?;
        let channels = vec![(
            "location".to_owned(),
            vec![
                (48.0, vec![10.0, 0.0, 0.0]),
                (60.0, vec![20.0, 0.0, 0.0]),
            ],
        )];
        let strip = engine.upsert_nla_layer(
            object.old(),
            "fall",
            false,
            48.0,
            60.0,
            &channels,
        )?;
        let action_old = {
            let file = engine.document();
            let value = file.get(object.old()).unwrap();
            let data = ba_blend::rig::anim_data(value).expect("anim data");
            assert_eq!(data.tracks.len(), 1);
            assert_eq!(data.tracks[0].strips.len(), 1);
            let s = &data.tracks[0].strips[0];
            assert_eq!(s.blend_mode, 0);
            assert_eq!(s.extend_mode, 1);
            assert_eq!((s.start, s.end), (48.0, 60.0));
            assert_eq!((s.actstart, s.actend), (48.0, 60.0));
            let actions: Vec<_> = file.actions().collect();
            let mut base = ba_anim::action::Values::new();
            base.insert(("location".to_owned(), 0), 42.0);
            let before = ba_anim::action::evaluate(&data, &actions, 47.0, &base)?;
            assert_eq!(before.get(&("location".to_owned(), 0)), Some(&42.0));
            let at_start = ba_anim::action::evaluate(&data, &actions, 48.0, &base)?;
            assert_eq!(at_start.get(&("location".to_owned(), 0)), Some(&10.0));
            let at_end = ba_anim::action::evaluate(&data, &actions, 60.0, &base)?;
            assert_eq!(at_end.get(&("location".to_owned(), 0)), Some(&20.0));
            let after = ba_anim::action::evaluate(&data, &actions, 70.0, &base)?;
            assert_eq!(after.get(&("location".to_owned(), 0)), Some(&20.0));
            s.action
        };
        let channels2 = vec![(
            "location".to_owned(),
            vec![
                (48.0, vec![1.0, 0.0, 0.0]),
                (55.0, vec![2.0, 0.0, 0.0]),
            ],
        )];
        let replaced = engine.upsert_nla_layer(
            object.old(),
            "fall",
            true,
            48.0,
            55.0,
            &channels2,
        )?;
        assert_eq!(replaced, strip);
        let file = engine.document();
        let value = file.get(object.old()).unwrap();
        let data = ba_blend::rig::anim_data(value).expect("anim data");
        assert_eq!(data.tracks.len(), 1);
        assert_eq!(data.tracks[0].strips.len(), 1);
        let s = &data.tracks[0].strips[0];
        assert_eq!(s.action, action_old);
        assert_eq!(s.blend_mode, 4);
        assert_eq!(s.extend_mode, 1);
        assert_eq!((s.start, s.end), (48.0, 55.0));
        Ok(())
    }
}
