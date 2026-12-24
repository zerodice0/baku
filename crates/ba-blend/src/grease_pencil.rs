//! Grease Pencil v3 uses a layer tree, a timeline per layer, and CurvesGeometry drawings.
use crate::Value;

pub const MAX_POINTS: usize = 4_000_000;
pub const MAX_RECORDS: usize = 65_536;
pub const LAYER: &str = "GreasePencilLayer";
pub const GROUP: &str = "GreasePencilLayerTreeGroup";
pub const DRAWING: &str = "GreasePencilDrawing";
pub const MASK: &str = "GreasePencilLayerMask";
pub const GEOMETRY: &str = "geometry.attribute_storage";
pub const LAYER_ATTRIBUTES: &str = "attribute_storage";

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
        .map(|(n, f)| Frame {
            number: i32::from_le_bytes(*n),
            index: f.int("drawing_index") as i32,
            flag: f.int("flag") as u32,
            kind: f.int("type") as u8,
        })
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
    let p = usize::try_from(drawing.int("geometry.point_size")).ok()?;
    let c = usize::try_from(drawing.int("geometry.curve_size")).ok()?;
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
        .map(|x| u32::from_le_bytes(*x) as usize)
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
    ("STRING", 0, 1),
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
        self.record.int("storage_type") == 1 || self.data().is_some_and(|d| d.int("is_single") != 0)
    }
    pub fn bytes(self) -> Option<&'a [u8]> {
        self.data()?.data("data")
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
            *x = f32::from_le_bytes(*b);
        }
        Some(out)
    }
    pub fn int(self, index: usize) -> Option<i32> {
        let raw = self.element(index)?;
        match self.kind.0 {
            0 => Some(i32::from(raw[0] != 0)),
            1 => Some(i32::from(raw[0] as i8)),
            3 => Some(i32::from_le_bytes(raw.try_into().ok()?)),
            _ => None,
        }
    }
}

pub fn attributes<'a>(owner: Value<'a>, path: &str) -> impl Iterator<Item = Attribute<'a>> {
    let storage = owner.field(path).unwrap_or(owner);
    storage
        .array("dna_attributes")
        .take((storage.int("dna_attributes_num").max(0) as usize).min(MAX_RECORDS))
        .map(|record| Attribute {
            name: record.string("name"),
            domain: record.int("domain") as u8,
            kind: AttrType(record.int("data_type") as u16),
            record,
        })
}

pub fn attr<'a>(owner: Value<'a>, path: &str, name: &str) -> Option<Attribute<'a>> {
    attributes(owner, path).find(|a| a.name == name)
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
