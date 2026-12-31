//! Typed armature and action views.
//!
//! Armatures expose bones in depth-first hierarchy order with their local and
//! armature-space rest data. Actions expose legacy `bAction.curves` F-Curves and
//! the layered Blender 4.4+/5.3 model (layers, strips, strip data, channel bags,
//! slots and per-slot channel bags). Animation data exposes the active action,
//! slot, action influence and NLA tracks/strips; F-Curves expose extrapolation,
//! easing and ordered F-Modifiers. Everything is an owned snapshot.

use crate::{Blend, Value, dna::Field};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet as HashSet};
use std::sync::Arc;

fn as_i32(v: Value<'_>, name: &str) -> i32 {
    i32::try_from(v.int(name)).unwrap_or(0)
}

fn as_i16(v: Value<'_>, name: &str) -> i16 {
    i16::try_from(v.int(name)).unwrap_or(0)
}

fn as_i8(v: Value<'_>, name: &str) -> i8 {
    i8::try_from(v.int(name)).unwrap_or(0)
}

fn as_usize(v: Value<'_>, name: &str) -> usize {
    usize::try_from(v.int(name)).unwrap_or(0)
}

fn mat4(v: Value<'_>, name: &str) -> [[f32; 4]; 4] {
    let f = v.floats::<16>(name);
    std::array::from_fn(|col| std::array::from_fn(|row| f[col * 4 + row]))
}

fn mat3(v: Value<'_>, name: &str) -> [[f32; 3]; 3] {
    let f = v.floats::<9>(name);
    std::array::from_fn(|col| std::array::from_fn(|row| f[col * 3 + row]))
}

fn field_string(v: Value<'_>, names: &[&str]) -> String {
    for name in names {
        if v.field(name).is_some() {
            return v.string(name).to_owned();
        }
    }
    String::new()
}

fn field_i32(v: Value<'_>, names: &[&str]) -> i32 {
    for name in names {
        if v.field(name).is_some() {
            return as_i32(v, name);
        }
    }
    0
}

fn field_f32(v: Value<'_>, names: &[&str]) -> f32 {
    for name in names {
        if v.field(name).is_some() {
            return v.float(name);
        }
    }
    0.0
}

fn field_ptr(v: Value<'_>, names: &[&str]) -> u64 {
    for name in names {
        if v.field(name).is_some() {
            return v.ptr(name);
        }
    }
    0
}

/// Follow a pointer field and verify the target's SDNA structure. This also
/// handles untyped `void *` fields such as `FModifier.data`.
fn follow_typed<'a>(v: Value<'a>, field: &str, ty: &str) -> Option<Value<'a>> {
    let old = v.ptr(field);
    if old == 0 {
        return None;
    }
    let target = v.follow(field).or_else(|| v.get(old))?;
    (target.ty() == ty).then_some(target)
}

fn iter_layered_items<'a>(
    owner: Value<'a>,
    array_field: &'static str,
    count_field: &'static str,
    list_field: &'static str,
) -> impl Iterator<Item = Value<'a>> + use<'a> {
    let array = owner.field(array_field).is_some();
    array
        .then(|| owner.pointers(array_field).take(as_usize(owner, count_field)))
        .into_iter()
        .flatten()
        .filter_map(move |old| owner.get(old))
        .chain((!array).then(|| owner.list(list_field)).into_iter().flatten())
}

fn layered_items<'a>(
    owner: Value<'a>,
    array_field: &'static str,
    count_field: &'static str,
    list_field: &'static str,
) -> Vec<Value<'a>> {
    iter_layered_items(owner, array_field, count_field, list_field).collect()
}

/// One armature datablock (`AR`).
#[derive(Debug, Clone)]
pub struct Armature {
    /// Address of the armature block.
    pub old: u64,
    /// ID name without the `AR` prefix.
    pub name: String,
    /// Raw `bArmature.flag` bitfield (bit 0 = `ARM_RESTPOS`).
    pub flag: i32,
    /// All bones in depth-first order: roots and children follow their ListBase order.
    pub bones: Vec<Bone>,
    /// Indices into [`Self::bones`] for the root bones.
    pub roots: Vec<usize>,
}

impl Armature {
    /// Find a bone by its (unique, within an armature) name.
    pub fn bone(&self, name: &str) -> Option<&Bone> {
        self.bones.iter().find(|bone| bone.name == name)
    }

    /// Iterate root bones in `bArmature.bonebase` order.
    pub fn root_bones(&self) -> impl Iterator<Item = &Bone> + '_ {
        self.roots.iter().filter_map(|&i| self.bones.get(i))
    }
}

/// One armature bone with local and rest-pose data.
#[derive(Debug, Clone)]
pub struct Bone {
    /// Address of the serialized `Bone` block.
    pub old: u64,
    /// Bone name (`Bone.name`).
    pub name: String,
    /// Index of the parent in [`Armature::bones`], or `None` for roots.
    pub parent: Option<usize>,
    /// Serialized `Bone.parent` address.
    pub parent_old: u64,
    /// Indices of the child bones in [`Armature::bones`].
    pub children: Vec<usize>,
    /// Head in edit/bone space.
    pub head: [f32; 3],
    /// Tail in edit/bone space.
    pub tail: [f32; 3],
    /// Roll in edit/bone space.
    pub roll: f32,
    /// Head in armature space (rest pose).
    pub arm_head: [f32; 3],
    /// Tail in armature space (rest pose).
    pub arm_tail: [f32; 3],
    /// Roll in armature space (rest pose).
    pub arm_roll: f32,
    /// Rest pose matrix in armature space (`Bone.arm_mat`) in Blender's
    /// column-major DNA order: `rest[3][0..3]` is the head translation.
    pub rest: [[f32; 4]; 4],
    /// Local bone-space orientation matrix (`Bone.bone_mat`).
    pub bone_mat: [[f32; 3]; 3],
    /// Bone length.
    pub length: f32,
    /// Raw `eBone_Flag` value.
    pub flag: i32,
    /// Number of B-Bone segments.
    pub segments: i16,
    /// Blender scale inheritance mode (full, fix shear, aligned, average or none).
    pub inherit_scale_mode: i32,
    /// Deform envelope: `rad_head`, `rad_tail`, `dist` (falloff) and `weight`.
    pub head_radius: f32,
    pub tail_radius: f32,
    pub envelope_distance: f32,
    pub envelope_weight: f32,
}

impl Bone {
    /// Alias for [`Self::rest`].
    pub const fn rest_matrix(&self) -> [[f32; 4]; 4] {
        self.rest
    }

    /// Resolve the parent bone in the owning armature.
    pub fn parent_bone<'a>(&self, armature: &'a Armature) -> Option<&'a Bone> {
        self.parent.and_then(|i| armature.bones.get(i))
    }

    /// Resolve the child bones in the owning armature.
    pub fn child_bones<'a>(&'a self, armature: &'a Armature) -> impl Iterator<Item = &'a Bone> {
        self.children.iter().filter_map(|&i| armature.bones.get(i))
    }
}

/// One action datablock (`AC`).
#[derive(Debug, Clone)]
pub struct Action {
    /// Address of the action block.
    pub old: u64,
    /// ID name without the `AC` prefix.
    pub name: String,
    /// Manually set playback range start (`frame_start`).
    pub frame_start: f32,
    /// Manually set playback range end (`frame_end`).
    pub frame_end: f32,
    /// `bAction.idroot` (ID type code, 0 if assigned lazily).
    pub idroot: i32,
    /// Legacy non-layered F-Curves (`bAction.curves`).
    pub fcurves: Vec<FCurve>,
    /// Slots declared by the action (Blender 4.4+).
    pub slots: Vec<ActionSlot>,
    /// Animation layers and their strips/channel bags (Blender 4.4+).
    pub layers: Vec<ActionLayer>,
}

impl Action {
    /// Find a slot by its numeric handle.
    pub fn slot(&self, handle: i32) -> Option<&ActionSlot> {
        self.slots.iter().find(|slot| slot.handle == handle)
    }

    /// Find a slot by its identifier string.
    pub fn slot_named(&self, name: &str) -> Option<&ActionSlot> {
        self.slots.iter().find(|slot| slot.name == name)
    }

    /// Iterate every channel bag in layer/strip order.
    pub fn channelbags(&self) -> impl Iterator<Item = &ActionChannelBag> {
        self.layers
            .iter()
            .flat_map(|layer| layer.strips.iter())
            .flat_map(|strip| strip.channelbags.iter())
    }

    /// Iterate layered F-Curves belonging to the slot with `handle`.
    pub fn slot_fcurves(&self, handle: i32) -> impl Iterator<Item = &FCurve> {
        self.channelbags()
            .filter(move |bag| bag.slot_handle == handle)
            .flat_map(|bag| bag.fcurves.iter())
    }

    /// Iterate legacy F-Curves followed by all layered channel-bag F-Curves.
    pub fn all_fcurves(&self) -> impl Iterator<Item = &FCurve> {
        self.fcurves
            .iter()
            .chain(self.channelbags().flat_map(|bag| bag.fcurves.iter()))
    }
}

/// An action slot (`ActionSlot`, Blender 4.4+). The identifier starts with the
/// two-letter ID code, e.g. `OBObject`.
#[derive(Debug, Clone)]
pub struct ActionSlot {
    /// Address of the slot block.
    pub old: u64,
    /// Slot identifier (`identifier` in 5.4, `name` in the 5.3 seed SDNA).
    pub name: String,
    /// Intended ID type code (0 if not set).
    pub idtype: i16,
    /// Stable numeric identifier used by channel bags and `AnimData`.
    pub handle: i32,
    /// Raw `eActionSlot_Flag` value.
    pub flag: i32,
}

impl ActionSlot {
    /// Alias for [`Self::name`] matching Blender's field name.
    pub fn identifier(&self) -> &str {
        &self.name
    }

    /// Borrow the channels in this slot without copying their keyframes.
    pub fn channels<'a>(&self, action: &'a Action) -> impl Iterator<Item = &'a FCurve> + 'a {
        action.slot_fcurves(self.handle)
    }
}

/// An animation layer in a layered action.
#[derive(Debug, Clone)]
pub struct ActionLayer {
    /// Address of the layer block.
    pub old: u64,
    /// User-visible layer name.
    pub name: String,
    /// Layer influence (0..=1).
    pub influence: f32,
    /// Raw `layer_flags`.
    pub flags: i32,
    /// `layer_mix_mode` value.
    pub mix_mode: i32,
    /// Strips in this layer.
    pub strips: Vec<ActionStrip>,
}

/// A strip inside an action layer. Keyframe strips reference an entry of
/// `bAction.strip_keyframe_data_array` through [`Self::data_index`].
#[derive(Debug, Clone)]
pub struct ActionStrip {
    /// Address of the strip data block (strips are stored in arrays).
    pub old: u64,
    /// `int8_t strip_type` (0 = keyframe).
    pub strip_type: i8,
    /// Index into the action's strip keyframe data array (-1 = no data).
    pub data_index: i32,
    /// Start frame in animation time.
    pub frame_start: f32,
    /// End frame in animation time.
    pub frame_end: f32,
    /// Offset applied to the strip's contents in frames.
    pub frame_offset: f32,
    /// Channel bags attached to this strip's keyframe data.
    pub channelbags: Vec<ActionChannelBag>,
}

/// Keyframe channel bag (`ActionChannelBag`) for one slot in a strip.
#[derive(Debug, Clone)]
pub struct ActionChannelBag {
    /// Address of the channel bag block.
    pub old: u64,
    /// Resolved slot identifier, or empty if the handle has no declared slot.
    pub name: String,
    /// Slot handle this bag belongs to.
    pub slot_handle: i32,
    /// Channel groups indexing into `fcurves`.
    pub groups: Vec<ActionGroup>,
    /// F-Curves in this bag.
    pub fcurves: Vec<FCurve>,
}

/// A channel group (`bActionGroup`) in a channel bag.
#[derive(Debug, Clone)]
pub struct ActionGroup {
    /// Address of the group block.
    pub old: u64,
    /// Group name.
    pub name: String,
    /// Start index of this group's range in the channel bag's F-Curve array.
    pub fcurve_range_start: i32,
    /// Number of F-Curves in this group's range.
    pub fcurve_range_length: i32,
}

/// Settings of the first cycles F-Modifier on an F-Curve (`FMod_Cycles`).
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Cycles {
    /// Extrapolation before the keyframe range (`eFMod_Cycles_Mode`).
    pub before_mode: i32,
    /// Extrapolation after the keyframe range (`eFMod_Cycles_Mode`).
    pub after_mode: i32,
    /// Repeat count before the range (0 = unlimited).
    pub before_cycles: i32,
    /// Repeat count after the range (0 = unlimited).
    pub after_cycles: i32,
    /// Raw `FModifier.flag` bitfield (range restrict = 1 << 4, use influence = 1 << 5).
    pub flag: i32,
    /// Modifier influence when `FMODIFIER_FLAG_USEINFLUENCE` is set.
    pub influence: f32,
    /// Restricted range start frame.
    pub sfra: f32,
    /// Restricted range end frame.
    pub efra: f32,
    /// Restricted range blend-in length.
    pub blendin: f32,
    /// Restricted range blend-out length.
    pub blendout: f32,
}

/// An F-Curve with its RNA path, array index and keyframes.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FCurve {
    /// Address of the F-Curve block (all array elements share their block).
    pub old: u64,
    /// RNA data path (`rna_path`; also accepts 5.4+ `rna_path_ptr`).
    pub rna_path: String,
    /// Array index within the RNA property.
    pub array_index: i32,
    /// Resolved group name from `FCurve.grp`, if present.
    pub group: String,
    /// Raw `eFCurve_Flags` value.
    pub flag: i32,
    /// Value extrapolation mode (`eFCurve_Extend`).
    pub extend: i32,
    /// Cycles settings when that modifier is active and first in the stack.
    pub cycles: Option<Cycles>,
    /// Ordered modifier stack as stored in the curve.
    pub modifiers: Vec<CurveModifier>,
    /// Keyframes (or sampled points) in curve order.
    pub keyframes: Vec<Keyframe>,
}

impl FCurve {
    /// Alias for [`Self::keyframes`].
    pub fn keys(&self) -> &[Keyframe] {
        &self.keyframes
    }

    /// Alias for [`Self::rna_path`].
    pub fn path(&self) -> &str {
        &self.rna_path
    }
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CurveModifier {
    pub flag: i32,
    pub influence: f32,
    pub range: [f32; 2],
    pub blend: [f32; 2],
    pub data: ModifierData,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ModifierData {
    #[default]
    None,
    Generator { coefficients: Vec<f32>, factorized: bool, additive: bool, order: usize },
    Function { kind: i32, additive: bool, amplitude: f32, multiplier: f32, phase: f32, offset: f32 },
    Envelope { reference: f32, min: f32, max: f32, points: Vec<[f32; 3]> },
    Cycles(Cycles),
    Noise { size: f32, strength: f32, phase: f32, offset: f32, roughness: f32, lacunarity: f32, depth: i16, mode: i16, legacy: bool },
    Limits { flag: i32, x: [f32; 2], y: [f32; 2] },
    Stepped { flag: i32, step: f32, offset: f32, start: f32, end: f32 },
    Smooth { sigma: f32, width: i32 },
    Unsupported(String),
}

/// One keyframe (BezTriple) or sampled point (FPoint).
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Keyframe {
    /// Frame/time coordinate.
    pub frame: f32,
    /// Curve value at [`Self::frame`].
    pub value: f32,
    /// `(frame, value)` pair matching Blender's `BezTriple.vec[1]`.
    pub co: [f32; 2],
    /// Left handle `(frame, value)`.
    pub handle_left: [f32; 2],
    /// Right handle `(frame, value)`.
    pub handle_right: [f32; 2],
    /// `eBezTriple_Interpolation` for a BezTriple; 0 for sampled FPoints.
    pub interpolation: u8,
    /// Left handle type (`h1`).
    pub handle_left_type: u8,
    /// Right handle type (`h2`).
    pub handle_right_type: u8,
    /// `eBezTriple_Easing` value.
    pub easing: u8,
    /// `BEZT_IPO_BACK` overshoot.
    pub back: f32,
    /// `BEZT_IPO_ELASTIC` amplitude.
    pub amplitude: f32,
    /// `BEZT_IPO_ELASTIC` period.
    pub period: f32,
    /// True when produced from a sampled `FPoint` array rather than `BezTriple`.
    pub sampled: bool,
}

/// Animation data for an ID block (`AnimData`) with its NLA stack.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnimData {
    /// Active action address (`AnimData.action`), or 0.
    pub action: u64,
    /// Active action slot handle (`AnimData.slot_handle`).
    pub slot_handle: i32,
    /// Action and slot displaced by the strip being tweaked.
    pub temporary_action: u64,
    pub temporary_slot: i32,
    /// Influence of the active action (`act_influence`).
    pub influence: f32,
    /// Blend mode of the active action (`act_blendmode`).
    pub blend_mode: i32,
    /// Extrapolation mode of the active action (`act_extendmode`).
    pub extend_mode: i32,
    /// Raw `eAnimData_Flag` value.
    pub flags: i32,
    /// NLA tracks in list order.
    pub tracks: Vec<NlaTrack>,
}

impl AnimData {
    pub fn strips(&self) -> impl Iterator<Item = &NlaStrip> {
        let mut roots = self.tracks.iter().flat_map(|track| &track.strips);
        let mut nested: Vec<std::slice::Iter<'_, NlaStrip>> = Vec::new();
        std::iter::from_fn(move || loop {
            let strip = if let Some(children) = nested.last_mut() {
                if let Some(strip) = children.next() { strip }
                else { nested.pop(); continue; }
            } else { roots.next()? };
            if !strip.strips.is_empty() { nested.push(strip.strips.iter()); }
            return Some(strip);
        })
    }
}

/// One NLA track (`NlaTrack`) containing its strips in list order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NlaTrack {
    /// Raw `eNlaTrack_Flag` value.
    pub flags: i32,
    /// Non-linear animation strips in list order.
    pub strips: Vec<NlaStrip>,
}

/// One NLA strip (`NlaStrip`) reusing an action over a frame range.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NlaStrip {
    /// Referenced action address (`NlaStrip.act`), or 0.
    pub action: u64,
    /// Action slot handle used by this strip (`action_slot_handle`).
    pub slot_handle: i32,
    /// Start frame on the NLA timeline.
    pub start: f32,
    /// End frame on the NLA timeline.
    pub end: f32,
    /// Start frame inside the action.
    pub actstart: f32,
    /// End frame inside the action.
    pub actend: f32,
    /// Number of repeats of the action range.
    pub repeat: f32,
    /// Scale applied to the action range.
    pub scale: f32,
    /// Strip influence.
    pub influence: f32,
    /// Blend mode (`eNlaStrip_Blend_Mode`).
    pub blend_mode: i32,
    /// Extrapolation mode (`eNlaStrip_Extrapolate_Mode`).
    pub extend_mode: i32,
    /// Raw `eNlaStrip_Flag` value.
    pub flags: i32,
    /// Blend-in length in frames.
    pub blend_in: f32,
    /// Blend-out length in frames.
    pub blend_out: f32,
    /// Stored local evaluation time and animated strip controls.
    pub strip_time: f32,
    pub fcurves: Arc<[FCurve]>,
    pub modifiers: Arc<[CurveModifier]>,
    pub strip_type: i32,
    pub strips: Arc<[NlaStrip]>,
}

fn parse_armature(v: Value<'_>) -> Armature {
    let mut bones: Vec<Bone> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut seen: HashSet<(u64, usize)> = HashSet::default();
    let mut stack: Vec<(Value<'_>, Option<usize>)> =
        v.list("bonebase").map(|bone| (bone, None)).collect();
    stack.reverse();
    while let Some((bv, parent)) = stack.pop() {
        if !seen.insert((bv.old(), bv.offset())) {
            continue;
        }
        let index = bones.len();
        if let Some(parent_index) = parent {
            if let Some(parent_bone) = bones.get_mut(parent_index) {
                parent_bone.children.push(index);
            }
        } else {
            roots.push(index);
        }
        let children: Vec<_> = bv.list("childbase").collect();
        stack.extend(children.into_iter().rev().map(|child| (child, Some(index))));
        bones.push(Bone {
            old: bv.old(),
            name: bv.string("name").to_owned(),
            parent,
            parent_old: bv.ptr("parent"),
            children: Vec::new(),
            head: bv.floats::<3>("head"),
            tail: bv.floats::<3>("tail"),
            roll: bv.float("roll"),
            arm_head: bv.floats::<3>("arm_head"),
            arm_tail: bv.floats::<3>("arm_tail"),
            arm_roll: bv.float("arm_roll"),
            rest: mat4(bv, "arm_mat"),
            bone_mat: mat3(bv, "bone_mat"),
            length: bv.float("length"),
            flag: as_i32(bv, "flag"),
            segments: as_i16(bv, "segments"),
            inherit_scale_mode: as_i32(bv, "inherit_scale_mode"),
            head_radius: bv.float("rad_head"),
            tail_radius: bv.float("rad_tail"),
            envelope_distance: bv.float("dist"),
            envelope_weight: bv.float("weight"),
        });
    }
    Armature {
        old: v.old(),
        name: v.id_name().to_owned(),
        flag: as_i32(v, "flag"),
        bones,
        roots,
    }
}

#[derive(Default)]
struct ParseState {
    seen: HashSet<(u64, usize)>,
    seen_curves: HashSet<(u64, usize)>,
    seen_key_arrays: HashSet<u64>,
    curve: Option<(u16, [Option<Field>; 8])>,
    bezier: Option<(u16, BezierLayout)>,
    sample: Option<(u16, Floats)>,
}

impl ParseState {
    fn new() -> Self { Self::default() }

    fn mark(&mut self, v: Value<'_>) -> bool {
        self.seen.insert((v.old(), v.offset()))
    }
}

fn cached_layout<T: Copy>(cache: &mut Option<(u16, T)>, v: Value<'_>, build: impl FnOnce(Value<'_>) -> T) -> T {
    if let Some((sdna, layout)) = *cache
        && v.sdna() == sdna
    {
        return layout;
    }
    let layout = build(v);
    *cache = Some((v.sdna(), layout));
    layout
}

#[derive(Clone, Copy, Default)]
struct Floats {
    offset: usize,
    words: usize,
}

impl Floats {
    fn new(v: Value<'_>, name: &str) -> Self {
        v.member_layout(name).filter(|f| !f.pointer).map_or(Self::default(), |f| {
            Self { offset: f.offset, words: f.size / 4 }
        })
    }

    #[inline]
    fn read<const N: usize>(self, row: &[u8]) -> [f32; N] {
        let mut out = [0.; N];
        let len = self.words.min(N) * 4;
        for (value, raw) in out.iter_mut().zip(row[self.offset..self.offset + len].as_chunks::<4>().0) {
            *value = f32::from_le_bytes(*raw);
        }
        out
    }
}

#[derive(Clone, Copy)]
enum KeyByte {
    Missing,
    Unsigned(usize),
    Signed(usize),
    Other(Field),
}

impl KeyByte {
    fn new(v: Value<'_>, name: &str) -> Self {
        let Some(f) = v.member_layout(name).filter(|f| !f.pointer && f.count != 0) else { return Self::Missing; };
        let ty = v.file().dna().type_name(f.ty);
        if f.size / f.count != 1 {
            Self::Other(f)
        } else if ty.starts_with('u') || matches!(ty, "bool" | "char") {
            Self::Unsigned(f.offset)
        } else {
            Self::Signed(f.offset)
        }
    }

    #[inline]
    fn read(self, v: Value<'_>) -> u8 {
        match self {
            Self::Missing => 0,
            Self::Unsigned(offset) => v.bytes()[offset],
            Self::Signed(offset) => (v.bytes()[offset] as i8).max(0) as u8,
            Self::Other(field) => v.member(field).and_then(|f| u8::try_from(f.int("")).ok()).unwrap_or(0),
        }
    }
}

#[derive(Clone, Copy)]
struct BezierLayout {
    coords: Floats,
    modes: [KeyByte; 4],
    parameters: [Floats; 3],
}

impl BezierLayout {
    fn new(v: Value<'_>) -> Self {
        Self {
            coords: Floats::new(v, "vec"),
            modes: ["ipo", "h1", "h2", "easing"].map(|name| KeyByte::new(v, name)),
            parameters: ["back", "amplitude", "period"].map(|name| Floats::new(v, name)),
        }
    }

    #[inline]
    fn read(self, v: Value<'_>) -> Keyframe {
        let bytes = v.bytes();
        let m = self.coords.read::<8>(bytes);
        let [interpolation, handle_left_type, handle_right_type, easing] = self.modes.map(|f| f.read(v));
        let [back, amplitude, period] = self.parameters.map(|f| f.read::<1>(bytes)[0]);
        Keyframe {
            frame: m[3],
            value: m[4],
            co: [m[3], m[4]],
            handle_left: [m[0], m[1]],
            handle_right: [m[6], m[7]],
            interpolation,
            handle_left_type,
            handle_right_type,
            easing,
            back,
            amplitude,
            period,
            sampled: false,
        }
    }
}

/// Decode a driver F-Curve's optional mapping of driver output to property value.
pub fn driver_curve(value: Value<'_>) -> Option<FCurve> {
    let curve = parse_fcurve(value, &mut ParseState::new())?;
    (usize::try_from(value.int("totvert")).ok()? == curve.keyframes.len()).then_some(curve)
}

fn parse_fcurve(v: Value<'_>, state: &mut ParseState) -> Option<FCurve> {
    parse_fcurve_payload(v, state, true)
}

fn parse_fcurve_payload(v: Value<'_>, state: &mut ParseState, decode: bool) -> Option<FCurve> {
    if v.ty() != "FCurve" {
        return None;
    }
    if !state.seen_curves.insert((v.old(), v.offset())) {
        return None;
    }

    let [path, group, count, bezt, fpt, index, flag, extend] = cached_layout(&mut state.curve, v, |v| {
        [
            v.member_layout("rna_path").or_else(|| v.member_layout("rna_path_ptr")),
            v.member_layout("grp"), v.member_layout("totvert"), v.member_layout("bezt"),
            v.member_layout("fpt"), v.member_layout("array_index"), v.member_layout("flag"),
            v.member_layout("extend"),
        ]
    });
    let member = |f: Option<Field>| f.and_then(|f| v.member(f));
    let int = |f| member(f).map_or(0, |f| f.int(""));
    let want = usize::try_from(int(count)).unwrap_or(0);
    let mut keyframes = Vec::new();
    if want != 0 {
        let bezier = member(bezt).filter(|f| f.ptr("") != 0);
        let sampled = bezier.is_none();
        let ty = if sampled { "FPoint" } else { "BezTriple" };
        if let Some(field) = bezier.or_else(|| member(fpt)) {
            let old = field.ptr("");
            if old != 0
                && field.follow_pointer().is_some_and(|p| p.ty() == ty)
                && state.seen_key_arrays.insert(old)
                && decode
            {
                let rows = v.array_at(old).take(want);
                let len = rows.len();
                let mut rows = rows.peekable();
                if let Some(&first) = rows.peek().filter(|p| p.ty() == ty) {
                    keyframes.reserve_exact(len);
                    if sampled {
                        let layout = cached_layout(&mut state.sample, first, |p| Floats::new(p, "vec"));
                        keyframes.extend(rows.map(|p| {
                            let co = layout.read(p.bytes());
                            Keyframe { frame: co[0], value: co[1], co, sampled: true, ..Default::default() }
                        }));
                    } else {
                        let layout = cached_layout(&mut state.bezier, first, BezierLayout::new);
                        keyframes.extend(rows.map(|p| layout.read(p)));
                    }
                }
            }
        }
    }

    if !decode {
        return None;
    }
    let rna_path = member(path).map_or("", Value::string_value).to_owned();
    let group = member(group).and_then(Value::follow_pointer).map_or("", |g| g.string("name")).to_owned();
    let modifiers = parse_modifiers(v);
    let cycles = modifiers.first().and_then(|m| match m.data {
        ModifierData::Cycles(cycles) if m.flag & 9 == 0 => Some(cycles),
        _ => None,
    });
    Some(FCurve {
        old: v.old(),
        rna_path,
        array_index: i32::try_from(int(index)).unwrap_or(0),
        group,
        flag: i32::try_from(int(flag)).unwrap_or(0),
        extend: i32::try_from(int(extend)).unwrap_or(0),
        cycles,
        modifiers,
        keyframes,
    })
}

fn parse_modifiers(v: Value<'_>) -> Vec<CurveModifier> {
    v.list("modifiers")
        .filter(|m| m.ty() == "FModifier" && m.int("type") != 0)
        .map(|m| CurveModifier {
            flag: as_i32(m, "flag"),
            influence: m.float("influence"),
            range: [m.float("sfra"), m.float("efra")],
            blend: [m.float("blendin"), m.float("blendout")],
            data: modifier_data(m).unwrap_or_else(|| {
                let name = m.string("name");
                let kind = m.int("type");
                let ty = m.follow("data").map_or("missing type", |data| data.ty());
                ModifierData::Unsupported(format!("'{name}' ({ty}, type {kind})"))
            }),
        })
        .collect()
}

fn modifier_data(m: Value<'_>) -> Option<ModifierData> {
    let d = m.follow("data")?;
    let flag = as_i32(d, "flag");
    let x = |name| d.float(name);
    Some(match (m.int("type"), d.ty()) {
        (1, "FMod_Generator") => {
            let order = as_usize(d, "poly_order");
            let factorized = match d.int("mode") {
                0 => false,
                1 => true,
                _ => return None,
            };
            let count = as_usize(d, "arraysize");
            if count != if factorized { order.checked_mul(2)? } else { order.checked_add(1)? } {
                return None;
            }
            let coefficients = d.data("coefficients").unwrap_or_default()
                .get(..count.checked_mul(4)?)?.as_chunks::<4>().0.iter()
                .map(|&bytes| d.header().endian.f32(bytes)).collect();
            ModifierData::Generator { coefficients, factorized, order, additive: flag & 1 != 0 }
        }
        (2, "FMod_FunctionGenerator") if (0..=5).contains(&d.int("type")) => ModifierData::Function {
            kind: as_i32(d, "type"), additive: flag & 1 != 0, amplitude: x("amplitude"),
            multiplier: x("phase_multiplier"), phase: x("phase_offset"), offset: x("value_offset"),
        },
        (3, "FMod_Envelope") => ModifierData::Envelope {
            reference: x("midval"), min: x("min"), max: x("max"),
            points: d.array("data").take(as_usize(d, "totvert"))
                .map(|p| [p.float("time"), p.float("min"), p.float("max")]).collect(),
        },
        (4, "FMod_Cycles") => ModifierData::Cycles(Cycles {
            before_mode: as_i32(d, "before_mode"), after_mode: as_i32(d, "after_mode"),
            before_cycles: as_i32(d, "before_cycles"), after_cycles: as_i32(d, "after_cycles"),
            flag: as_i32(m, "flag"), influence: m.float("influence"),
            sfra: m.float("sfra"), efra: m.float("efra"),
            blendin: m.float("blendin"), blendout: m.float("blendout"),
        }),
        (5, "FMod_Noise") => ModifierData::Noise {
            size: x("size"), strength: x("strength"), phase: x("phase"), offset: x("offset"),
            roughness: x("roughness"), lacunarity: x("lacunarity"), depth: as_i16(d, "depth"),
            mode: as_i16(d, "modification"), legacy: d.int("legacy_noise") != 0,
        },
        (8, "FMod_Limits") => ModifierData::Limits {
            flag, x: [x("rect.xmin"), x("rect.xmax")], y: [x("rect.ymin"), x("rect.ymax")],
        },
        (9, "FMod_Stepped") if x("step_size") > 0.0 => ModifierData::Stepped {
            flag, step: x("step_size"), offset: x("offset"), start: x("start_frame"), end: x("end_frame"),
        },
        (10, "FMod_Smooth") if x("sigma") > 0.0 && (1..=100_000).contains(&d.int("filter_width")) => {
            ModifierData::Smooth { sigma: x("sigma"), width: as_i32(d, "filter_width") }
        }
        _ => return None,
    })
}

fn parse_slot(v: Value<'_>) -> ActionSlot {
    ActionSlot {
        old: v.old(),
        name: field_string(v, &["identifier", "name"]),
        idtype: as_i16(v, "idtype"),
        handle: as_i32(v, "handle"),
        flag: field_i32(v, &["slot_flags", "flag"]),
    }
}

fn parse_nla_strip(v: Value<'_>, seen: &mut std::collections::HashSet<u64>) -> Option<NlaStrip> {
    if v.ty() != "NlaStrip" || !seen.insert(v.old()) {
        return None;
    }
    Some(NlaStrip {
        action: field_ptr(v, &["act", "action"]),
        slot_handle: field_i32(v, &["action_slot_handle", "slot_handle"]),
        start: v.float("start"),
        end: v.float("end"),
        actstart: v.float("actstart"),
        actend: v.float("actend"),
        repeat: v.float("repeat"),
        scale: v.float("scale"),
        influence: v.float("influence"),
        blend_mode: field_i32(v, &["blendmode", "blend_mode"]),
        extend_mode: field_i32(v, &["extendmode", "extend_mode"]),
        flags: field_i32(v, &["flag", "flags"]),
        blend_in: field_f32(v, &["blendin", "blend_in"]),
        blend_out: field_f32(v, &["blendout", "blend_out"]),
        strip_time: v.float("strip_time"),
        fcurves: {
            let mut state = ParseState::new();
            v.list("fcurves").filter_map(|f| parse_fcurve(f, &mut state)).collect()
        },
        modifiers: parse_modifiers(v).into(),
        strip_type: as_i32(v, "type"),
        strips: v.list("strips").filter_map(|strip| parse_nla_strip(strip, seen)).collect::<Vec<_>>().into(),
    })
}

fn parse_nla_track(v: Value<'_>) -> Option<NlaTrack> {
    if v.ty() != "NlaTrack" {
        return None;
    }
    let mut strips = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for strip in layered_items(v, "strip_array", "strip_array_num", "strips") {
        if let Some(strip) = parse_nla_strip(strip, &mut seen) {
            strips.push(strip);
        }
    }
    Some(NlaTrack {
        flags: field_i32(v, &["flag", "flags"]),
        strips,
    })
}

fn parse_nla_tracks(v: Value<'_>) -> Vec<NlaTrack> {
    let mut tracks = Vec::new();
    for track in layered_items(v, "track_array", "track_array_num", "nla_tracks") {
        if let Some(track) = parse_nla_track(track) {
            tracks.push(track);
        }
    }
    tracks
}

fn parse_anim_data(v: Value<'_>) -> AnimData {
    AnimData {
        action: field_ptr(v, &["action"]),
        slot_handle: field_i32(v, &["slot_handle", "action_slot_handle"]),
        temporary_action: v.ptr("tmpact"),
        temporary_slot: as_i32(v, "tmp_slot_handle"),
        influence: field_f32(v, &["act_influence", "influence"]),
        blend_mode: field_i32(v, &["act_blendmode", "blend_mode", "blendmode"]),
        extend_mode: field_i32(v, &["act_extendmode", "extend_mode", "extendmode"]),
        flags: field_i32(v, &["flag", "flags"]),
        tracks: parse_nla_tracks(v),
    }
}

fn parse_group(v: Value<'_>, state: &mut ParseState) -> Option<ActionGroup> {
    if !state.mark(v) {
        return None;
    }
    Some(ActionGroup {
        old: v.old(),
        name: v.string("name").to_owned(),
        fcurve_range_start: as_i32(v, "fcurve_range_start"),
        fcurve_range_length: as_i32(v, "fcurve_range_length"),
    })
}

fn parse_channelbag(
    v: Value<'_>,
    slots: &[ActionSlot],
    state: &mut ParseState,
    sampled_slot: Option<i32>,
) -> Option<ActionChannelBag> {
    if !state.mark(v) {
        return None;
    }
    let slot_handle = as_i32(v, "slot_handle");
    if sampled_slot.is_some_and(|slot| slot == 0 || slot != slot_handle) {
        // Preserve first ownership of both the curve and its key block even
        // when this slot will never consume the curve payload.
        for group in iter_layered_items(v, "group_array", "group_array_num", "groups") {
            state.mark(group);
        }
        for curve in iter_layered_items(v, "fcurve_array", "fcurve_array_num", "fcurves") {
            parse_fcurve_payload(curve, state, false);
        }
        return None;
    }
    let fast_slot = slots.first().and_then(|first| {
        let index = usize::try_from(i64::from(slot_handle) - i64::from(first.handle)).ok()?;
        slots.get(index).filter(|slot| slot.handle == slot_handle)
    });
    let name = fast_slot.or_else(|| slots.iter().find(|slot| slot.handle == slot_handle))
        .map(|slot| slot.name.clone())
        .unwrap_or_default();
    let mut groups = Vec::new();
    for group in layered_items(v, "group_array", "group_array_num", "groups") {
        if let Some(group) = parse_group(group, state) {
            groups.push(group);
        }
    }
    let mut fcurves = Vec::new();
    for fcurve in layered_items(v, "fcurve_array", "fcurve_array_num", "fcurves") {
        if let Some(fcurve) = parse_fcurve(fcurve, state) {
            fcurves.push(fcurve);
        }
    }
    Some(ActionChannelBag {
        old: v.old(),
        name,
        slot_handle,
        groups,
        fcurves,
    })
}

fn parse_strip_data(
    v: Value<'_>,
    slots: &[ActionSlot],
    state: &mut ParseState,
    sampled_slot: Option<i32>,
) -> Vec<ActionChannelBag> {
    let mut bags = Vec::new();
    for bag in iter_layered_items(v, "channelbag_array", "channelbag_array_num", "channelbags") {
        if let Some(bag) = parse_channelbag(bag, slots, state, sampled_slot) {
            bags.push(bag);
        }
    }
    bags
}

/// Read a resolved action without decoding unrelated actions in the file.
pub fn action(value: Value<'_>) -> Option<Action> {
    (value.ty() == "bAction").then(|| parse_action(value))
}

/// A cheap classification of action paths; unused keyframe strips may
/// conservatively match. Sampling still uses the authoritative slot/layer data.
pub fn action_has_path(action: Value<'_>, mut predicate: impl FnMut(&str) -> bool) -> bool {
    let mut matches = |curve: Value<'_>| {
        curve.ty() == "FCurve" && predicate(
            curve.member_layout("rna_path").or_else(|| curve.member_layout("rna_path_ptr"))
                .and_then(|member| curve.member(member)).map_or("", Value::string_value),
        )
    };
    action.ty() == "bAction" && (
        action.list("curves").any(&mut matches)
        || iter_layered_items(action, "strip_keyframe_data_array", "strip_keyframe_data_array_num", "strip_keyframe_data")
            .flat_map(|strip| iter_layered_items(strip, "channelbag_array", "channelbag_array_num", "channelbags"))
            .flat_map(|bag| iter_layered_items(bag, "fcurve_array", "fcurve_array_num", "fcurves"))
            .any(matches)
    )
}

/// Visit keyed channels from enabled Action layers and the legacy curve list
/// without decoding key coordinates, handles, modifiers, or unreferenced strips.
pub fn visit_keyed_action_channels(
    action: Value<'_>,
    mut visit: impl FnMut(Option<i32>, &str, i64, i64),
) {
    if action.ty() != "bAction" {
        return;
    }
    let mut data: Vec<_> = iter_layered_items(
        action, "strip_keyframe_data_array", "strip_keyframe_data_array_num", "strip_keyframe_data",
    )
    .map(|record| (record, None))
    .collect();
    let mut sources = Vec::new();
    let mut seen_records = HashSet::default();
    for layer in iter_layered_items(action, "layer_array", "layer_array_num", "layers") {
        if !seen_records.insert((layer.old(), layer.offset())) {
            continue;
        }
        let enabled = layer.float("influence") != 0.0;
        for strip in iter_layered_items(layer, "strip_array", "strip_array_num", "strips") {
            if !seen_records.insert((strip.old(), strip.offset())) {
                continue;
            }
            let index = as_i32(strip, "data_index") as usize;
            if let Some((_, status)) = data.get_mut(index) {
                if status.is_none() {
                    sources.push(index);
                }
                *status = Some(enabled || status.unwrap_or(false));
            }
        }
    }
    let mut seen_curves = HashSet::default();
    let mut seen_keys = HashSet::default();
    let mut scan = |curve: Value<'_>, enabled, slot| {
        if curve.ty() != "FCurve" || !seen_curves.insert((curve.old(), curve.offset()))
            || curve.int("totvert") <= 0
        {
            return;
        }
        let (field, kind) = if curve.ptr("bezt") != 0 {
            ("bezt", "BezTriple")
        } else {
            ("fpt", "FPoint")
        };
        if curve.follow(field).is_some_and(|key| key.ty() == kind && seen_keys.insert(key.old()))
            && enabled
        {
            let path = if curve.field("rna_path").is_some() { "rna_path" } else { "rna_path_ptr" };
            visit(slot, curve.string(path), curve.int("flag"), curve.int("array_index"));
        }
    };
    for index in sources {
        let (strip_data, enabled) = data[index];
        for bag in iter_layered_items(strip_data, "channelbag_array", "channelbag_array_num", "channelbags") {
            if seen_records.insert((bag.old(), bag.offset())) {
                let slot = Some(as_i32(bag, "slot_handle"));
                for curve in iter_layered_items(bag, "fcurve_array", "fcurve_array_num", "fcurves") {
                    scan(curve, enabled == Some(true), slot);
                }
            }
        }
    }
    // A layered Action may mirror one of its slots through the legacy list.
    for curve in action.list("curves") {
        scan(curve, true, None);
    }
}

fn parse_action(v: Value<'_>) -> Action {
    parse_action_slots(v, None)
}

fn parse_action_slots(v: Value<'_>, sampled_slot: Option<i32>) -> Action {
    let mut state = ParseState::new();
    let mut slots = Vec::new();
    for slot in layered_items(v, "slot_array", "slot_array_num", "slots") {
        if state.mark(slot) {
            slots.push(parse_slot(slot));
        }
    }

    let strip_data = layered_items(
        v,
        "strip_keyframe_data_array",
        "strip_keyframe_data_array_num",
        "strip_keyframe_data",
    );
    let mut sources = FxHashMap::<usize, (usize, usize)>::default();
    let mut layers: Vec<ActionLayer> = Vec::new();
    for layer in layered_items(v, "layer_array", "layer_array_num", "layers") {
        if !state.mark(layer) {
            continue;
        }
        let mut strips: Vec<ActionStrip> = Vec::new();
        for strip in layered_items(layer, "strip_array", "strip_array_num", "strips") {
            if !state.mark(strip) {
                continue;
            }
            let strip_type = as_i8(strip, "strip_type");
            let data_index = as_i32(strip, "data_index");
            let mut channelbags = Vec::new();
            if let Ok(index) = usize::try_from(data_index)
                && let Some(data) = strip_data.get(index).copied()
            {
                if let Some(&(layer_idx, strip_idx)) = sources.get(&index) {
                    let source = if layer_idx == layers.len() {
                        &strips[strip_idx]
                    } else {
                        &layers[layer_idx].strips[strip_idx]
                    };
                    channelbags = source.channelbags.clone();
                } else {
                    sources.insert(index, (layers.len(), strips.len()));
                    channelbags = parse_strip_data(data, &slots, &mut state, sampled_slot);
                }
            }
            strips.push(ActionStrip {
                old: strip.old(),
                strip_type,
                data_index,
                frame_start: strip.float("frame_start"),
                frame_end: strip.float("frame_end"),
                frame_offset: strip.float("frame_offset"),
                channelbags,
            });
        }
        layers.push(ActionLayer {
            old: layer.old(),
            name: layer.string("name").to_owned(),
            influence: layer.float("influence"),
            flags: as_i32(layer, "layer_flags"),
            mix_mode: as_i32(layer, "layer_mix_mode"),
            strips,
        });
    }

    // Blender 4.4+ can also expose the first slot via the legacy curves
    // list for compatibility. Let the authoritative channel bags claim
    // those pointers first so the fallback never steals a slot's curves.
    let fcurves = if sampled_slot.is_some() {
        Vec::new()
    } else {
        v.list("curves").filter_map(|curve| parse_fcurve(curve, &mut state)).collect()
    };
    Action {
        old: v.old(),
        name: v.id_name().to_owned(),
        frame_start: v.float("frame_start"),
        frame_end: v.float("frame_end"),
        idroot: as_i32(v, "idroot"),
        fcurves,
        slots,
        layers,
    }
}

/// Read the animation data attached to an ID block such as `Object` or `Key`.
///
/// Returns `None` when the ID has no `AnimData` pointer. Passing an
/// `AnimData` value directly is also accepted.
pub fn anim_data(owner: Value<'_>) -> Option<AnimData> {
    let adt = if owner.ty() == "AnimData" {
        owner
    } else {
        follow_typed(owner, "adt", "AnimData")?
    };
    Some(parse_anim_data(adt))
}

impl Blend<'_> {
    /// Iterate armature datablocks (`AR`) as owned snapshots.
    pub fn armatures(&self) -> impl Iterator<Item = Armature> + '_ {
        self.ids("AR")
            .filter(|v| v.ty() == "bArmature")
            .map(parse_armature)
    }

    /// Decode only the Action at a known datablock address.
    pub fn action(&self, old: u64) -> Option<Action> {
        let block = self.id_block_meta(old)?;
        (block.code == *b"AC\0\0").then_some(())?;
        self.get(old).and_then(action)
    }

    /// Read the layered channels for one sampled slot, retaining strip metadata
    /// and the same F-Curve/key block alias ordering as the complete Action.
    pub fn action_for_slot(&self, old: u64, slot: i32) -> Option<Action> {
        let block = self.id_block_meta(old)?;
        (block.code == *b"AC\0\0").then_some(())?;
        self.get(old).filter(|v| v.ty() == "bAction").map(|v| parse_action_slots(v, Some(slot)))
    }

    /// Decode only the armature at a known datablock address.
    pub fn armature(&self, old: u64) -> Option<Armature> {
        let block = self.id_block_meta(old)?;
        (block.code == *b"AR\0\0").then_some(())?;
        self.get(old).filter(|v| v.ty() == "bArmature").map(parse_armature)
    }

    /// Iterate action datablocks (`AC`) as owned snapshots, including both
    /// legacy F-Curve lists and layered 4.4+/5.3 slot/channel-bag channels.
    pub fn actions(&self) -> impl Iterator<Item = Action> + '_ {
        const BATCH: usize = 32;
        const PARALLEL_BYTES: usize = 128 * 1024;
        let mut ids = self.ids("AC").filter(|v| v.ty() == "bAction").peekable();
        let mut ready = Vec::new().into_iter();
        std::iter::from_fn(move || {
            if let Some(action) = ready.next() {
                return Some(action);
            }
            let first = ids.next()?;
            if ids.peek().is_none() {
                return Some(parse_action(first));
            }
            let mut batch = [first; BATCH];
            let mut len = 1;
            for action in ids.by_ref().take(BATCH - 1) {
                batch[len] = action;
                len += 1;
            }
            let bytes = batch[..len].iter().flat_map(|v| self.owned_data(v.old()));
            let mut budget = PARALLEL_BYTES;
            let large = bytes.map(|(block, _)| block.len).any(|len| {
                budget = budget.saturating_sub(len);
                budget == 0
            });
            if large {
                ready = batch[..len].par_iter().copied().map(parse_action).collect::<Vec<_>>().into_iter();
            } else {
                ready = batch[1..len].iter().copied().map(parse_action).collect::<Vec<_>>().into_iter();
                return Some(parse_action(first));
            }
            ready.next()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Blend, Block, Dna, Header};

    type FixtureBlock = ([u8; 4], u64, usize, usize, Vec<u8>);
    struct Fixture {
        header: Header,
        dna: Dna,
        blocks: Vec<FixtureBlock>,
        next: u64,
    }

    impl Fixture {
        fn new() -> Self {
            let header = Header::parse(b"BLENDER17-01v0503").unwrap();
            let bytes = crate::compression::decode(include_bytes!("dna.bin.gz"), 1 << 20).unwrap();
            let dna = Dna::parse(&bytes, header).unwrap();
            Self {
                header,
                dna,
                blocks: Vec::new(),
                next: 0x10000,
            }
        }

        fn alloc(&mut self) -> u64 {
            self.next += 0x100;
            self.next
        }

        fn structure(&self, ty: &str) -> usize {
            self.dna
                .find(ty)
                .unwrap_or_else(|| panic!("missing DNA {ty}"))
        }

        fn record(&self, ty: &str) -> Vec<u8> {
            let index = self.structure(ty);
            vec![0u8; self.dna.structure(index).unwrap().size]
        }

        fn offset(&self, ty: &str, path: &str) -> usize {
            let mut index = self.structure(ty);
            let mut offset = 0;
            for part in path.split('.') {
                let field = self
                    .dna
                    .field(index, part)
                    .unwrap_or_else(|| panic!("missing field {ty}.{part}"));
                offset += field.offset;
                index = self
                    .dna
                    .find(self.dna.type_name(field.ty))
                    .unwrap_or(usize::MAX);
            }
            offset
        }

        fn pointer(&self, ty: &str, rec: &mut [u8], path: &str, value: u64) {
            let offset = self.offset(ty, path);
            rec[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }

        fn list(&self, ty: &str, rec: &mut [u8], path: &str, first: u64, last: u64) {
            let offset = self.offset(ty, path);
            rec[offset..offset + 8].copy_from_slice(&first.to_le_bytes());
            rec[offset + 8..offset + 16].copy_from_slice(&last.to_le_bytes());
        }

        fn int32(&self, ty: &str, rec: &mut [u8], path: &str, value: i32) {
            let offset = self.offset(ty, path);
            rec[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }

        fn int16(&self, ty: &str, rec: &mut [u8], path: &str, value: i16) {
            let offset = self.offset(ty, path);
            rec[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }

        fn byte(&self, ty: &str, rec: &mut [u8], path: &str, value: u8) {
            let offset = self.offset(ty, path);
            rec[offset] = value;
        }

        fn float(&self, ty: &str, rec: &mut [u8], path: &str, value: f32) {
            let offset = self.offset(ty, path);
            rec[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }

        fn floats(&self, ty: &str, rec: &mut [u8], path: &str, values: &[f32]) {
            let offset = self.offset(ty, path);
            for (i, value) in values.iter().enumerate() {
                let start = offset + i * 4;
                rec[start..start + 4].copy_from_slice(&value.to_le_bytes());
            }
        }

        fn text(&self, ty: &str, rec: &mut [u8], path: &str, value: &str) {
            let offset = self.offset(ty, path);
            let bytes = value.as_bytes();
            rec[offset..offset + bytes.len()].copy_from_slice(bytes);
            rec[offset + bytes.len()] = 0;
        }

        fn id(&mut self, code: &str, old: u64, ty: &str, rec: Vec<u8>) {
            let sdna = self.structure(ty);
            let mut bytes = [0u8; 4];
            bytes[..code.len()].copy_from_slice(code.as_bytes());
            self.blocks.push((bytes, old, sdna, 1, rec));
        }

        fn data(&mut self, old: u64, ty: &str, count: usize, rec: Vec<u8>) {
            let sdna = self.structure(ty);
            self.blocks.push((*b"DATA", old, sdna, count, rec));
        }

        fn raw(&mut self, old: u64, bytes: Vec<u8>) {
            self.blocks.push((*b"DATA", old, 0, 1, bytes));
        }

        fn pointers(values: &[u64]) -> Vec<u8> {
            let mut bytes = Vec::with_capacity(values.len() * 8);
            for &value in values {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            bytes
        }

        fn bytes(self) -> Vec<u8> {
            let mut out = self.header.encode().unwrap();
            for (code, old, sdna, count, payload) in self.blocks {
                let block = Block {
                    code,
                    old,
                    sdna,
                    count,
                    len: payload.len(),
                    start: 0,
                };
                out.extend(block.encode(self.header).unwrap());
                out.extend(payload);
            }
            let dna = self.dna.encode().unwrap();
            let dna_block = Block {
                code: *b"DNA1",
                old: 0x7000_0000,
                sdna: 0,
                count: 1,
                len: dna.len(),
                start: 0,
            };
            out.extend(dna_block.encode(self.header).unwrap());
            out.extend(dna);
            let end = Block {
                code: *b"ENDB",
                old: 0,
                sdna: 0,
                count: 0,
                len: 0,
                start: 0,
            };
            out.extend(end.encode(self.header).unwrap());
            out
        }
    }

    #[test]
    fn defaults_match_zeroed_animation() {
        let curve = FCurve::default();
        assert_eq!(curve.old, 0);
        assert_eq!(curve.rna_path, "");
        assert_eq!(curve.extend, 0);
        assert!(curve.cycles.is_none());
        assert!(curve.keyframes.is_empty());
        let key = Keyframe::default();
        assert_eq!(key.frame, 0.0);
        assert_eq!(key.back, 0.0);
        assert_eq!(key.amplitude, 0.0);
        assert_eq!(key.period, 0.0);
        assert!(!key.sampled);
        let cycles = Cycles::default();
        assert_eq!((cycles.before_mode, cycles.after_mode), (0, 0));
        assert_eq!((cycles.before_cycles, cycles.after_cycles), (0, 0));
        let data = AnimData::default();
        assert_eq!(data.action, 0);
        assert!(data.tracks.is_empty());
    }

    #[test]
    fn animation_data_and_nla_cycle_and_reuse() {
        let mut fx = Fixture::new();
        let object_old = fx.alloc();
        let static_old = fx.alloc();
        let adt_old = fx.alloc();
        let track1_old = fx.alloc();
        let track2_old = fx.alloc();
        let strip1_old = fx.alloc();
        let strip2_old = fx.alloc();
        let action_old = 0x9000_0040;

        let mut object = fx.record("Object");
        fx.text("Object", &mut object, "id.name", "OBAnimated");
        fx.pointer("Object", &mut object, "adt", adt_old);
        let mut static_object = fx.record("Object");
        fx.text("Object", &mut static_object, "id.name", "OBStatic");

        let mut adt = fx.record("AnimData");
        fx.pointer("AnimData", &mut adt, "action", action_old);
        fx.int32("AnimData", &mut adt, "slot_handle", 7);
        fx.float("AnimData", &mut adt, "act_influence", 0.75);
        fx.int16("AnimData", &mut adt, "act_blendmode", 2);
        fx.int16("AnimData", &mut adt, "act_extendmode", 3);
        fx.int32("AnimData", &mut adt, "flag", 0x55);
        fx.list("AnimData", &mut adt, "nla_tracks", track1_old, track2_old);

        // Cyclic track and strip links must terminate, and the same strip
        // blocks reused by both tracks must still be present in each track.
        let mut track1 = fx.record("NlaTrack");
        fx.pointer("NlaTrack", &mut track1, "next", track2_old);
        fx.int32("NlaTrack", &mut track1, "flag", 0x11);
        fx.list("NlaTrack", &mut track1, "strips", strip1_old, strip2_old);
        let mut track2 = fx.record("NlaTrack");
        fx.pointer("NlaTrack", &mut track2, "next", track1_old);
        fx.int32("NlaTrack", &mut track2, "flag", 0x22);
        fx.list("NlaTrack", &mut track2, "strips", strip1_old, strip2_old);

        let mut strip1 = fx.record("NlaStrip");
        fx.pointer("NlaStrip", &mut strip1, "next", strip2_old);
        fx.pointer("NlaStrip", &mut strip1, "act", action_old);
        fx.int32("NlaStrip", &mut strip1, "action_slot_handle", 7);
        fx.float("NlaStrip", &mut strip1, "influence", 0.9);
        fx.float("NlaStrip", &mut strip1, "start", 1.0);
        fx.float("NlaStrip", &mut strip1, "end", 10.0);
        fx.float("NlaStrip", &mut strip1, "actstart", 2.0);
        fx.float("NlaStrip", &mut strip1, "actend", 8.0);
        fx.float("NlaStrip", &mut strip1, "repeat", 2.5);
        fx.float("NlaStrip", &mut strip1, "scale", 0.5);
        fx.int16("NlaStrip", &mut strip1, "blendmode", 1);
        fx.int16("NlaStrip", &mut strip1, "extendmode", 4);
        fx.int32("NlaStrip", &mut strip1, "flag", 0x33);
        fx.float("NlaStrip", &mut strip1, "blendin", 0.25);
        fx.float("NlaStrip", &mut strip1, "blendout", 0.5);

        let mut strip2 = fx.record("NlaStrip");
        fx.pointer("NlaStrip", &mut strip2, "next", strip1_old);
        fx.pointer("NlaStrip", &mut strip2, "act", action_old);
        fx.int32("NlaStrip", &mut strip2, "action_slot_handle", 9);
        fx.float("NlaStrip", &mut strip2, "influence", 0.4);
        fx.float("NlaStrip", &mut strip2, "start", 20.0);
        fx.float("NlaStrip", &mut strip2, "end", 30.0);
        fx.float("NlaStrip", &mut strip2, "actstart", 21.0);
        fx.float("NlaStrip", &mut strip2, "actend", 29.0);
        fx.float("NlaStrip", &mut strip2, "repeat", 3.0);
        fx.float("NlaStrip", &mut strip2, "scale", 0.5);
        fx.int16("NlaStrip", &mut strip2, "blendmode", 2);
        fx.int16("NlaStrip", &mut strip2, "extendmode", 1);
        fx.int32("NlaStrip", &mut strip2, "flag", 0x44);
        fx.float("NlaStrip", &mut strip2, "blendin", 0.1);
        fx.float("NlaStrip", &mut strip2, "blendout", 0.2);

        fx.id("OB", object_old, "Object", object);
        fx.data(adt_old, "AnimData", 1, adt);
        fx.data(track1_old, "NlaTrack", 1, track1);
        fx.data(track2_old, "NlaTrack", 1, track2);
        fx.data(strip1_old, "NlaStrip", 1, strip1);
        fx.data(strip2_old, "NlaStrip", 1, strip2);
        fx.id("OB", static_old, "Object", static_object);

        let bytes = fx.bytes();
        let file = Blend::parse(&bytes).unwrap();
        let object = file
            .ids("OB")
            .find(|v| v.id_name() == "Animated")
            .expect("animated object");
        let data = anim_data(object).expect("animation data");
        assert_eq!(data.action, action_old);
        assert_eq!(data.slot_handle, 7);
        assert_eq!(data.influence, 0.75);
        assert_eq!(data.blend_mode, 2);
        assert_eq!(data.extend_mode, 3);
        assert_eq!(data.flags, 0x55);
        assert_eq!(data.tracks.len(), 2);
        assert_eq!(data.tracks[0].flags, 0x11);
        assert_eq!(data.tracks[1].flags, 0x22);
        assert_eq!(data.tracks[0].strips.len(), 2);
        assert_eq!(data.tracks[0].strips, data.tracks[1].strips);

        let strip = &data.tracks[0].strips[0];
        assert_eq!(strip.action, action_old);
        assert_eq!(strip.slot_handle, 7);
        assert_eq!(strip.start, 1.0);
        assert_eq!(strip.end, 10.0);
        assert_eq!(strip.actstart, 2.0);
        assert_eq!(strip.actend, 8.0);
        assert_eq!(strip.repeat, 2.5);
        assert_eq!(strip.scale, 0.5);
        assert_eq!(strip.influence, 0.9);
        assert_eq!(strip.blend_mode, 1);
        assert_eq!(strip.extend_mode, 4);
        assert_eq!(strip.flags, 0x33);
        assert_eq!(strip.blend_in, 0.25);
        assert_eq!(strip.blend_out, 0.5);
        assert_eq!(data.tracks[0].strips[1].slot_handle, 9);
        assert_eq!(data.tracks[0].strips[1].start, 20.0);

        let static_object = file
            .ids("OB")
            .find(|v| v.id_name() == "Static")
            .expect("static object");
        assert!(anim_data(static_object).is_none());
    }

    #[test]
    fn action_slots_fcurve_cycles_and_easing() {
        let mut fx = Fixture::new();
        let action_old = fx.alloc();
        let slot1_old = fx.alloc();
        let slot2_old = fx.alloc();
        let slot_array_old = fx.alloc();
        let group_old = fx.alloc();
        let group_array_old = fx.alloc();
        let fcurve_old = fx.alloc();
        let fcurve_array_old = fx.alloc();
        let bezt_old = fx.alloc();
        let path_old = fx.alloc();
        let noise_old = fx.alloc();
        let cycles_modifier_old = fx.alloc();
        let cycles_data_old = fx.alloc();
        let bag_old = fx.alloc();
        let bag_array_old = fx.alloc();
        let strip_data_old = fx.alloc();
        let strip_data_array_old = fx.alloc();
        let strip_old = fx.alloc();
        let strip_array_old = fx.alloc();
        let layer_old = fx.alloc();
        let layer_array_old = fx.alloc();

        let mut action = fx.record("bAction");
        fx.text("bAction", &mut action, "id.name", "ACAction");
        fx.pointer("bAction", &mut action, "slot_array", slot_array_old);
        fx.int32("bAction", &mut action, "slot_array_num", 2);
        fx.pointer("bAction", &mut action, "layer_array", layer_array_old);
        fx.int32("bAction", &mut action, "layer_array_num", 1);
        fx.pointer(
            "bAction",
            &mut action,
            "strip_keyframe_data_array",
            strip_data_array_old,
        );
        fx.int32("bAction", &mut action, "strip_keyframe_data_array_num", 1);
        fx.list("bAction", &mut action, "curves", fcurve_old, fcurve_old);
        fx.int32("bAction", &mut action, "idroot", 1);
        fx.float("bAction", &mut action, "frame_start", 1.0);
        fx.float("bAction", &mut action, "frame_end", 20.0);

        let mut slot1 = fx.record("ActionSlot");
        fx.text("ActionSlot", &mut slot1, "name", "OBAnimated");
        fx.int16("ActionSlot", &mut slot1, "idtype", 1);
        fx.int32("ActionSlot", &mut slot1, "handle", 7);
        fx.byte("ActionSlot", &mut slot1, "slot_flags", 1);
        let mut slot2 = fx.record("ActionSlot");
        fx.text("ActionSlot", &mut slot2, "name", "S2");
        fx.int16("ActionSlot", &mut slot2, "idtype", 1);
        fx.int32("ActionSlot", &mut slot2, "handle", 9);

        let mut layer = fx.record("ActionLayer");
        fx.text("ActionLayer", &mut layer, "name", "Base");
        fx.float("ActionLayer", &mut layer, "influence", 0.8);
        fx.byte("ActionLayer", &mut layer, "layer_flags", 3);
        fx.byte("ActionLayer", &mut layer, "layer_mix_mode", 1);
        fx.pointer("ActionLayer", &mut layer, "strip_array", strip_array_old);
        fx.int32("ActionLayer", &mut layer, "strip_array_num", 1);

        let mut strip = fx.record("ActionStrip");
        fx.byte("ActionStrip", &mut strip, "strip_type", 0);
        fx.int32("ActionStrip", &mut strip, "data_index", 0);
        fx.float("ActionStrip", &mut strip, "frame_start", 0.0);
        fx.float("ActionStrip", &mut strip, "frame_end", 10.0);
        fx.float("ActionStrip", &mut strip, "frame_offset", 0.25);

        let mut strip_data = fx.record("ActionStripKeyframeData");
        fx.pointer(
            "ActionStripKeyframeData",
            &mut strip_data,
            "channelbag_array",
            bag_array_old,
        );
        fx.int32(
            "ActionStripKeyframeData",
            &mut strip_data,
            "channelbag_array_num",
            1,
        );

        let mut bag = fx.record("ActionChannelBag");
        fx.int32("ActionChannelBag", &mut bag, "slot_handle", 7);
        fx.int32("ActionChannelBag", &mut bag, "group_array_num", 1);
        fx.pointer("ActionChannelBag", &mut bag, "group_array", group_array_old);
        fx.int32("ActionChannelBag", &mut bag, "fcurve_array_num", 1);
        fx.pointer(
            "ActionChannelBag",
            &mut bag,
            "fcurve_array",
            fcurve_array_old,
        );

        let mut group = fx.record("bActionGroup");
        fx.text("bActionGroup", &mut group, "name", "Group");
        fx.int32("bActionGroup", &mut group, "fcurve_range_start", 0);
        fx.int32("bActionGroup", &mut group, "fcurve_range_length", 1);

        let mut fcurve = fx.record("FCurve");
        fx.pointer("FCurve", &mut fcurve, "grp", group_old);
        fx.list(
            "FCurve",
            &mut fcurve,
            "modifiers",
            noise_old,
            cycles_modifier_old,
        );
        fx.pointer("FCurve", &mut fcurve, "bezt", bezt_old);
        fx.int32("FCurve", &mut fcurve, "totvert", 2);
        fx.int32("FCurve", &mut fcurve, "flag", 0x123);
        fx.int16("FCurve", &mut fcurve, "extend", 2);
        fx.int32("FCurve", &mut fcurve, "array_index", 1);
        fx.pointer("FCurve", &mut fcurve, "rna_path", path_old);

        let mut bezt1 = fx.record("BezTriple");
        fx.floats(
            "BezTriple",
            &mut bezt1,
            "vec",
            &[-1.0, -0.5, 0.0, 2.0, 3.0, 0.0, 3.5, 4.0, 0.0],
        );
        fx.byte("BezTriple", &mut bezt1, "ipo", 2);
        fx.byte("BezTriple", &mut bezt1, "h1", 1);
        fx.byte("BezTriple", &mut bezt1, "h2", 2);
        fx.byte("BezTriple", &mut bezt1, "easing", 3);
        fx.float("BezTriple", &mut bezt1, "back", 1.5);
        fx.float("BezTriple", &mut bezt1, "amplitude", 2.5);
        fx.float("BezTriple", &mut bezt1, "period", 4.5);
        let mut bezt2 = fx.record("BezTriple");
        fx.floats(
            "BezTriple",
            &mut bezt2,
            "vec",
            &[0.0, 0.0, 0.0, 5.0, 6.0, 0.0, 6.0, 7.0, 0.0],
        );
        fx.byte("BezTriple", &mut bezt2, "ipo", 3);
        fx.byte("BezTriple", &mut bezt2, "h1", 2);
        fx.byte("BezTriple", &mut bezt2, "h2", 1);
        fx.byte("BezTriple", &mut bezt2, "easing", 4);
        fx.float("BezTriple", &mut bezt2, "back", -0.25);
        fx.float("BezTriple", &mut bezt2, "amplitude", 0.5);
        fx.float("BezTriple", &mut bezt2, "period", 2.0);
        let mut bezt = bezt1;
        bezt.extend_from_slice(&bezt2);

        let mut noise = fx.record("FModifier");
        fx.int16("FModifier", &mut noise, "type", 5);
        let mut cycles_modifier = fx.record("FModifier");
        fx.pointer("FModifier", &mut noise, "next", cycles_modifier_old);
        fx.pointer("FModifier", &mut cycles_modifier, "prev", noise_old);
        fx.pointer("FModifier", &mut cycles_modifier, "data", cycles_data_old);
        fx.int16("FModifier", &mut cycles_modifier, "type", 4);
        fx.float("FModifier", &mut cycles_modifier, "influence", 1.0);
        let mut cycles_data = fx.record("FMod_Cycles");
        fx.int16("FMod_Cycles", &mut cycles_data, "before_mode", 2);
        fx.int16("FMod_Cycles", &mut cycles_data, "after_mode", 3);
        fx.int16("FMod_Cycles", &mut cycles_data, "before_cycles", 4);
        fx.int16("FMod_Cycles", &mut cycles_data, "after_cycles", 5);

        fx.id("AC", action_old, "bAction", action);
        fx.raw(slot_array_old, Fixture::pointers(&[slot1_old, slot2_old]));
        fx.data(slot1_old, "ActionSlot", 1, slot1);
        fx.data(slot2_old, "ActionSlot", 1, slot2);
        fx.raw(layer_array_old, Fixture::pointers(&[layer_old]));
        fx.data(layer_old, "ActionLayer", 1, layer);
        fx.raw(strip_array_old, Fixture::pointers(&[strip_old]));
        fx.data(strip_old, "ActionStrip", 1, strip);
        fx.raw(strip_data_array_old, Fixture::pointers(&[strip_data_old]));
        fx.data(strip_data_old, "ActionStripKeyframeData", 1, strip_data);
        fx.raw(bag_array_old, Fixture::pointers(&[bag_old]));
        fx.data(bag_old, "ActionChannelBag", 1, bag);
        fx.raw(group_array_old, Fixture::pointers(&[group_old]));
        fx.data(group_old, "bActionGroup", 1, group);
        fx.raw(fcurve_array_old, Fixture::pointers(&[fcurve_old]));
        fx.data(fcurve_old, "FCurve", 1, fcurve);
        fx.raw(path_old, b"location\0".to_vec());
        fx.data(bezt_old, "BezTriple", 2, bezt);
        fx.data(noise_old, "FModifier", 1, noise);
        fx.data(cycles_modifier_old, "FModifier", 1, cycles_modifier);
        fx.data(cycles_data_old, "FMod_Cycles", 1, cycles_data);

        let bytes = fx.bytes();
        let file = Blend::parse(&bytes).unwrap();
        let action = file.actions().next().expect("action");
        assert_eq!(action.name, "Action");
        assert_eq!(action.idroot, 1);
        assert_eq!(action.frame_start, 1.0);
        assert_eq!(action.frame_end, 20.0);
        assert_eq!(action.slots.len(), 2);
        assert_eq!(action.slots[0].name, "OBAnimated");
        assert_eq!(action.slots[0].identifier(), "OBAnimated");
        assert_eq!(action.slots[0].idtype, 1);
        assert_eq!(action.slots[0].handle, 7);
        assert_eq!(action.slots[0].flag, 1);
        assert_eq!(action.slot(9).unwrap().name, "S2");
        assert_eq!(action.slot_named("S2").unwrap().handle, 9);
        assert_eq!(action.layers.len(), 1);
        assert_eq!(action.layers[0].name, "Base");
        assert_eq!(action.layers[0].influence, 0.8);
        assert_eq!(action.layers[0].flags, 3);
        assert_eq!(action.layers[0].mix_mode, 1);
        assert_eq!(action.layers[0].strips.len(), 1);
        assert_eq!(action.layers[0].strips[0].data_index, 0);
        assert_eq!(action.layers[0].strips[0].frame_offset, 0.25);
        assert_eq!(action.channelbags().count(), 1);

        let channels: Vec<_> = action.slot_fcurves(7).collect();
        assert_eq!(channels.len(), 1);
        let sampled = file.action_for_slot(action.old, 7).unwrap();
        assert_eq!(sampled.slot_fcurves(7).collect::<Vec<_>>(), channels);
        let other = file.action_for_slot(action.old, 9).unwrap();
        assert_eq!(other.slot_fcurves(7).next(), None);
        assert!(action_has_path(file.get(action.old).unwrap(), |path| path == "location"));
        let curve = channels[0];
        assert_eq!(curve.rna_path, "location");
        assert_eq!(curve.path(), "location");
        assert_eq!(curve.array_index, 1);
        assert_eq!(curve.group, "Group");
        assert_eq!(curve.flag, 0x123);
        assert_eq!(curve.extend, 2);
        // Cycles only extends the curve on its own when nothing precedes it in the stack.
        assert_eq!(curve.cycles, None);
        assert_eq!(curve.modifiers.len(), 2);
        assert_eq!(
            curve.modifiers[1].data,
            ModifierData::Cycles(Cycles {
                before_mode: 2,
                after_mode: 3,
                before_cycles: 4,
                after_cycles: 5,
                influence: 1.0,
                ..Default::default()
            })
        );
        assert_eq!(curve.keys().len(), 2);
        let key = &curve.keyframes[0];
        assert_eq!(key.frame, 2.0);
        assert_eq!(key.value, 3.0);
        assert_eq!(key.co, [2.0, 3.0]);
        assert_eq!(key.handle_left, [-1.0, -0.5]);
        assert_eq!(key.handle_right, [3.5, 4.0]);
        assert_eq!(key.interpolation, 2);
        assert_eq!(key.handle_left_type, 1);
        assert_eq!(key.handle_right_type, 2);
        assert_eq!(key.easing, 3);
        assert_eq!(key.back, 1.5);
        assert_eq!(key.amplitude, 2.5);
        assert_eq!(key.period, 4.5);
        assert!(!key.sampled);
        let key2 = &curve.keyframes[1];
        assert_eq!(key2.frame, 5.0);
        assert_eq!(key2.value, 6.0);
        assert_eq!(key2.easing, 4);
        assert_eq!(key2.back, -0.25);
        assert_eq!(key2.amplitude, 0.5);
        assert_eq!(key2.period, 2.0);
        // The legacy curves list aliases the channel bag's curve.
        assert_eq!(action.all_fcurves().count(), 1);
        assert!(action.fcurves.is_empty());
    }
}
