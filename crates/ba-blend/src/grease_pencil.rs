//! Grease Pencil v3 uses a layer tree, a timeline per layer, and CurvesGeometry drawings.
use crate::Value;
use std::collections::HashSet;

pub const MAX_POINTS: usize = 4_000_000;
pub const MAX_RECORDS: usize = 65_536;
pub const LAYER: &str = "GreasePencilLayer";
pub const GROUP: &str = "GreasePencilLayerTreeGroup";
pub const DRAWING: &str = "GreasePencilDrawing";
pub const MASK: &str = "GreasePencilLayerMask";
pub const GEOMETRY: &str = "geometry.attribute_storage";
pub const LAYER_ATTRIBUTES: &str = "attribute_storage";

pub fn animated_visibility(data:Value<'_>)->HashSet<String> {
    let mut paths=HashSet::new();
    let Some(adt)=data.follow("adt") else {return paths;};
    let is_hide=|path:&str|(path.starts_with("layers[")||path.starts_with("layer_groups["))&&path.ends_with("].hide");
    let mut add=|action:Value<'_>,slot:i32| {
        let Some(a)=crate::rig::action(action) else {return;};
        let f:Box<dyn Iterator<Item=&crate::rig::FCurve>+'_>=if a.layers.is_empty() {
            Box::new(a.fcurves.iter())
        }else{Box::new(a.slot_fcurves(slot))};
        paths.extend(f.filter(|f|f.array_index==0&&is_hide(&f.rna_path)).map(|f|f.rna_path.clone()));
    };
    if let Some(action)=adt.follow("action") {add(action,adt.int("slot_handle") as i32);}
    if let Some(action)=adt.follow("tmpact") {add(action,adt.int("tmp_slot_handle") as i32);}
    let mut strips:Vec<_>=adt.list("nla_tracks").flat_map(|t|t.list("strips")).collect();
    let mut seen=HashSet::new();
    while let Some(strip)=strips.pop() {
        if !seen.insert(strip.old()) {continue;}
        if let Some(action)=strip.follow("act") {add(action,strip.int("action_slot_handle") as i32);}
        strips.extend(strip.list("strips"));
    }
    for driver in adt.list("drivers") {
        let path=driver.string("rna_path");
        if driver.int("array_index")==0 && is_hide(path) {paths.insert(path.into());}
    }
    paths
}

pub fn retain_layer(mut layer:Value<'_>,animated:&HashSet<String>)->bool {
    let mut visible=true;
    for _ in 0..MAX_RECORDS {
        visible&=layer.int("base.flag")&1==0;
        if !animated.is_empty() {
            let coll=if layer.ty()==LAYER {"layers"}else{"layer_groups"};
            if animated.contains(&format!("{coll}[{}].hide",serde_json::json!(layer.string("base.name")))) {return true;}
        }
        let Some(parent)=layer.follow("base.parent") else {return visible;};
        layer=parent;
    }
    false
}

pub fn nodes(root: Value<'_>) -> Vec<Value<'_>> {
    // Malformed files may point a group back to an ancestor or repeat a child.
    let mut seen = std::collections::HashSet::from([root.old()]);
    let mut result = Vec::new();
    let mut pending = vec![root.list("children")];
    while let Some(iter) = pending.last_mut() {
        let Some(node) = iter.next() else {
            pending.pop();
            continue;
        };
        if !seen.insert(node.old()) {
            continue;
        }
        if result.len() == MAX_RECORDS {
            break;
        }
        if matches!(node.ty(), GROUP | LAYER) {
            result.push(node);
        }
        if node.ty() == GROUP {
            pending.push(node.list("children"));
        }
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub number: i32,
    pub index: i32,
    pub flag: u32,
    pub kind: u8,
}

pub fn frames(layer: Value<'_>) -> impl Iterator<Item = Frame> {
    let storage = layer.field("frames_storage").unwrap_or(layer);
    storage
        .data("keys")
        .unwrap_or_default()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(storage.array("values"))
        .take((storage.int("size").max(0) as usize).min(MAX_RECORDS))
        .map(move |(n, f)| Frame {
            number: storage.header().endian.u32(*n) as i32,
            index: f.int("drawing_index") as i32,
            flag: f.int("flag") as u32,
            kind: f.int("type") as u8,
        })
}

/// Extend an authored cyclic NURBS knot vector by the wrapped knot spans.
pub fn extend_cyclic_knots(knots:&mut Vec<f32>,order:usize) {
    let last=*knots.last().unwrap();
    let base=knots[order-1];
    knots.reserve(order-1);
    for i in 1..order {knots.push(last+knots[order-1+i]-base);}
}

pub fn frame_at(layer: Value<'_>, number: i32) -> Option<Frame> {
    frames(layer)
        .take_while(|f| f.number <= number)
        .last()
        .filter(|f| f.index >= 0)
}

pub fn drawing_at(gp: Value<'_>, i: i32) -> Option<Value<'_>> {
    let i = usize::try_from(i).ok()?;
    if i >= (gp.int("drawing_array_size").max(0) as usize).min(MAX_RECORDS) {
        return None;
    }
    gp.get(gp.pointers("drawing_array").nth(i)?)
}

pub fn counts(drawing: Value<'_>) -> Option<(usize, usize)> {
    let count = |current, legacy| drawing.field(current).map_or_else(|| drawing.int(legacy), |v| v.int(""));
    let p = usize::try_from(count("geometry.point_size", "geometry.point_num")).ok()?;
    let c = usize::try_from(count("geometry.curve_size", "geometry.curve_num")).ok()?;
    (p <= MAX_POINTS && c <= MAX_RECORDS && c <= p).then_some((p, c))
}

pub fn offsets(drawing: Value<'_>) -> Option<Vec<usize>> {
    let (points, curves) = counts(drawing)?;
    if curves == 0 {
        return (points == 0).then(|| vec![0]);
    }
    let bytes = drawing
        .data("geometry.curve_offsets")?
        .get(..4 * (curves + 1))?;
    let out: Vec<_> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|x| drawing.header().endian.u32(*x) as usize)
        .collect();
    (out[0] == 0 && out[curves] == points && out.windows(2).all(|v| v[0] < v[1])).then_some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttrType(pub u16);

// Order is bke::AttrType, not the legacy CD_* order.
const TYPES: &[(&str, usize, usize)] = &[
    ("BOOLEAN", 1, 1),
    ("INT8", 1, 1),
    ("INT16_2D", 2, 2),
    ("INT", 4, 1),
    ("INT32_2D", 4, 2),
    ("FLOAT", 4, 1),
    ("FLOAT2", 4, 2),
    ("FLOAT_VECTOR", 4, 3),
    ("FLOAT4X4", 4, 16),
    ("BYTE_COLOR", 1, 4),
    ("FLOAT_COLOR", 4, 4),
    ("QUATERNION", 4, 4),
    ("STRING", 256, 1),
    ("FLOAT4", 4, 4),
];
impl AttrType {
    pub fn parse(name: &str) -> Option<Self> {
        TYPES
            .iter()
            .position(|(n, _, _)| *n == name)
            .map(|i| Self(i as u16))
    }
    pub fn name(self) -> &'static str {
        TYPES.get(self.0 as usize).map_or("UNKNOWN", |x| x.0)
    }
    pub fn components(self) -> usize {
        TYPES.get(self.0 as usize).map_or(0, |x| x.2)
    }
    pub fn size(self) -> Option<usize> {
        TYPES
            .get(self.0 as usize)
            .map(|(_, w, n)| w * n)
            .filter(|s| *s != 0)
    }
    pub fn floats(self) -> bool {
        matches!(self.0, 5..=8 | 10..=11 | 13)
    }
}

#[derive(Clone, Copy)]
pub struct Attribute<'a> {
    pub record: Value<'a>,
    pub name: &'a str,
    pub domain: u8,
    pub kind: AttrType,
}
impl<'a> Attribute<'a> {
    pub fn data(self) -> Option<Value<'a>> {
        self.record.follow("data")
    }
    pub fn single(self) -> bool {
        if self.record.ty() == "CustomDataLayer" { return false; }
        self.record.int("storage_type") == 1 || self.data().map_or_else(
            || self.raw_wrapper_field("AttributeArray", "is_single").is_some_and(|v| v.first() == Some(&1)),
            |d| d.int("is_single") != 0,
        )
    }
    pub fn bytes(self) -> Option<&'a [u8]> {
        if self.record.ty() == "CustomDataLayer" { return self.record.data("data"); }
        if let Some(value) = self.data() { return value.data("data"); }
        let ty = match self.record.int("storage_type") {
            0 => "AttributeArray",
            1 => "AttributeSingle",
            _ => return None,
        };
        let raw = self.raw_wrapper_field(ty, "data")?;
        let header = self.record.header();
        let pointer = match header.pointer_size {
            4 => u64::from(header.endian.u32(raw.get(..4)?.try_into().ok()?)),
            8 => header.endian.u64(raw.get(..8)?.try_into().ok()?),
            _ => return None,
        };
        Some(self.record.file().payload(self.record.block(pointer)?))
    }
    fn raw_wrapper_field(self, ty: &str, field: &str) -> Option<&'a [u8]> {
        let dna = self.record.file().dna();
        let member = dna.field(dna.find(ty)?, field)?;
        self.record.data("data")?.get(member.offset..)
    }
    pub fn element(self, index: usize) -> Option<&'a [u8]> {
        let width = self.kind.size()?;
        let i = if self.single() { 0 } else { index };
        let start = i.checked_mul(width)?;
        self.bytes()?.get(start..start.checked_add(width)?)
    }
    pub fn float<const N: usize>(self, index: usize) -> Option<[f32; N]> {
        let raw = self.element(index)?;
        let mut out = [0.0; N];
        if self.kind.components() != N || !self.kind.floats() {
            return None;
        }
        for (x, b) in out.iter_mut().zip(raw.as_chunks::<4>().0) {
            *x = f32::from_bits(self.record.header().endian.u32(*b));
        }
        Some(out)
    }
    pub fn color(self, index: usize) -> Option<[f32; 4]> {
        if self.kind.0 != 9 { return self.float(index); }
        let raw: [u8; 4] = self.element(index)?.try_into().ok()?;
        let [r, g, b, a] = raw.map(|x| f32::from(x) / 255.);
        let linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        Some([linear(r), linear(g), linear(b), a])
    }
    pub fn int(self, index: usize) -> Option<i32> {
        let raw = self.element(index)?;
        match self.kind.0 {
            0 => Some(i32::from(raw[0] != 0)),
            1 => Some(i32::from(raw[0] as i8)),
            3 => Some(self.record.header().endian.u32(raw.try_into().ok()?) as i32),
            _ => None,
        }
    }
}

pub fn attributes<'a>(owner: Value<'a>, path: &str) -> impl Iterator<Item = Attribute<'a>> {
    let storage = owner.field(path).unwrap_or(owner);
    let current = storage
        .array("dna_attributes")
        .take((storage.int("dna_attributes_num").max(0) as usize).min(MAX_RECORDS))
        .map(|record| Attribute {
            name: record.string("name"),
            domain: record.int("domain") as u8,
            kind: AttrType(record.int("data_type") as u16),
            record,
        });
    let legacy = (path == GEOMETRY && storage.field("dna_attributes_num").is_none())
        .then(|| [
            (0, owner.field("geometry.point_data")),
            (1, owner.field("geometry.curve_data_legacy").or_else(|| owner.field("geometry.curve_data"))),
        ]);
    current.chain(legacy.into_iter().flatten().flat_map(|(domain, layers)| {
        layers.into_iter().flat_map(move |layers| {
            layers.array("layers").take(layers.int("totlayer").clamp(0, MAX_RECORDS as i64) as usize)
                .filter_map(move |record| {
                    let kind = match record.int("type") {
                        50 => 0, 45 => 1, 11 => 3, 10 => 5, 49 => 6, 48 => 7,
                        17 => 9, 47 => 10, 24 => 13,
                        _ => return None,
                    };
                    Some(Attribute { name: record.string("name"), record, kind: AttrType(kind), domain })
                })
        })
    }))
}

pub fn attr<'a>(owner: Value<'a>, path: &str, name: &str) -> Option<Attribute<'a>> {
    attributes(owner, path).find(|a| a.name == name)
}

/// Deform vertices cover the complete point domain and use typed weight records.
pub fn deform_layer(drawing: Value<'_>) -> Result<Option<Value<'_>>, &'static str> {
    let Some(cd) = drawing.field("geometry.point_data") else { return Ok(None); };
    let Some(layer) = cd.array("layers").take(cd.int("totlayer").clamp(0, MAX_RECORDS as i64) as usize)
        .find(|layer| layer.int("type") == 2) else { return Ok(None); };
    let (count, _) = counts(drawing).ok_or("invalid Grease Pencil point domain")?;
    let mut vertices = layer.array("data");
    for _ in 0..count {
        let vertex = vertices.next().filter(|v| v.ty() == "MDeformVert").ok_or("invalid Grease Pencil deform vertex array")?;
        let count = usize::try_from(vertex.int("totweight")).map_err(|_| "invalid Grease Pencil deform weight count")?;
        if count > MAX_RECORDS || vertex.array("dw").take(count).filter(|w| w.ty() == "MDeformWeight").count() != count {
            return Err("invalid Grease Pencil deform weight array");
        }
    }
    Ok(Some(layer))
}

/// Neighbor weights from Blender's Gaussian blur on curves. The final
/// center weight normalizes relative-coordinate accumulation.
pub fn smooth_weights(
    iterations: usize,
    len: isize,
    index: isize,
    cyclic: bool,
    ends: bool,
    keep: bool,
) -> impl Iterator<Item = (usize, f64)> {
    let n = iterations as f64;
    let n_half = if keep {
        (n * n / 8.).floor() + n
    } else {
        (n * n / 4.).floor() + 2. * n + 12.
    };
    let mut w = if keep { 2. } else { 1. };
    let mut w2 = if keep {
        (2. * n * n / (n_half * 3.)).exp() / 3f64.sqrt()
    } else {
        0.
    };
    (0..=iterations)
        .rev()
        .flat_map(move |offset| {
            if offset == 0 {
                return [Some((index as usize, w - w2)), None];
            }
            let mut before = index - offset as isize;
            let mut after = index + offset as isize;
            let mut bw = w - w2;
            let mut aw = w - w2;
            if cyclic {
                before = before.rem_euclid(len);
                after = after.rem_euclid(len);
            } else {
                if !ends && before < 0 {
                    bw *= (-before) as f64 / index as f64;
                }
                if !ends && after >= len {
                    aw *= (after + 1 - len) as f64 / (len - 1 - index) as f64;
                }
                before = before.max(0);
                after = after.min(len - 1);
            }
            let offset = offset as f64;
            w *= (n_half + offset) / (n_half + 1. - offset);
            w2 *= (3. * n_half + offset) / (3. * n_half + 1. - offset);
            [Some((before as usize, bw)), Some((after as usize, aw))]
        })
        .flatten()
}
