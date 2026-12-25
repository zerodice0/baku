use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, Value, unique_name};

#[path = "mask_batch.rs"]
mod batch;

const VECTOR: i64 = 2;
const HANDLES: &[(&str, i64)] = &[
    ("FREE", 0),
    ("AUTO", 1),
    ("VECTOR", 2),
    ("ALIGNED", 3),
    ("ALIGNED_DOUBLESIDE", 5),
];

impl NativeEngine {
    pub fn vse_mask_editor_assign(&mut self, space: Handle, mask: Handle) -> Result<()> {
        if !matches!(self.value(space)?.ty(), "SpaceImage" | "SpaceClip") || self.value(mask)?.ty() != "Mask" {
            return Err(ShimError::value("expected a mask editor and a Mask"));
        }
        self.edit(|e| e.ptr(space.key, "mask_info.mask", mask.old()))
    }

    pub fn vse_mask_start_spline(&mut self, mask: Handle, xy: [f32; 2]) -> Result<()> {
        let record = self.value(mask)?;
        let index = record.int("masklay_act").max(0) as usize;
        let active = record.list("masklayers").nth(index);
        let layer = if let Some(l) = active {
            if l.ptr("act_point") != 0 {
                return Err(ShimError::unsupported(format!("'location'={xy:?} cannot extend or split the active mask spline")));
            }
            self.handle(Key::data(mask.owner(), l.old()))?
        } else {
            self.vse_mask_child(mask, "MaskLayer")?
        };
        let spline = self.vse_mask_child(layer, "")?;
        self.edit(|e| {
            let s = e.value(spline.key)?;
            let p = Key::data(spline.owner(), s.ptr("points"));
            e.floats(p, "bezt.vec", &[xy[0], xy[1], 0., xy[0], xy[1], 0., xy[0], xy[1], 0.])?;
            e.floats(p, "bezt.weight", &[0.])?;
            for name in ["bezt.f1", "bezt.f2", "bezt.f3"] { e.int(p, name, 1)?; }
            e.ptr(layer.key, "act_spline", spline.old())?;
            e.ptr(layer.key, "act_point", p.old)
        })
    }

    pub fn vse_mask_new(&mut self, name: &str) -> Result<Handle> {
        let key = self.edit(|e| {
            let name = crate::dom::unique_name(
                e.file,
                Kind::Mask,
                if name.is_empty() { "Mask" } else { name },
            )?;
            let key = e.add_id(Kind::Mask, &name)?;
            e.int(key, "sfra", 1)?;
            e.int(key, "efra", 100)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn vse_mask_child(&mut self, owner: Handle, name: &str) -> Result<Handle> {
        self.writable(owner)?;
        let value = self.value(owner)?;
        let key = match value.ty() {
            "Mask" => {
                let len = value.list("masklayers").count();
                let name = unique_name(
                    if name.is_empty() { "MaskLayer" } else { name },
                    &value.list("masklayers").map(|l| l.string("name")).collect(),
                )?;
                self.edit(|e| {
                    let layer = e.add(owner.owner(), "MaskLayer", 1)?;
                    e.string(layer, "name", &name)?;
                    e.floats(layer, "alpha", &[1.])?;
                    for (path, n) in [("blend", 7), ("flag", 192), ("fill_solver", 1)] {
                        e.int(layer, path, n)?;
                    }
                    e.push(owner.key, "masklayers", layer)?;
                    e.int(owner.key, "masklay_tot", (len + 1) as i64)?;
                    Ok(layer)
                })?
            }
            "MaskLayer" => {
                if value.ptr("splines_shapes.first") != 0 {
                    return Err(ShimError::unsupported("changing animated mask topology"));
                }
                self.edit(|e| {
                    let spline = e.add(owner.owner(), "MaskSpline", 1)?;
                    let points = e.add(owner.owner(), "MaskSplinePoint", 1)?;
                    e.ptr(spline, "points", points.old())?;
                    e.int(spline, "tot_point", 1)?;
                    e.int(spline, "weight_interp", 2)?;
                    e.push(owner.key, "splines", spline)?;
                    Ok(spline)
                })?
            }
            _ => return Err(ShimError::value("expected Mask or MaskLayer")),
        };
        self.handle(key)
    }

    pub fn vse_mask_remove(&mut self, owner: Handle, item: Handle) -> Result<()> {
        self.writable(owner)?;
        self.writable(item)?;
        let doc = self.doc.clone();
        let value = owner.key.value(doc.blend())?;
        let child = item.key.value(doc.blend())?;
        let list = match (value.ty(), child.ty()) {
            ("Mask", "MaskLayer") => "masklayers",
            ("MaskLayer", "MaskSpline") => "splines",
            _ => return Err(ShimError::value("wrong mask collection item")),
        };
        if owner.owner() != item.owner() || !value.list(list).any(|s| s.old() == item.old()) {
            return Err(ShimError::value(
                "mask item does not belong to this collection",
            ));
        }
        if list == "splines" && value.ptr("splines_shapes.first") != 0 {
            return Err(ShimError::unsupported("changing animated mask topology"));
        }
        self.edit(|e| {
            e.unlink(owner.key, list, item.key)?;
            if list == "splines" {
                if value.ptr("act_spline") == item.old() {
                    e.ptr(owner.key, "act_spline", 0)?;
                    e.ptr(owner.key, "act_point", 0)?;
                }
                remove_spline(e, owner.owner(), child)?;
            } else {
                for spline in child.list("splines") {
                    remove_spline(e, owner.owner(), spline)?;
                }
                for shape in child.list("splines_shapes") {
                    let old = shape.ptr("data");
                    if old != 0 {
                        e.delete(Key::data(owner.owner(), old))?;
                    }
                    e.delete(Key::data(owner.owner(), shape.old()))?;
                }
                let count = value.list(list).count() as i64 - 1;
                e.int(owner.key, "masklay_tot", count)?;
                e.int(
                    owner.key,
                    "masklay_act",
                    value.int("masklay_act").min(count - 1),
                )?;
                e.delete(item.key)?;
            }
            Ok(())
        })
    }

    pub(in crate::dom) fn vse_mask_set_cyclic(&mut self, h: Handle, cyclic: bool) -> Result<()> {
        self.writable(h)?;
        let s = self.value(h)?;
        let flag = s.int("flag");
        let layout = PointLayout::new(s)?;
        let key = Key::data(h.owner(), s.ptr("points"));
        self.edit(|e| {
            e.int(h.key, "flag", if cyclic { flag | 2 } else { flag & !2 })?;
            layout.calculate_handles(e.bytes_mut(key)?, cyclic);
            Ok(())
        })
    }

    pub fn vse_mask_points_resize(
        &mut self,
        h: Handle,
        append: usize,
        remove: Option<usize>,
    ) -> Result<()> {
        self.writable(h)?;
        let doc = self.doc.clone();
        let s = h.key.value(doc.blend())?;
        if s.ty() != "MaskSpline" {
            return Err(ShimError::value("expected MaskSpline"));
        }
        let layer = doc
            .blend()
            .get(h.owner())
            .and_then(|m| {
                m.list("masklayers")
                    .find(|l| l.list("splines").any(|v| v.old() == h.old()))
            })
            .ok_or_else(|| ShimError::removed("mask spline layer"))?;
        if layer.ptr("splines_shapes.first") != 0 {
            return Err(ShimError::unsupported("changing animated mask topology"));
        }
        let count = s.int("tot_point").clamp(0, 4096) as usize;
        if append == 0 && remove.is_none() {
            return Ok(());
        }
        let len = count
            .saturating_add(append)
            .saturating_sub(usize::from(remove.is_some()));
        if !(1..=4096).contains(&len) || remove.is_some_and(|i| i >= count) {
            return Err(ShimError::range("mask spline point count or index"));
        }
        let old = s.ptr("points");
        let bytes = s
            .data("points")
            .ok_or_else(|| ShimError::missing("mask points"))?;
        let layout = PointLayout::new(s)?;
        if bytes.len() != count * layout.stride {
            return Err(ShimError::value("invalid mask points"));
        }
        self.edit(|e| {
            let k = e.add(h.owner(), "MaskSplinePoint", len)?;
            let data = e.bytes_mut(k)?;
            if let Some(i) = remove {
                let start = i * layout.stride;
                data[..start].copy_from_slice(&bytes[..start]);
                data[start..].copy_from_slice(&bytes[start + layout.stride..]);
            } else {
                data[..bytes.len()].copy_from_slice(bytes);
                for new in data[bytes.len()..].chunks_exact_mut(layout.stride) {
                    new[layout.h1] = 3;
                    new[layout.h2] = 3;
                }
            }
            layout.calculate_handles(data, s.int("flag") & 2 != 0);
            if let Some(uw) = remove
                .and_then(|i| s.array("points").nth(i))
                .map(|p| p.ptr("uw"))
                .filter(|&old| old != 0)
            {
                e.delete(Key::data(h.owner(), uw))?;
            }
            if layer.ptr("act_point") != 0 {
                e.ptr(Key::data(h.owner(), layer.old()), "act_point", 0)?;
            }
            e.ptr(h.key, "points", k.old())?;
            e.int(h.key, "tot_point", len as i64)?;
            e.delete(Key::data(h.owner(), old))
        })
    }

    pub fn vse_mask_point_get(
        &self,
        h: Handle,
        index: usize,
        property: &str,
    ) -> Result<serde_json::Value> {
        let s = self.value(h)?;
        let p = s
            .array("points")
            .nth(index.min(4096))
            .filter(|_| index < 4096)
            .ok_or_else(|| ShimError::range("mask point index"))?;
        let xyz = p.floats::<9>("bezt.vec");
        Ok(match property {
            "handle_left" => serde_json::json!(&xyz[0..2]),
            "co" => serde_json::json!(&xyz[3..5]),
            "handle_right" => serde_json::json!(&xyz[6..8]),
            "weight" => serde_json::json!(p.float("bezt.weight")),
            "handle_type" | "handle_left_type" | "handle_right_type" => {
                let h = p.int(if property == "handle_right_type" {
                    "bezt.h2"
                } else {
                    "bezt.h1"
                });
                serde_json::json!(HANDLES.iter().find(|x| x.1 == h).map_or("FREE", |x| x.0))
            }
            _ => return Err(ShimError::missing("unknown mask point property")),
        })
    }

    pub fn vse_mask_point_set(
        &mut self,
        h: Handle,
        index: usize,
        property: &str,
        value: &serde_json::Value,
    ) -> Result<()> {
        self.writable(h)?;
        let s = self.value(h)?;
        let count = s.int("tot_point").clamp(0, 4096) as usize;
        if s.ty() != "MaskSpline" || index >= count {
            return Err(ShimError::range("mask point index"));
        }
        let layout = PointLayout::new(s)?;
        let key = Key::data(h.owner(), s.ptr("points"));
        let cyclic = s.int("flag") & 2 != 0;
        let number = |v: &serde_json::Value| {
            v.as_f64()
                .map(|x| x as f32)
                .filter(|x| x.is_finite())
                .ok_or_else(|| ShimError::value("expected finite mask coordinate"))
        };
        self.edit(|e| {
            let data = e.bytes_mut(key)?;
            if data.len() != count * layout.stride {
                return Err(ShimError::value("invalid mask point storage"));
            }
            let dst = &mut data[index * layout.stride..][..layout.stride];
            match property {
                "co" | "handle_left" | "handle_right" => {
                    let xy = value
                        .as_array()
                        .filter(|a| a.len() == 2)
                        .ok_or_else(|| ShimError::value("expected two mask point coordinates"))?;
                    let [x, y] = [number(&xy[0])?, number(&xy[1])?];
                    let off = match property {
                        "co" => 12,
                        "handle_left" => 0,
                        _ => 24,
                    };
                    let at = layout.vector + off;
                    if property == "co" {
                        let d = [x - read(dst, at), y - read(dst, at + 4)];
                        for i in [layout.vector, layout.vector + 24] {
                            let a = read(dst, i) + d[0];
                            let b = read(dst, i + 4) + d[1];
                            write(dst, i, a);
                            write(dst, i + 4, b);
                        }
                    }
                    write(dst, at, x);
                    write(dst, at + 4, y);
                }
                "weight" => write(dst, layout.weight, number(value)?.clamp(0., 1.)),
                "handle_type" | "handle_left_type" | "handle_right_type" => {
                    let ty = HANDLES
                        .iter()
                        .find(|x| Some(x.0) == value.as_str())
                        .ok_or_else(|| ShimError::value("unknown mask handle type"))?
                        .1 as u8;
                    if property != "handle_right_type" {
                        dst[layout.h1] = ty;
                    }
                    if property != "handle_left_type" {
                        dst[layout.h2] = ty;
                    }
                }
                _ => return Err(ShimError::missing("unknown mask point property")),
            }
            layout.calculate_handles(data, cyclic);
            Ok(())
        })
    }
}

fn remove_spline(e: &mut Edit<'_>, owner: u64, s: Value<'_>) -> Result<()> {
    for p in s
        .array("points")
        .take(s.int("tot_point").clamp(0, 4096) as usize)
    {
        if p.ptr("uw") != 0 {
            e.delete(Key::data(owner, p.ptr("uw")))?;
        }
    }
    if s.ptr("points") != 0 {
        e.delete(Key::data(owner, s.ptr("points")))?;
    }
    e.delete(Key::data(owner, s.old()))
}

struct PointLayout {
    stride: usize,
    vector: usize,
    weight: usize,
    h1: usize,
    h2: usize,
    selection: [usize; 3],
}
impl PointLayout {
    fn new(s: Value<'_>) -> Result<Self> {
        let d = s.file().dna();
        let schema = |ty| d.find(ty).ok_or_else(|| ShimError::missing(ty));
        let p = schema("MaskSplinePoint")?;
        let b = schema("BezTriple")?;
        let offset = |schema, field| {
            d.field(schema, field)
                .ok_or_else(|| ShimError::missing(field))
                .map(|f| f.offset)
        };
        let base = offset(p, "bezt")?;
        Ok(Self {
            stride: d.structure(p).unwrap().size,
            vector: base + offset(b, "vec")?,
            weight: base + offset(b, "weight")?,
            h1: base + offset(b, "h1")?,
            h2: base + offset(b, "h2")?,
            selection: [base+offset(b,"f1")?,base+offset(b,"f2")?,base+offset(b,"f3")?],
        })
    }
    fn calculate_handles(&self, data: &mut [u8], cyclic: bool) {
        let n = data.len() / self.stride;
        let co = |d: &[u8], i| {
            let off = i * self.stride + self.vector + 12;
            [read(d, off), read(d, off + 4)]
        };
        for i in 0..n {
            let offs = i * self.stride;
            let p = co(data, i);
            let left = co(
                data,
                if i > 0 || cyclic {
                    (i + n - 1) % n
                } else {
                    (i + 1).min(n - 1)
                },
            );
            let right = co(
                data,
                if i + 1 < n || cyclic {
                    (i + 1) % n
                } else {
                    i.saturating_sub(1)
                },
            );
            let sub = |a: [f32; 2], b: [f32; 2]| [a[0] - b[0], a[1] - b[1]];
            let mut a = sub(p, left);
            let mut b = sub(right, p);
            if !cyclic && i == 0 {
                a = b;
            }
            if !cyclic && i + 1 == n {
                b = a;
            }
            let [h1, h2] = [data[offs + self.h1] as i64, data[offs + self.h2] as i64];
            let mut auto = [0.; 2];
            let mut spans = [0.; 2];
            if h1 == 1 || h2 == 1 {
                let nonzero = |x: f32| if x == 0. { 1. } else { x };
                let la = nonzero(a[0].hypot(a[1]));
                let lb = nonzero(b[0].hypot(b[1]));
                auto = [a[0] / la + b[0] / lb, a[1] / la + b[1] / lb];
                let length = auto[0].hypot(auto[1]) * 2.5614;
                if length > 0. {
                    let la = la.min(5. * lb);
                    let lb = lb.min(5. * la);
                    spans = [-la / length, lb / length];
                }
            }
            for (ty, off, d, f, af) in [
                (h1, 0, a, -1. / 3., spans[0]),
                (h2, 24, b, 1. / 3., spans[1]),
            ] {
                let (dir, factor) = match ty {
                    VECTOR => (d, f),
                    1 => (auto, af),
                    _ => continue,
                };
                write(data, offs + self.vector + off, p[0] + dir[0] * factor);
                write(data, offs + self.vector + off + 4, p[1] + dir[1] * factor);
            }
        }
    }
}
fn read(bytes: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn write(bytes: &mut [u8], offset: usize, value: f32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
