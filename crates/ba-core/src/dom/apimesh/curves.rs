use super::*;
use crate::dom::authoring::write_array_elem_uint;
use ba_blend::{Endian, Value};
use glam::Quat;

const MAX_POINTS: usize = 8_000_000;
const MAX_EVAL_POINTS: usize = 16_000_000;
const STORAGE: &str = "geometry.attribute_storage.dna_attributes";
const STORAGE_LEN: &str = "geometry.attribute_storage.dna_attributes_num";

fn stride(ty: i64) -> Option<usize> {
    Some(match ty {
        0 | 1 => 1,
        2 | 3 | 5 | 9 => 4,
        4 | 6 => 8,
        7 => 12,
        10 | 11 | 13 => 16,
        12 => 64,
        _ => return None,
    })
}
#[derive(Clone, Copy)]
struct Layer<'a> {
    record: Value<'a>,
    array: Value<'a>,
    ty: i64,
    domain: i64,
    width: usize,
    single: bool,
    bytes: &'a [u8],
}
impl<'a> Layer<'a> {
    fn load(record: Value<'a>, points: usize, curves: usize) -> Result<Self> {
        let ty = record.int("data_type");
        let domain = record.int("domain");
        let count = match domain {
            0 => points,
            4 => curves,
            _ => return Err(ShimError::invalid("invalid hair attribute domain")),
        };
        let width = stride(ty).ok_or_else(|| {
            ShimError::unsupported(format!(
                "hair attribute {} has unsupported type {ty}",
                record.string("name")
            ))
        })?;
        let array = record
            .follow("data")
            .ok_or_else(|| ShimError::invalid("missing hair attribute storage"))?;
        let single = record.int("storage_type") == 1 || array.int("is_single") != 0;
        if !single && array.int("size") != count as i64 {
            return Err(ShimError::invalid("hair attribute has inconsistent size"));
        }
        let size = width
            * if single {
                usize::from(count != 0)
            } else {
                count
            };
        let bytes = array
            .data("data")
            .unwrap_or_default()
            .get(..size)
            .ok_or_else(|| ShimError::invalid("short hair attribute storage"))?;
        Ok(Self {
            record,
            array,
            ty,
            domain,
            width,
            single,
            bytes,
        })
    }
    fn raw(self, index: usize) -> Option<&'a [u8]> {
        let i = if self.single { 0 } else { index };
        self.bytes.get(i * self.width..(i + 1) * self.width)
    }
    fn float(self, index: usize) -> Option<f32> {
        Some(
            self.record
                .header()
                .endian
                .f32(self.raw(index)?.get(..4)?.try_into().ok()?),
        )
    }
    fn int(self, index: usize) -> Option<usize> {
        let raw = self.raw(index)?;
        match self.width {
            1 => Some(raw[0].into()),
            4 => Some(self.record.header().endian.u32(raw.try_into().ok()?) as usize),
            _ => None,
        }
    }
    fn vector(self, index: usize) -> Option<Vec3> {
        let raw = self.raw(index)?;
        if raw.len() != 12 {
            return None;
        }
        Some(Vec3::from_array(std::array::from_fn(|i| {
            self.record
                .header()
                .endian
                .f32(raw[4 * i..4 * i + 4].try_into().unwrap())
        })))
    }
}

fn indices(n: usize, selection: Option<&[usize]>) -> Result<Vec<usize>> {
    let Some(selection) = selection else {
        return Ok((0..n).collect());
    };
    if selection.windows(2).any(|r| r[0] >= r[1]) || selection.last().is_some_and(|&s| s >= n) {
        return Err(ShimError::value(
            "curve indices must be sorted, unique and in range",
        ));
    }
    Ok(selection.to_vec())
}

fn tangents(points: &[Vec3], cyclic: bool) -> Vec<Vec3> {
    let n = points.len();
    let delta = |a: Vec3, b: Vec3| {
        let d = b - a;
        let l = d.length();
        (l >= 1e-9).then(|| d / l)
    };
    let Some((first, mut previous)) = points
        .windows(2)
        .enumerate()
        .find_map(|(i, v)| delta(v[0], v[1]).map(|d| (i, d)))
    else {
        return vec![Vec3::Z; n];
    };
    let mut out = vec![previous; n];
    let mut equal = false;
    let mut bisect = |a, b| {
        let old_equal = equal;
        let Some(next) = delta(a, b) else {
            equal = true;
            return previous;
        };
        equal = false;
        let prev = std::mem::replace(&mut previous, next);
        if old_equal {
            return next;
        }
        let tangent = prev + next;
        let norm = tangent.length();
        if norm < 2e-7 {
            next
        } else if norm < 0.6627619 {
            next.cross(prev).cross(next - prev).normalize_or_zero()
        } else {
            tangent / norm
        }
    };
    for i in first + 1..n - 1 {
        out[i] = bisect(points[i], points[i + 1]);
    }
    if cyclic {
        out[n - 1] = bisect(points[n - 1], points[0]);
        out[0] = bisect(points[0], points[1]);
    } else {
        out[n - 1] = delta(points[n - 2], points[n - 1]).unwrap_or(previous);
    }
    out
}
fn z_normal(t: Vec3) -> Vec3 {
    if t.x.abs() + t.y.abs() < 1e-4 {
        Vec3::X
    } else {
        Vec3::new(t.y, -t.x, 0.).normalize_or_zero()
    }
}
fn move_normal(n: Vec3, a: Vec3, b: Vec3) -> Vec3 {
    let cross = a.cross(b);
    cross.try_normalize().map_or(n, |axis| {
        (Quat::from_axis_angle(axis, cross.length().atan2(a.dot(b))) * n).normalize_or_zero()
    })
}
fn basis(t: f32) -> [f32; 4] {
    let s = 1. - t;
    [
        -t * s * s,
        2. + t * t * (3. * t - 5.),
        2. + s * s * (3. * s - 5.),
        -s * t * t,
    ]
    .map(|x| x * 0.5)
}
fn cubic<T>(a: T, b: T, c: T, d: T, t: f32) -> T
where
    T: Copy + std::ops::Add<Output = T> + std::ops::Mul<f32, Output = T>,
{
    let [w, x, y, z] = basis(t);
    a * w + b * x + c * y + d * z
}

impl NativeEngine {
    pub fn api_spline_valid(&self, h: Handle, direction: usize) -> Result<Option<String>> {
        if direction > 1 {
            return Err(ShimError::range("invalid spline direction"));
        }
        let n = self.value(h)?;
        let (count, order, flag) = if direction == 0 {
            ("pntsu", "orderu", "flagu")
        } else {
            ("pntsv", "orderv", "flagv")
        };
        let (p, o, f) = (n.int(count), n.int(order), n.int(flag));
        if p <= 1 {
            return Ok((direction == 0).then(|| "At least two points required".into()));
        }
        if n.int("type") != 4 {
            return Ok(None);
        }
        if p < o {
            return Ok(Some("Must have more control points than Order".into()));
        }
        let need = if f & 4 == 0 {
            0
        } else if f & 1 != 0 && o > 1 {
            (o - 1 - p % (o - 1)) % (o - 1)
        } else if f & 2 == 0 && p <= o {
            o + 1 - p
        } else {
            0
        };
        Ok((need != 0).then(|| {
            if n.int("pntsv") > 1 {
                format!(
                    "{need} more {} row(s) needed for Bézier",
                    if direction == 0 { "U" } else { "V" }
                )
            } else {
                format!("{need} more point(s) needed for Bézier")
            }
        }))
    }
    pub fn api_curves_colors(
        &self,
        h: Handle,
    ) -> Result<Vec<(String, &'static str, &'static str, usize)>> {
        let cv = self.value(h)?;
        if cv.ty() != "Curves" {
            return Err(ShimError::value("expected Curves"));
        }
        Ok(cv
            .array(STORAGE)
            .take(cv.int(STORAGE_LEN).max(0) as usize)
            .enumerate()
            .filter_map(|(i, attr)| {
                let ty = match attr.int("data_type") {
                    9 => "BYTE_COLOR",
                    10 => "FLOAT_COLOR",
                    _ => return None,
                };
                let domain = match attr.int("domain") {
                    0 => "POINT",
                    4 => "CURVE",
                    _ => return None,
                };
                Some((attr.string("name").to_owned(), ty, domain, i))
            })
            .collect())
    }
    pub fn api_curves_color_new(
        &mut self,
        h: Handle,
        name: &str,
        ty: &str,
        domain: &str,
    ) -> Result<String> {
        if name.is_empty() || name.contains('\0') {
            return Err(ShimError::value("expected a name"));
        }
        let (count, domain) = match domain {
            "POINT" => (self.curves_point_count(h)?, 0),
            "CURVE" => (self.curves_curve_count(h)?, 4),
            _ => return Err(ShimError::value("expected POINT or CURVE")),
        };
        if count > MAX_POINTS {
            return Err(ShimError::range("too many hair points"));
        }
        let ty = match ty {
            "BYTE_COLOR" => 9,
            "FLOAT_COLOR" => 10,
            _ => return Err(ShimError::value("expected a color attribute type")),
        };
        let cv = self.value(h)?;
        let names = cv
            .array(STORAGE)
            .take(cv.int(STORAGE_LEN).max(0) as usize)
            .map(|a| a.string("name"))
            .collect();
        let name = &name[..name.floor_char_boundary(name.len().min(63))];
        let name = super::super::ids::view_layers::unique_name(&names, name);
        let raw = if ty == 9 {
            vec![255; count * 4]
        } else {
            let one = match cv.header().endian {
                Endian::Little => 1f32.to_le_bytes(),
                Endian::Big => 1f32.to_be_bytes(),
            };
            one.repeat(count * 4)
        };
        self.curves_attribute_write(h, &name, ty, domain, count, raw)?;
        Ok(name.into_owned())
    }
    pub fn curves_has_active_attribute(&self,h:Handle)->Result<bool> {
        let cv=self.value(h)?;
        let index=cv.int("geometry.attributes_active_index");
        Ok(index>=0 && index<cv.int(STORAGE_LEN))
    }

    pub fn curves_fill_active_attribute(
        &mut self,h:Handle,point_selection:&[u8],curve_selection:&[u8],args:&serde_json::Map<String,serde_json::Value>,
    )->Result<bool> {
        let cv=self.value(h)?;
        let index=usize::try_from(cv.int("geometry.attributes_active_index")).ok();
        let Some(attr)=index.filter(|&i|i<cv.int(STORAGE_LEN).max(0) as usize).and_then(|i|cv.array(STORAGE).nth(i))
            else {return Ok(false)};
        let name=attr.string("name");
        if name.starts_with('.') || matches!(name,"curve_type"|"resolution"|"handle_type_left"|"handle_type_right"|"nurbs_order"|"knots_mode") {
            return Err(ShimError::unsupported(format!("active attribute {name:?} has geometry-specific value constraints")));
        }
        let points=self.curves_point_count(h)?;
        let curves=self.curves_curve_count(h)?;
        let layer=Layer::load(attr,points,curves)?;
        let (n,selected)=if layer.domain==4 {(curves,curve_selection)}else{(points,point_selection)};
        if selected.len()!=n {return Err(ShimError::invalid("active attribute selection has wrong domain"));}
        let endian=cv.header().endian;
        let (field,width,integers)=match layer.ty {
            0=>("value_bool",1,false),
            1|3=>("value_int",1,true),
            2|4=>("value_int_vector_2d",2,true),
            5=>("value_float",1,false),
            6=>("value_float_vector_2d",2,false),
            7=>("value_float_vector_3d",3,false),
            9|10=>("value_color",4,false),
            13=>("value_float_vector_4d",4,false),
            ty=>return Err(ShimError::unsupported(format!("active attribute {name:?} has unsupported type {ty}"))),
        };
        let value=if let Some(value)=args.get(field) {
            if width==1 {vec![value.clone()]} else {
                value.as_array().filter(|a|a.len()==width).ok_or_else(||ShimError::value(format!("{field} needs {width} values")))?.clone()
            }
        } else {vec![if layer.ty==0 {serde_json::json!(false)}else{serde_json::json!(0)};width]};
        let mut bytes=Vec::with_capacity(layer.width);
        for (i,x) in value.iter().enumerate() {
            if layer.ty==0 {
                bytes.push(u8::from(x.as_bool().ok_or_else(||ShimError::value("value_bool needs a boolean"))?));
            } else if integers {
                let x=x.as_i64().and_then(|n|i32::try_from(n).ok()).ok_or_else(||ShimError::value(format!("{field} needs a signed 32-bit integer")))?;
                if layer.ty==1 {bytes.push(x.clamp(-128,127) as i8 as u8);}
                else if layer.ty==2 {
                    let x=x.clamp(i16::MIN.into(),i16::MAX.into()) as i16;
                    bytes.extend_from_slice(&match endian{Endian::Little=>x.to_le_bytes(),Endian::Big=>x.to_be_bytes()});
                } else {bytes.extend_from_slice(&match endian{Endian::Little=>x.to_le_bytes(),Endian::Big=>x.to_be_bytes()});}
            } else {
                let x=x.as_f64().map(|n|n as f32).filter(|n|n.is_finite()).ok_or_else(||ShimError::value(format!("{field} needs a finite float")))?;
                if layer.ty==9 {
                    let x=x.clamp(0.,1.);
                    let srgb=if i==3 {x} else if x<0.0031308 {12.92*x} else {1.055*x.powf(1./2.4)-0.055};
                    bytes.push((srgb*255.).round() as u8);
                } else {bytes.extend_from_slice(&match endian{Endian::Little=>x.to_le_bytes(),Endian::Big=>x.to_be_bytes()});}
            }
        }
        let mut raw=Vec::with_capacity(n*layer.width);
        for (i,&on) in selected.iter().enumerate() {
            raw.extend_from_slice(if on!=0 {&bytes} else {layer.raw(i).ok_or_else(||ShimError::invalid("missing active attribute element"))?});
        }
        let (name,ty,domain)=(name.to_owned(),layer.ty as u64,layer.domain as u64);
        if selected.iter().any(|&on|on!=0) {self.curves_attribute_write(h,&name,ty,domain,n,raw)?;}
        Ok(true)
    }

    pub fn curves_set_surface(&mut self,h:Handle,surface:Handle,uv_map:&str)->Result<()> {
        self.writable(h)?;
        let object=self.value(surface)?;
        if object.ty()!="Object" || object.int("type")!=1 {
            return Err(ShimError::value("a Curves surface must be a mesh object"));
        }
        let cv=self.value(h)?;
        if cv.ty()!="Curves" {return Err(ShimError::value("expected Curves data"));}
        let old_uv=cv.ptr("surface_uv_map");
        let uv_changed=cv.string("surface_uv_map")!=uv_map;
        self.edit(|e|{
            e.ptr(h.key,"surface",surface.old())?;
            if uv_changed {
                let new=if uv_map.is_empty() {0}else{
                    let mut bytes=uv_map.as_bytes().to_vec();
                    bytes.push(0);
                    e.raw(h.old(),&bytes)?.old
                };
                e.ptr(h.key,"surface_uv_map",new)?;
                if old_uv!=0 {e.delete(Key::data(h.owner(),old_uv))?;}
            }
            Ok(())
        })
    }

    pub fn api_curves_color_active(&mut self, h: Handle, set: Option<i64>) -> Result<i64> {
        const FIELD: &str = "geometry.attributes_active_index";
        let cv = self.value(h)?;
        if let Some(i) = set {
            self.writable(h)?;
            let i = i.clamp(-1, cv.int(STORAGE_LEN).max(0));
            self.edit(|e| e.int(h.key, FIELD, i))?;
            Ok(i)
        } else {
            Ok(cv.int(FIELD))
        }
    }
    pub fn api_curves_color_remove(&mut self, h: Handle, name: &str) -> Result<()> {
        self.curves_remove_attribute(h,name,true)
    }

    pub fn curves_remove_attribute(&mut self,h:Handle,name:&str,color_only:bool)->Result<()> {
        self.writable(h)?;
        let cv = self.value(h)?;
        let count = cv.int(STORAGE_LEN).max(0) as usize;
        let old = Key::data(h.owner(), cv.ptr(STORAGE));
        let (index, row) = cv
            .array(STORAGE)
            .take(count)
            .enumerate()
            .find(|(_,row)|row.string("name")==name && (!color_only || matches!(row.int("data_type"),9|10)))
            .ok_or_else(||ShimError::value("attribute does not belong to these curves"))?;
        let array = row.ptr("data");
        let data = row.follow("data").map_or(0, |a| a.ptr("data"));
        let name = row.ptr("name");
        self.edit(|e| {
            let bytes = e.bytes(old)?;
            let width = e
                .file
                .dna()
                .find("Attribute")
                .and_then(|i| e.file.dna().structure(i))
                .ok_or_else(|| ShimError::missing("Attribute"))?
                .size;
            let after = bytes
                .get((index + 1) * width..count * width)
                .ok_or_else(|| ShimError::invalid("truncated attributes"))?;
            let mut kept = Vec::with_capacity((count - 1) * width);
            kept.extend_from_slice(&bytes[..index * width]);
            kept.extend_from_slice(after);
            let replacement = if kept.is_empty() {
                0
            } else {
                let key = e.add(h.owner(), "Attribute", count - 1)?;
                e.bytes_mut(key)?.copy_from_slice(&kept);
                key.old
            };
            e.ptr(h.key, STORAGE, replacement)?;
            e.int(h.key, STORAGE_LEN, (count - 1) as i64)?;
            e.delete(old)?;
            for old in [array, data, name].into_iter().filter(|&old| old != 0) {
                e.delete(Key::data(h.owner(), old))?;
            }
            Ok(())
        })
    }
    pub fn api_curves_color(
        &mut self,
        h: Handle,
        name: &str,
        index: usize,
        srgb: bool,
        set: Option<[f32; 4]>,
    ) -> Result<[f32; 4]> {
        let cv = self.value(h)?;
        let points = self.curves_point_count(h)?;
        let curves = self.curves_curve_count(h)?;
        if points > MAX_POINTS || curves > MAX_POINTS {
            return Err(ShimError::range("too many hair points"));
        }
        let record = cv
            .array(STORAGE)
            .take(cv.int(STORAGE_LEN).max(0) as usize)
            .find(|row| row.string("name") == name && matches!(row.int("data_type"), 9 | 10))
            .ok_or_else(|| ShimError::missing(name))?;
        let layer = Layer::load(record, points, curves)?;
        let count = if layer.domain == 0 { points } else { curves };
        if index >= count {
            return Err(ShimError::range("color attribute index"));
        }
        let bytes = layer
            .raw(index)
            .ok_or_else(|| ShimError::invalid("truncated color attribute"))?;
        let endian = cv.header().endian;
        let byte = layer.ty == 9;
        let convert = |x: f32, to_srgb: bool| {
            if to_srgb {
                if x < 0.0031308 {
                    x * 12.92
                } else {
                    1.055 * x.powf(1. / 2.4) - 0.055
                }
            } else if x < 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        if let Some(mut v) = set {
            self.writable(h)?;
            if v.iter().any(|x| !x.is_finite()) {
                return Err(ShimError::value("non-finite color"));
            }
            if srgb != byte {
                for x in &mut v[..3] {
                    *x = convert(*x, byte);
                }
            }
            let mut new = [0u8; 16];
            if byte {
                for (dst, x) in new.iter_mut().zip(v) {
                    *dst = (255. * x.clamp(0., 1.)).round() as u8;
                }
            } else {
                for (dst, x) in new.chunks_exact_mut(4).zip(v) {
                    dst.copy_from_slice(&match endian {
                        Endian::Little => x.to_le_bytes(),
                        Endian::Big => x.to_be_bytes(),
                    });
                }
            }
            let width = layer.width;
            if layer.single {
                let mut raw = layer.bytes.repeat(count);
                raw[index * width..(index + 1) * width].copy_from_slice(&new[..width]);
                let (ty, domain) = (layer.ty as u64, layer.domain as u64);
                self.curves_attribute_write(h, name, ty, domain, count, raw)?;
            } else {
                let key = Key::data(h.owner(), layer.array.ptr("data"));
                self.edit(|e| {
                    e.bytes_mut(key)?[index * width..(index + 1) * width]
                        .copy_from_slice(&new[..width]);
                    Ok(())
                })?;
            }
            return Ok(v);
        }
        let mut v = std::array::from_fn(|i| {
            if byte {
                bytes[i] as f32 / 255.
            } else {
                endian.f32(bytes[4 * i..4 * i + 4].try_into().unwrap())
            }
        });
        if srgb != byte {
            for x in &mut v[..3] {
                *x = convert(*x, srgb);
            }
        }
        Ok(v)
    }

    pub fn api_curves_offsets(&self, h: Handle) -> Result<Vec<usize>> {
        let cv = self.value(h)?;
        let n = self.curves_curve_count(h)?;
        let p = self.curves_point_count(h)?;
        if n > MAX_POINTS || p > MAX_POINTS || n > p {
            return Err(ShimError::range("too many hair points"));
        }
        if n == 0 {
            return Ok(vec![0]);
        }
        let data = cv
            .data("geometry.curve_offsets")
            .and_then(|d| d.get(..(n + 1) * 4))
            .ok_or_else(|| ShimError::invalid("missing hair curve offsets"))?;
        let endian = cv.header().endian;
        let offsets: Vec<_> = data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| endian.u32(b) as usize)
            .collect();
        if offsets[0] != 0 || offsets[n] != p || offsets.windows(2).any(|w| w[0] >= w[1]) {
            return Err(ShimError::invalid("invalid hair curve offsets"));
        }
        Ok(offsets)
    }

    pub fn api_curves_edit(
        &mut self,
        h: Handle,
        op: &str,
        values: &[usize],
        selection: Option<&[usize]>,
    ) -> Result<()> {
        self.writable(h)?;
        let offsets = self.api_curves_offsets(h)?;
        let n = offsets.len() - 1;
        let length = |i| offsets[i + 1] - offsets[i];
        let mut mapping: Vec<_> = (0..n).map(|i| (Some(i), length(i))).collect();
        let selection = if matches!(op, "resize" | "remove") {
            indices(n, selection)?
        } else {
            Vec::new()
        };
        match op {
            "add" => mapping.extend(values.iter().copied().map(|n| (None, n))),
            "remove" => {
                let mut i = 0;
                mapping.retain(|_| {
                    let keep = selection.binary_search(&i).is_err();
                    i += 1;
                    keep
                });
            }
            "resize" => {
                if values.len() != selection.len() {
                    return Err(ShimError::value(
                        "length of sizes must match curve selection",
                    ));
                }
                for (&i, &size) in selection.iter().zip(values) {
                    mapping[i].1 = size;
                }
            }
            "reorder" => {
                if values.len() != n
                    || values.iter().any(|&x| x >= n)
                    || values.iter().collect::<BTreeSet<_>>().len() != n
                {
                    return Err(ShimError::value("expected a permutation of the curves"));
                }
                mapping = values.iter().map(|&i| (Some(i), length(i))).collect();
            }
            _ => return Err(ShimError::invalid("unknown hair topology operation")),
        }
        if mapping.len() > MAX_POINTS || mapping.iter().any(|&(_, s)| s == 0) {
            return Err(ShimError::range("invalid hair curve sizes"));
        }
        if mapping.len() == n
            && mapping
                .iter()
                .enumerate()
                .all(|(i, &(old, len))| old == Some(i) && len == length(i))
        {
            return Ok(());
        }
        self.curves_rewrite_arrays(h, &offsets, mapping.iter().map(|&(_, n)|n), op, |layer, raw| {
            let endian=layer.record.header().endian;
            let default =
                if layer.record.string("name") == "resolution" && layer.width == 4 && op == "add" {
                    match endian {
                        Endian::Little => 12i32.to_le_bytes(),
                        Endian::Big => 12i32.to_be_bytes(),
                    }
                    .to_vec()
                } else {
                    vec![0; layer.width]
                };
            for &(src, size) in &mapping {
                let (start, keep, extra) = if layer.domain == 4 {
                    (
                        src.unwrap_or(0),
                        usize::from(src.is_some()),
                        usize::from(src.is_none()),
                    )
                } else {
                    let n = src.map_or(0, |i| length(i).min(size));
                    (src.map_or(0, |i| offsets[i]), n, size - n)
                };
                if keep > 0 && !layer.single {
                    raw.extend_from_slice(
                        &layer.bytes[start * layer.width..(start + keep) * layer.width],
                    );
                } else {
                    for _ in 0..keep {
                        raw.extend_from_slice(layer.raw(0).unwrap_or(&default));
                    }
                }
                for _ in 0..extra {
                    raw.extend_from_slice(if layer.single && src.is_some() && op == "resize" {
                        layer.raw(0).unwrap_or(&default)
                    } else {
                        &default
                    });
                }
            }
            Ok(())
        })
    }

    pub fn sculpt_curves_selection(&self, h: Handle) -> Result<(bool, Vec<f32>)> {
        let cv = self.value(h)?;
        let points = self.curves_point_count(h)?;
        let curves = self.curves_curve_count(h)?;
        let Some(attr) = cv.array(STORAGE).find(|a|a.string("name")==".selection") else {
            let per_curve = cv.int("selection_domain")==4;
            return Ok((per_curve, vec![1.; if per_curve { curves } else { points }]));
        };
        let layer = Layer::load(attr,points,curves)?;
        let per_curve = layer.domain==4;
        let count = if per_curve { curves } else { points };
        let selection = match layer.ty {
            0 => (0..count).map(|i| if layer.int(i).unwrap_or_default() != 0 { 1. } else { 0. }).collect(),
            5 => (0..count).map(|i| layer.float(i).unwrap_or_default()).collect(),
            _ => return Err(ShimError::invalid("unexpected curves selection storage")),
        };
        Ok((per_curve,selection))
    }

    pub fn curves_int_attribute(&self,h:Handle,name:&str,domain:&str,default:u8)->Result<Vec<u8>>{
        let v=self.value(h)?;
        let (p,n)=(self.curves_point_count(h)?,self.curves_curve_count(h)?);
        let per_curve=domain=="CURVE";
        let length=if per_curve{n}else{p};
        let Some(attr)=v.array(STORAGE).find(|a|a.string("name")==name) else{return Ok(vec![default;length])};
        let layer=Layer::load(attr,p,n)?;
        if layer.domain!=if per_curve{4}else{0}{return Err(ShimError::value(format!("curves attribute {name:?} has an unexpected domain")))}
        if layer.ty==5&&matches!(name,".selection"|".selection_handle_left"|".selection_handle_right") {
            return Ok((0..length).map(|i|u8::from(layer.float(i).unwrap_or(0.)!=0.)).collect());
        }
        if layer.width!=1 {return Err(ShimError::value(format!("curves attribute {name:?} is not a byte array")))}
        Ok((0..length).map(|i|layer.int(i).unwrap_or(default as usize) as u8).collect())
    }

    pub fn curves_resolution(&self,h:Handle)->Result<Vec<usize>> {
        let value=self.value(h)?;
        let (points,curves)=(self.curves_point_count(h)?,self.curves_curve_count(h)?);
        let Some(attr)=value.array(STORAGE).find(|a|a.string("name")=="resolution")else{return Ok(vec![12;curves]);};
        let layer=Layer::load(attr,points,curves)?;
        Ok((0..curves).map(|i|layer.int(i).unwrap_or(12).max(1)).collect())
    }

    pub fn curves_set_resolution(&mut self,h:Handle,values:&[i32])->Result<()> {
        let n=self.curves_curve_count(h)?;
        if values.len()!=n {return Err(ShimError::value("wrong curves resolution length"));}
        let endian=self.document().header().endian;
        let bytes=values.iter().flat_map(|&x|match endian {
            Endian::Little=>x.to_le_bytes(),
            Endian::Big=>x.to_be_bytes(),
        }).collect();
        self.curves_attribute_write(h,"resolution",3,4,n,bytes)
    }

    pub fn curves_ensure_resolution(&mut self,h:Handle)->Result<()> {
        if self.value(h)?.array(STORAGE).any(|a| a.string("name")=="resolution") {
            return Ok(());
        }
        let n=self.curves_curve_count(h)?;
        let resolution=match self.document().header().endian {
            Endian::Little=>12i32.to_le_bytes(),
            Endian::Big=>12i32.to_be_bytes(),
        };
        self.curves_attribute_write(h,"resolution",3,4,n,resolution.repeat(n))
    }

    pub fn curves_bool_attribute_set(&mut self,h:Handle,name:&str,per_curve:bool,values:Vec<u8>)->Result<()> {
        let (domain,count)=if per_curve {(4,self.curves_curve_count(h)?)}else{(0,self.curves_point_count(h)?)};
        if values.len()!=count {return Err(ShimError::value("wrong curves attribute length"))}
        self.curves_attribute_write(h,name,0,domain,count,values)
    }

    pub fn curves_copy_point_map(
        &mut self,
        h:Handle,
        curves:&[(usize, Vec<(usize,usize,f32)>, bool)],
    )->Result<()> {
        self.writable(h)?;
        let offsets=self.api_curves_offsets(h)?;
        let n=offsets.len()-1;
        let cv=self.value(h)?;
        if cv.int("geometry.custom_knot_num")!=0 {
            return Err(ShimError::unsupported("editing topology of curves with custom knots is not supported"));
        }
        let p=offsets[n];
        let old=cv.array(STORAGE).map(|a|Ok((a.string("name"),Layer::load(a,p,n)?)))
            .collect::<Result<HashMap<_,_>>>()?;
        for (i,points,_) in curves {
            if *i>=n || points.iter().any(|&(a,b,t)|a>=p||b>=p||!(0.0..=1.0).contains(&t)) {
                return Err(ShimError::range("curve point map is out of range"));
            }
        }
        let flipped: HashMap<_,_> = old.iter().filter_map(|(&name,&layer)| {
            let pair=if let Some(prefix)=name.strip_suffix("_left"){format!("{prefix}_right")}
                else if let Some(prefix)=name.strip_suffix("_right"){format!("{prefix}_left")}
                else{return None};
            old.get(pair.as_str()).filter(|other|other.ty==layer.ty&&other.domain==layer.domain).map(|&other|(name,other))
        }).collect();
        let mut payloads=HashMap::new();
        for (&name,&layer) in &old {
            let mut raw=Vec::new();
            let endian=layer.record.header().endian;
            for (i,points,reverse) in curves {
                let src=if *reverse{flipped.get(name).copied().unwrap_or(layer)}else{layer};
                let err=||ShimError::invalid(format!("hair attribute {name:?} has truncated storage"));
                if layer.domain==4 {raw.extend_from_slice(src.raw(*i).ok_or_else(err)?);continue}
                for &(a,b,t) in points {
                    let left=src.raw(a).ok_or_else(err)?;
                    if a==b||t==0. || !matches!(src.ty,5|6|7|10|11) {
                        let sample=if a==b||t<0.5{left}else{src.raw(b).ok_or_else(err)?};
                        if *reverse && src.ty==5 && name=="tilt" {
                            let x=-endian.f32(sample.try_into().unwrap());
                            raw.extend_from_slice(&match endian{Endian::Little=>x.to_le_bytes(),Endian::Big=>x.to_be_bytes()});
                        } else {raw.extend_from_slice(sample);}
                    }else{
                        let right=src.raw(b).ok_or_else(err)?;
                        for (aa,bb) in left.chunks_exact(4).zip(right.chunks_exact(4)){
                            let a=endian.f32(aa.try_into().unwrap());
                            let b=endian.f32(bb.try_into().unwrap());
                            let x=a+(b-a)*t;
                            raw.extend_from_slice(&match endian{Endian::Little=>x.to_le_bytes(),Endian::Big=>x.to_be_bytes()});
                        }
                    }
                }
            }
            payloads.insert(name.to_owned(),raw);
        }
        self.curves_rewrite_arrays(h,&offsets,curves.iter().map(|(_,p,_)|p.len()),"map",|layer,raw|{
            *raw=payloads.remove(layer.record.string("name")).unwrap();
            Ok(())
        })
    }

    fn curves_rewrite_arrays(
        &mut self,
        h:Handle,
        offsets:&[usize],
        lengths:impl ExactSizeIterator<Item=usize>,
        op:&str,
        mut copy:impl FnMut(Layer<'_>,&mut Vec<u8>)->Result<()>,
    )->Result<()> {
        let n=offsets.len()-1;
        let n_curves=lengths.len();
        let mut new_offsets = Vec::with_capacity(n_curves + 1);
        new_offsets.push(0usize);
        for size in lengths {
            if size==0 {return Err(ShimError::range("a curve must contain at least one point"))}
            let end = new_offsets
                .last()
                .unwrap()
                .checked_add(size)
                .filter(|&x| x <= MAX_POINTS)
                .ok_or_else(|| ShimError::range("too many hair points"))?;
            new_offsets.push(end);
        }
        let cv = self.value(h)?;
        let old_points = offsets[n];
        let points = *new_offsets.last().unwrap();
        let count = cv.int(STORAGE_LEN).clamp(0, 65536) as usize;
        let endian = cv.header().endian;
        let mut layers = Vec::new();
        let mut old_arrays = BTreeSet::new();
        let mut payloads = HashMap::new();
        for attr in cv.array(STORAGE).take(count) {
            if let Some(array) = attr.follow("data") {
                *payloads.entry(array.ptr("data")).or_insert(0usize) += 1;
            }
        }
        for attr in cv.array(STORAGE).take(count) {
            let layer = Layer::load(attr, old_points, n)?;
            if op == "resize" && layer.domain == 4 {
                continue;
            }
            let size = if layer.domain == 0 {
                points
            } else {
                n_curves
            };
            let mut raw = if op=="map" {Vec::new()} else {Vec::with_capacity(size * layer.width)};
            copy(layer,&mut raw)?;
            old_arrays.insert((layer.array.old(), layer.array.ptr("data")));
            layers.push((
                attr.string("name").to_owned(),
                layer.ty as u64,
                layer.domain as u64,
                size,
                raw,
            ));
        }
        let needs_position = !cv
            .array(STORAGE)
            .take(count)
            .any(|v| v.string("name") == "position");
        if needs_position && points > 0 {
            layers.push(("position".into(), 7, 0, points, vec![0; points * 12]));
        }
        let mut raw_offsets = Vec::with_capacity(new_offsets.len() * 4);
        for x in new_offsets {
            raw_offsets.extend_from_slice(&match endian {
                Endian::Little => (x as i32).to_le_bytes(),
                Endian::Big => (x as i32).to_be_bytes(),
            });
        }
        let old_offsets = cv.ptr("geometry.curve_offsets");
        let storage = cv.ptr(STORAGE);
        self.edit(|e| {
            let offsets = e.raw(h.old(), &raw_offsets)?;
            e.ptr(h.key, "geometry.curve_offsets", offsets.old)?;
            for (optional, base, count) in [
                ("geometry.point_size", "geometry.point_num", points),
                ("geometry.curve_size", "geometry.curve_num", n_curves),
            ] {
                let path = if e.value(h.key)?.field(optional).is_some() {
                    optional
                } else {
                    base
                };
                e.int(h.key, path, count as i64)?;
            }
            if old_offsets != 0 {
                e.delete(Key::data(h.old(), old_offsets))?;
            }
            if storage == 0 && layers.is_empty() {
                return Ok(());
            }
            let table = if storage != 0 {
                Key::data(h.old(), storage)
            } else {
                e.add(h.old(), "Attribute", layers.len())?
            };
            if storage == 0 {
                e.ptr(h.key, STORAGE, table.old)?;
                e.int(h.key, STORAGE_LEN, layers.len() as i64)?;
            }
            for (name, ty, domain, len, raw) in layers {
                let cv = e.value(h.key)?;
                let found = cv
                    .array(STORAGE)
                    .take(count)
                    .position(|a| a.string("name") == name);
                let index = found.unwrap_or(0);
                let values = if raw.is_empty() {
                    0
                } else {
                    e.raw(h.old(), &raw)?.old
                };
                let ar = e.add(h.old(), "AttributeArray", 1)?;
                e.ptr(ar, "data", values)?;
                e.int(ar, "size", len as i64)?;
                if found.is_none() {
                    if storage != 0 {
                        return Err(ShimError::invalid(
                            "hair geometry has no position attribute",
                        ));
                    }
                    let mut name = name.into_bytes();
                    name.push(0);
                    let name = e.raw(h.old(), &name)?;
                    write_array_elem_uint(e, table, "Attribute", index, "name", name.old)?;
                    write_array_elem_uint(e, table, "Attribute", index, "data_type", ty)?;
                    write_array_elem_uint(e, table, "Attribute", index, "domain", domain)?;
                }
                write_array_elem_uint(e, table, "Attribute", index, "storage_type", 0)?;
                write_array_elem_uint(e, table, "Attribute", index, "data", ar.old)?;
            }
            for (array, values) in old_arrays {
                e.delete(Key::data(h.old(), array))?;
                if values != 0 && payloads.get(&values) == Some(&1) {
                    e.delete(Key::data(h.old(), values))?;
                }
            }
            Ok(())
        })
    }

    pub fn api_curves_set_types(
        &mut self,
        h: Handle,
        ty: usize,
        selection: Option<&[usize]>,
    ) -> Result<()> {
        if ty > 3 {
            return Err(ShimError::value("invalid curve type"));
        }
        let offsets = self.api_curves_offsets(h)?;
        let n = offsets.len() - 1;
        let picked = indices(n, selection)?;
        if picked.is_empty() {
            return Ok(());
        }
        let cv = self.value(h)?;
        let attr = cv.array(STORAGE).find(|a| a.string("name") == "curve_type");
        let layer = attr.map(|v| Layer::load(v, offsets[n], n)).transpose()?;
        let mut data: Vec<_> = (0..n)
            .map(|i| layer.and_then(|v| v.int(i)).unwrap_or(0) as u8)
            .collect();
        for i in picked {
            data[i] = ty as u8;
        }
        if let Some(layer) = layer.filter(|layer| layer.record.int("storage_type") == 1) {
            let arr = Key::data(h.old(), layer.array.old());
            let table = Key::data(h.old(), cv.ptr(STORAGE));
            let ix = cv
                .array(STORAGE)
                .position(|a| a.string("name") == "curve_type")
                .unwrap();
            self.writable(h)?;
            self.edit(|e| {
                let data = e.raw(h.old(), &data)?;
                let array = e.add(h.old(), "AttributeArray", 1)?;
                e.ptr(array, "data", data.old)?;
                e.int(array, "size", n as i64)?;
                write_array_elem_uint(e, table, "Attribute", ix, "storage_type", 0)?;
                write_array_elem_uint(e, table, "Attribute", ix, "data", array.old)?;
                e.delete(arr)
            })
        } else {
            self.curves_attribute_write(h, "curve_type", 1, 4, n, data)
        }
    }

    pub fn api_curves_value(
        &mut self,
        h: Handle,
        i: usize,
        field: &str,
        value: Option<Vec<f32>>,
    ) -> Result<Vec<f32>> {
        let offsets = self.api_curves_offsets(h)?;
        let n = offsets.len() - 1;
        let count = offsets[n];
        if i >= count {
            return Err(ShimError::range("hair point index"));
        }
        let width = if field == "position" { 3 } else { 1 };
        let mut all = match self
            .value(h)?
            .array(STORAGE)
            .find(|a| a.string("name") == field)
        {
            Some(a) => {
                let l = Layer::load(a, count, n)?;
                if width == 3 {
                    if value.is_none() {
                        return Ok(l
                            .vector(i)
                            .ok_or_else(|| ShimError::invalid("missing hair position"))?
                            .to_array()
                            .to_vec());
                    }
                    (0..count)
                        .flat_map(|i| l.vector(i).unwrap_or(Vec3::ZERO).to_array())
                        .collect()
                } else {
                    if value.is_none() {
                        return Ok(vec![l.float(i).unwrap_or(0.)]);
                    }
                    (0..count).map(|i| l.float(i).unwrap_or(0.)).collect()
                }
            }
            None => {
                if value.is_none() {
                    return Ok(vec![0.; width]);
                } else {
                    vec![0.; count * width]
                }
            }
        };
        let value = value.unwrap();
        if value.len() != width {
            return Err(ShimError::value("invalid hair attribute width"));
        }
        all[i * width..(i + 1) * width].copy_from_slice(&value);
        self.curves_attribute_set_floats(h, field, "POINT", width, &all)?;
        Ok(value)
    }

    pub fn api_curves_normals(&self, h: Handle) -> Result<Vec<[f32; 3]>> {
        let offsets = self.api_curves_offsets(h)?;
        let n = offsets.len() - 1;
        let points = offsets[n];
        let cv = self.value(h)?;
        let attr = |name| {
            cv.array(STORAGE)
                .find(|a| a.string("name") == name)
                .map(|a| Layer::load(a, points, n))
                .transpose()
        };
        let p = attr("position")?;
        let ty = attr("curve_type")?;
        let mode = attr("normal_mode")?;
        let cyclic = attr("cyclic")?;
        let res = attr("resolution")?;
        let tilt = attr("tilt")?;
        let custom = attr("custom_normal")?;
        let left = attr("handle_left")?;
        let right = attr("handle_right")?;
        let lt = attr("handle_type_left")?;
        let rt = attr("handle_type_right")?;
        let mut result = Vec::with_capacity(points);
        for (j, o) in offsets.windows(2).enumerate() {
            let source: Vec<_> = (o[0]..o[1])
                .map(|i| p.and_then(|v| v.vector(i)).unwrap_or(Vec3::ZERO))
                .collect();
            let type_id = ty.and_then(|v| v.int(j)).unwrap_or(0);
            let mode = mode.and_then(|v| v.int(j)).unwrap_or(0);
            let cyclic = cyclic.and_then(|v| v.int(j)).unwrap_or(0) != 0;
            let r = res.and_then(|v| v.int(j)).unwrap_or(12).clamp(1, 1024);
            let m = source.len();
            let (mut eval, mut keys, mut angles, mut custom_normals) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            let tilt_at = |i| tilt.and_then(|v| v.float(o[0] + i)).unwrap_or(0.);
            let custom_at = |i| custom.and_then(|v| v.vector(o[0] + i)).unwrap_or(Vec3::Z);
            let mut endpoint = None;
            if type_id == 0 || type_id == 2 {
                if m.checked_mul(r).is_none_or(|q| q > MAX_EVAL_POINTS) {
                    return Err(ShimError::range("hair curve evaluation limit exceeded"));
                }
                let mut handles = Vec::new();
                if type_id == 2 {
                    for i in 0..m {
                        let prev = if i > 0 {
                            source[i - 1]
                        } else if cyclic {
                            source[m - 1]
                        } else {
                            2. * source[0] - source[1.min(m - 1)]
                        };
                        let next = if i + 1 < m {
                            source[i + 1]
                        } else if cyclic {
                            source[0]
                        } else {
                            2. * source[i] - source[i.saturating_sub(1)]
                        };
                        let prev = source[i] - prev;
                        let next = next - source[i];
                        let tangent = (prev.normalize_or_zero() + next.normalize_or_zero())
                            .normalize_or_zero()
                            / 2.5614;
                        let li = lt.and_then(|v| v.int(o[0] + i)).unwrap_or(0);
                        let ri = rt.and_then(|v| v.int(o[0] + i)).unwrap_or(0);
                        let a = match li {
                            1 => source[i] - tangent * prev.length(),
                            2 => source[i] - prev / 3.,
                            _ => left.and_then(|v| v.vector(o[0] + i)).unwrap_or(Vec3::ZERO),
                        };
                        let b = match ri {
                            1 => source[i] + tangent * next.length(),
                            2 => source[i] + next / 3.,
                            _ => right.and_then(|v| v.vector(o[0] + i)).unwrap_or(Vec3::ZERO),
                        };
                        handles.push((a, b, li, ri));
                    }
                    if !cyclic {
                        endpoint =
                            Some((handles[0].1 - source[0], source[m - 1] - handles[m - 1].0));
                    }
                }
                for i in 0..m - 1 + usize::from(cyclic && m > 1) {
                    keys.push(eval.len());
                    let b = i;
                    let c = (i + 1) % m;
                    let a = if i == 0 {
                        if cyclic { m - 1 } else { 0 }
                    } else {
                        i - 1
                    };
                    let d = if i + 2 < m {
                        i + 2
                    } else if cyclic {
                        (i + 2) % m
                    } else {
                        m - 1
                    };
                    let samples = if type_id == 2 && handles[b].3 == 2 && handles[c].2 == 2 {
                        1
                    } else {
                        r
                    };
                    for s in 0..samples {
                        let t = s as f32 / samples as f32;
                        if type_id == 0 {
                            eval.push(cubic(source[a], source[b], source[c], source[d], t));
                            angles.push(cubic(tilt_at(a), tilt_at(b), tilt_at(c), tilt_at(d), t));
                            custom_normals.push(cubic(
                                custom_at(a),
                                custom_at(b),
                                custom_at(c),
                                custom_at(d),
                                t,
                            ));
                        } else {
                            let q = 1. - t;
                            eval.push(
                                source[b] * (q * q * q)
                                    + handles[b].1 * (3. * q * q * t)
                                    + handles[c].0 * (3. * q * t * t)
                                    + source[c] * (t * t * t),
                            );
                            angles.push(q * tilt_at(b) + t * tilt_at(c));
                            custom_normals.push(custom_at(b).lerp(custom_at(c), t));
                        }
                    }
                }
                if !cyclic || m == 1 {
                    keys.push(eval.len());
                    eval.push(source[m - 1]);
                    angles.push(tilt_at(m - 1));
                    custom_normals.push(custom_at(m - 1));
                }
            } else {
                eval = source;
                keys.extend(0..m);
                angles.extend((0..m).map(|i| if type_id == 3 { 0. } else { tilt_at(i) }));
                custom_normals.extend((0..m).map(custom_at));
            }
            let mut tangents = tangents(&eval, cyclic);
            if let Some((a, b)) = endpoint {
                if a.abs().max_element() > 1e-6 {
                    tangents[0] = a.normalize_or_zero();
                }
                if b.abs().max_element() > 1e-6 {
                    *tangents.last_mut().unwrap() = b.normalize_or_zero();
                }
            }
            let mut normals = match mode {
                2 if custom.is_some() || type_id == 3 => custom_normals
                    .into_iter()
                    .map(|v| {
                        if type_id == 3 {
                            v
                        } else {
                            v.normalize_or_zero()
                        }
                    })
                    .collect(),
                0 => {
                    let mut normals = vec![z_normal(tangents[0]); tangents.len()];
                    for i in 1..tangents.len() {
                        normals[i] = move_normal(normals[i - 1], tangents[i - 1], tangents[i]);
                    }
                    if cyclic {
                        let n = normals.len();
                        let start = normals[0];
                        let end = move_normal(normals[n - 1], tangents[n - 1], tangents[0]);
                        let correction =
                            tangents[0].dot(end.cross(start)).atan2(start.dot(end)) / n as f32;
                        for (i, (normal, &tangent)) in normals.iter_mut().zip(&tangents).enumerate()
                        {
                            *normal =
                                Quat::from_axis_angle(tangent, correction * i as f32) * (*normal);
                        }
                    }
                    normals
                }
                _ => tangents.iter().copied().map(z_normal).collect(),
            };
            for ((normal, tangent), angle) in normals.iter_mut().zip(tangents).zip(angles) {
                if angle != 0. {
                    *normal = Quat::from_axis_angle(tangent, angle) * (*normal);
                }
            }
            result.extend(keys.into_iter().map(|i| normals[i].to_array()));
        }
        Ok(result)
    }
}
