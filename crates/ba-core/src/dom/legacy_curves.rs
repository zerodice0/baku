//! Blender's legacy curves, surfaces and text share the same Curve ID schema.
use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Endian, Value as Record};
use glam::Vec3;
use serde_json::{Value, json};

const FONT: i64 = 4;
const BEZIER: i64 = 1;
const NURBS: i64 = 4;
const MAX_POINTS: usize = 100_000;
const TYPES: &[&str] = &["POLY", "BEZIER", "", "", "NURBS"];
const HANDLES: &[&str] = &["FREE", "AUTO", "VECTOR", "ALIGNED"];

pub(super) fn object_type(curve: Record<'_>) -> i64 {
    match curve
        .field("ob_type")
        .or_else(|| curve.field("type"))
        .map(|v| v.int(""))
    {
        Some(t @ (2 | 3 | 4)) => t,
        _ => 2,
    }
}

// Blender keeps the historical names in saved SDNA for these renamed members.
fn saved_field(v: Record<'_>, saved: &'static str, current: &'static str) -> &'static str {
    if v.field(saved).is_some() {
        saved
    } else {
        current
    }
}

pub(super) fn init_curve(e: &mut Edit<'_>, key: Key, kind: i64) -> Result<()> {
    let dna = e.file.dna();
    let schema = dna
        .find("Curve")
        .ok_or_else(|| ShimError::missing("Curve schema"))?;
    let field = |saved: &'static str, current: &'static str| {
        if dna.field(schema, saved).is_some() {
            saved
        } else {
            current
        }
    };
    let typ = field("type", "ob_type");
    let tex_flag = field("texflag", "texspace_flag");
    let tex_size = field("size", "texspace_size");
    let offset = field("width", "offset");
    e.int(key, typ, kind)?;
    for (field, n) in [
        (
            "flag",
            (1 << 6) | (1 << 12) | if kind == FONT { (1 << 1) | (1 << 2) } else { 0 },
        ),
        ("pathlen", 100),
        ("bevresol", 4),
        ("resolu", 12),
        ("resolv", 12),
        ("actnu", -1),
        ("actvert", -1),
        ("twist_mode", 3),
    ] {
        e.int(key, field, n)?;
    }
    e.int(key, tex_flag, 1)?;
    e.floats(key, tex_size, &[1.; 3])?;
    for (field, n) in [
        ("spacing", 1.),
        ("linedist", 1.),
        ("fsize", 1.),
        ("wordspace", 1.),
        (offset, 1.),
        ("smallcaps_scale", 0.75),
        ("ulheight", 0.05),
        ("bevfac2", 1.),
    ] {
        e.floats(key, field, &[n])?;
    }
    if kind == FONT {
        e.int(key, "fill_solver", 1)?;
        e.int(key, "fill_rule", 1)?;
        let (font, users) = if let Some(font) = e.file.ids("VF").find(|v| {
            matches!(v.string("filepath"), "<builtin>" | ".Bfont")
                || matches!(v.string("name"), "<builtin>" | ".Bfont")
        }) {
            (Key::id(font.old()), font.int("id.us"))
        } else {
            let font = e.add_id(Kind::Font, "Bfont Regular")?;
            super::media::write_path_in_edit(e, font, font.old, "VFont", "<builtin>")?;
            (font, 0)
        };
        e.int(font, "id.us", users + 4)?;
        for field in ["vfont", "vfontb", "vfonti", "vfontbi"] {
            e.ptr(key, field, font.old)?;
        }
        let boxes = e.add(key.old, "TextBox", 1)?;
        e.ptr(key, "tb", boxes.old)?;
        e.int(key, "totbox", 1)?;
        e.int(key, "actbox", 1)?;
        write_body(e, key, "Text")?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn extruded_font_has_blender_cap_topology() -> Result<()> {
    let mut engine = NativeEngine::new()?;
    let text = engine.legacy_curve_new("Gap", "FONT")?;
    set(&mut engine, text, "body", &json!("Gap"))?;
    set(&mut engine, text, "extrude", &json!(0.12))?;
    let mesh = ba_blend::font::tessellate(engine.document(), text.old(), None, None)
        .expect("mesh for extruded font");
    assert_eq!((mesh.positions.len(), mesh.edges.len(), mesh.face_offsets.len() - 1),
        (1416, 2472, 1058));
    assert_eq!(&mesh.corner_verts[..12], &[39, 38, 0, 41, 40, 38, 40, 77, 38, 0, 38, 77]);
    Ok(())
}

fn write_body(e: &mut Edit<'_>, key: Key, body: &str) -> Result<()> {
    if body.contains('\0') || body.len() > 4 * 1024 * 1024 {
        return Err(ShimError::value("invalid text body"));
    }
    let old = e.value(key).ok();
    let old_string = old.map_or(0, |v| v.ptr("str"));
    let old_info = old.map_or(0, |v| v.ptr("strinfo"));
    let char_len = char_len_field(e)?;
    let mut bytes = body.as_bytes().to_vec();
    bytes.push(0);
    let count = body.chars().count();
    let string = e.raw(key.old, &bytes)?;
    let info = e.add(key.old, "CharInfo", count + 1)?;
    e.ptr(key, "str", string.old)?;
    e.ptr(key, "strinfo", info.old)?;
    e.int(key, "len", body.len() as i64)?;
    e.int(key, char_len, count as i64)?;
    e.int(key, "pos", count as i64)?;
    for old in [old_string, old_info] {
        if old != 0 {
            e.delete(Key::data(key.old, old))?;
        }
    }
    Ok(())
}

fn char_len_field(e: &Edit<'_>) -> Result<&'static str> {
    let schema = e
        .file
        .dna()
        .find("Curve")
        .ok_or_else(|| ShimError::missing("Curve schema"))?;
    Ok(if e.file.dna().field(schema, "len_char32").is_some() {
        "len_char32"
    } else {
        "len_wchar"
    })
}

impl NativeEngine {
    /// Count only the first `count` characters as text, as Blender does for the newline
    /// `text.to_3d_object` keeps on a split line.
    pub fn legacy_font_truncate(&mut self, font: Handle, count: usize) -> Result<()> {
        self.writable(font)?;
        self.edit(|e| {
            let field = char_len_field(e)?;
            e.int(font.key, field, count as i64)?;
            e.int(font.key, "pos", count as i64)
        })
    }
}

#[derive(Clone, Copy)]
pub struct LegacyFontChar {
    pub ch: char,
    pub style: i64,
    pub material: i64,
    pub kern: f32,
}

pub struct LegacyFontEdit {
    pub chars: Vec<LegacyFontChar>,
    pub current: LegacyFontChar,
    pub cursor: usize,
    pub anchor: usize,
}

impl LegacyFontEdit {
    pub fn selection(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
}

impl NativeEngine {
    pub fn legacy_font_edit(&self, font: Handle) -> Result<LegacyFontEdit> {
        let v = self.value(font)?;
        let string = get(v, "body").ok_or_else(|| ShimError::value("expected a TextCurve"))?;
        let mut formats = v.array("strinfo");
        let style_of = |ch, p: Option<Record<'_>>| LegacyFontChar {
            ch, style: p.map_or(0, |p|p.int("flag")) & 23,
            material: p.map_or(0, |p|p.int("mat_nr")),
            kern: p.map_or(0., |p|p.float("kern")),
        };
        let chars: Vec<_> = string.as_str().unwrap_or_default().chars()
            .map(|ch| style_of(ch, formats.next())).collect();
        let cursor = (v.int("pos").max(0) as usize).min(chars.len());
        let start = (v.int("selstart").saturating_sub(1).max(0) as usize).min(chars.len());
        let anchor = if v.int("selstart")<=0 {cursor}else{start};
        Ok(LegacyFontEdit { chars, current: style_of('\0',v.field("curinfo")),cursor,anchor })
    }

    pub fn legacy_write_font_edit(&mut self, font: Handle, value: &LegacyFontEdit, text_changed: bool) -> Result<()> {
        self.writable(font)?;
        self.edit(|e| {
            if text_changed {
                let text: String = value.chars.iter().map(|c|c.ch).collect();
                write_body(e,font.key,&text)?;
            }
            e.int(font.key,"pos",value.cursor as i64)?;
            let range=value.selection();
            if range.is_empty() {
                e.int(font.key,"selstart",0)?;
                e.int(font.key,"selend",0)?;
            } else {
                e.int(font.key,"selstart",value.anchor as i64+1)?;
                e.int(font.key,"selend",value.cursor as i64)?;
            }
            e.int(font.key,"curinfo.flag",value.current.style)?;
            e.int(font.key,"curinfo.mat_nr",value.current.material)?;
            e.floats(font.key,"curinfo.kern",&[value.current.kern])?;
            if !text_changed {return Ok(())}
            let old = staged_uint(e,font.key,"strinfo")?;
            let info=Key::data(font.old(),old);
            let dna=e.file.dna();
            let schema=dna.find("CharInfo").ok_or_else(||ShimError::missing("CharInfo schema"))?;
            let stride=dna.structure(schema).unwrap().size;
            let field=|f|dna.field(schema,f).map(|v|(v.offset,v.size)).ok_or_else(||ShimError::missing(f));
            let (flag,flag_len)=field("flag")?;
            let (material,mat_len)=field("mat_nr")?;
            let (kern,_)=field("kern")?;
            let endian=e.file.header().endian;
            for (row,c) in e.bytes_mut(info)?.chunks_exact_mut(stride).zip(&value.chars) {
                super::generated_rna::store(&mut row[flag..flag+flag_len],c.style as u64,endian);
                super::generated_rna::store(&mut row[material..material+mat_len],c.material as u64,endian);
                write_float(row,kern,c.kern,endian);
            }
            Ok(())
        })
    }

    pub fn legacy_font_textbox_edit(&mut self, font: Handle, remove: Option<usize>) -> Result<bool> {
        self.writable(font)?;
        let v=self.value(font)?;
        let count=v.int("totbox").max(0) as usize;
        let active=v.int("actbox").clamp(1,count.max(1) as i64) as usize;
        if let Some(i)=remove {
            if count<=1||i>=count{return Ok(false)}
        } else if count>=256 {
            return Err(ShimError::range("text cannot have more than 256 text boxes"));
        }
        let old=v.ptr("tb");
        self.edit(|e|{
            let stride=e.file.dna().find("TextBox").and_then(|s|e.file.dna().structure(s)).ok_or_else(||ShimError::missing("TextBox schema"))?.size;
            let next=if remove.is_some(){count-1}else{count+1};
            let block=e.add(font.old(),"TextBox",next)?;
            let key=Key::data(font.old(),old);
            let existing=if old==0 {Vec::new()} else {
                e.bytes(key)?.get(..count*stride).ok_or_else(||ShimError::invalid("truncated text boxes"))?.to_vec()
            };
            let dest=e.bytes_mut(block)?;
            let mut i=0;
            for (index,row) in existing.chunks_exact(stride).enumerate() {
                if remove==Some(index){continue}
                dest[i..i+stride].copy_from_slice(row);i+=stride;
                if remove.is_none()&&index+1==active {
                    dest[i..i+stride].copy_from_slice(row);i+=stride;
                }
            }
            e.ptr(font.key,"tb",block.old)?;
            e.int(font.key,"totbox",next as i64)?;
            let focus=if let Some(index)=remove {(active-usize::from(index<active)).clamp(1,next)}else{(active+1).min(next)};
            e.int(font.key,"actbox",focus as i64)?;
            if old!=0{e.delete(key)?;}
            Ok(true)
        })
    }
}

#[derive(Clone, Copy)]
enum Field {
    Bool(&'static str, i64),
    Int(&'static str, i64, i64),
    Float(&'static str, f32, f32),
    Enum(&'static str, &'static [&'static str]),
    Count(&'static str),
}

fn property(record: Record<'_>, name: &str) -> Option<Field> {
    use Field::*;
    let kind = record.ty();
    let font = kind == "Curve" && object_type(record) == FONT;
    Some(match (kind, name) {
        ("Curve", "resolution_u") => Int("resolu", 1, 1024),
        ("Curve", "resolution_v") => Int("resolv", 1, 1024),
        ("Curve", "render_resolution_u") => Int("resolu_ren", 0, 1024),
        ("Curve", "render_resolution_v") => Int("resolv_ren", 0, 1024),
        ("Curve", "bevel_resolution") => Int("bevresol", 0, 32),
        ("Curve", "bevel_depth") => {
            Float(saved_field(record, "ext2", "bevel_radius"), 0., f32::MAX)
        }
        ("Curve", "extrude") => Float(saved_field(record, "ext1", "extrude"), 0., f32::MAX),
        ("Curve", "fill_solver") => Enum("fill_solver", &["SWEEP_LINE", "CDT"]),
        ("Curve", "fill_rule") => Enum("fill_rule", &["EVEN_ODD", "NONZERO"]),
        ("Curve", "twist_mode") => Enum("twist_mode", &["Z_UP", "", "", "MINIMUM", "TANGENT"]),
        ("Curve", "bevel_factor_start") => Float("bevfac1", 0., 1.),
        ("Curve", "bevel_factor_end") => Float("bevfac2", 0., 1.),
        ("Curve", "use_fill_caps") => Bool("flag", 1 << 14),
        ("Curve", "use_path") => Bool("flag", 1 << 3),
        ("Curve", "path_duration") => Int("pathlen", 1, i32::MAX as i64),
        ("Curve", "eval_time") => Float("ctime", -f32::MAX, f32::MAX),
        ("Curve", "size") if font => Float("fsize", 0.0001, f32::MAX),
        ("Curve", "space_character") if font => Float("spacing", 0., 10.),
        ("Curve", "space_word") if font => Float("wordspace", 0., 10.),
        ("Curve", "space_line") if font => Float("linedist", 0., 10.),
        ("Curve", "shear") if font => Float("shear", -1., 1.),
        ("Curve", "offset_x") if font => Float("xof", -f32::MAX, f32::MAX),
        ("Curve", "offset_y") if font => Float("yof", -f32::MAX, f32::MAX),
        ("Curve", "align_x") if font => Enum(
            "spacemode",
            &["LEFT", "CENTER", "RIGHT", "JUSTIFY", "FLUSH"],
        ),
        ("Curve", "align_y") if font => Enum(
            "align_y",
            &["TOP_BASELINE", "TOP", "CENTER", "BOTTOM", "BOTTOM_BASELINE"],
        ),
        ("Nurb", "type") => Enum("type", TYPES),
        ("Nurb", "point_count_u") => Count("pntsu"),
        ("Nurb", "point_count_v") => Count("pntsv"),
        ("Nurb", "material_index") => Int("mat_nr", 0, i16::MAX as i64),
        ("Nurb", "resolution_u") => Int("resolu", 1, 1024),
        ("Nurb", "resolution_v") => Int("resolv", 1, 1024),
        ("Nurb", "order_u") => Int("orderu", 2, 64),
        ("Nurb", "order_v") => Int("orderv", 2, 64),
        ("Nurb", "use_smooth") => Bool("flag", 1),
        ("Nurb", "use_cyclic_u") => Bool("flagu", 1),
        ("Nurb", "use_cyclic_v") => Bool("flagv", 1),
        ("Nurb", "use_endpoint_u") => Bool("flagu", 2),
        ("Nurb", "use_endpoint_v") => Bool("flagv", 2),
        ("Nurb", "use_bezier_u") => Bool("flagu", 4),
        ("Nurb", "use_bezier_v") => Bool("flagv", 4),
        _ => return None,
    })
}

pub(super) fn get(v: Record<'_>, name: &str) -> Option<Value> {
    Some(match (v.ty(), name) {
        ("Curve", "dimensions") => json!(if v.int("flag") & 1 != 0 { "3D" } else { "2D" }),
        ("Curve", "offset") => json!(v.float(saved_field(v, "width", "offset")) - 1.),
        ("Curve", "fill_mode") => {
            let options = if v.int("flag") & 1 != 0 {
                ["FULL", "FRONT", "BACK", "HALF"]
            } else {
                ["NONE", "FRONT", "BACK", "BOTH"]
            };
            json!(options[((v.int("flag") >> 1) & 3) as usize])
        }
        ("Curve", "body") if object_type(v) == FONT => {
            let body = v.data("str").unwrap_or_default();
            let len = (v.int("len").max(0) as usize).min(body.len());
            json!(String::from_utf8_lossy(&body[..len]))
        }
        _ => match property(v, name)? {
            Field::Bool(f, mask) => json!(v.int(f) & mask != 0),
            Field::Int(f, ..) | Field::Count(f) => json!(v.int(f)),
            Field::Float(f, ..) => json!(v.float(f)),
            Field::Enum(f, options) => json!(options.get(v.int(f) as usize).copied().unwrap_or("")),
        },
    })
}

fn enum_code(options: &[&str], value: &str) -> Result<i64> {
    options
        .iter()
        .position(|s| !s.is_empty() && *s == value)
        .map(|i| i as i64)
        .ok_or_else(|| ShimError::value(format!("invalid curve enum value {value:?}")))
}

// Unlike Edit::value, field bytes include earlier writes in this transaction.
fn staged_uint(e: &mut Edit<'_>, key: Key, field: &str) -> Result<u64> {
    let endian = e.file.header().endian;
    let bytes = e.field(key, field)?;
    Ok(match endian {
        Endian::Little => bytes.iter().rev().fold(0, |n, &b| (n << 8) | u64::from(b)),
        Endian::Big => bytes.iter().fold(0, |n, &b| (n << 8) | u64::from(b)),
    })
}

fn recalc_knots(e: &mut Edit<'_>, key: Key, dim: &str) -> Result<()> {
    let (count, order, flag, ptr) = if dim == "u" {
        ("pntsu", "orderu", "flagu", "knotsu")
    } else {
        ("pntsv", "orderv", "flagv", "knotsv")
    };
    let old = staged_uint(e, key, ptr)?;
    let knots = if staged_uint(e, key, "type")? == NURBS as u64 {
        ba_blend::curves::legacy_spline_knots(
            staged_uint(e, key, count)? as usize,
            staged_uint(e, key, order)? as i32,
            staged_uint(e, key, flag)? as i64,
        )
    } else {
        None
    };
    let new = if let Some(knots) = knots {
        let endian = e.file.header().endian;
        let data: Vec<_> = knots
            .into_iter()
            .flat_map(|v| floats_bytes(v, endian))
            .collect();
        e.raw(key.owner, &data)?.old
    } else {
        0
    };
    e.ptr(key, ptr, new)?;
    if old != 0 {
        e.delete(Key::data(key.owner, old))?;
    }
    Ok(())
}

pub(super) fn set(engine: &mut NativeEngine, h: Handle, name: &str, value: &Value) -> Result<bool> {
    let v = engine.value(h)?;
    let str_value = || {
        value
            .as_str()
            .ok_or_else(|| ShimError::value("expected a string"))
    };
    let bool_value = || {
        value
            .as_bool()
            .ok_or_else(|| ShimError::value("expected a boolean"))
    };
    if v.ty() == "Curve" {
        match name {
            "body" if object_type(v) == FONT => {
                engine.edit(|e| write_body(e, h.key, str_value()?))?;
                return Ok(true);
            }
            "offset" => {
                let n = value
                    .as_f64()
                    .ok_or_else(|| ShimError::value("expected a number"))?
                    as f32;
                let field = saved_field(v, "width", "offset");
                engine.edit(|e| e.floats(h.key, field, &[n + 1.]))?;
                return Ok(true);
            }
            "fill_mode" => {
                let flag = v.int("flag");
                let options = if flag & 1 != 0 {
                    ["FULL", "FRONT", "BACK", "HALF"]
                } else {
                    ["NONE", "FRONT", "BACK", "BOTH"]
                };
                let bits = enum_code(&options, str_value()?)? << 1;
                engine.edit(|e| e.int(h.key, "flag", (flag & !6) | bits))?;
                return Ok(true);
            }
            "dimensions" => {
                let bit = enum_code(&["2D", "3D"], str_value()?)?;
                let flag = v.int("flag");
                engine.edit(|e| e.int(h.key, "flag", (flag & !1) | bit))?;
                return Ok(true);
            }
            _ => (),
        }
    }
    let Some(field) = property(v, name) else {
        return Ok(false);
    };
    let nurb = v.ty() == "Nurb";
    let key = h.key;
    engine.edit(|e| {
        match field {
            Field::Count(_) => return Err(ShimError::read_only(name)),
            Field::Bool(f, mask) => {
                let old = e.value(key)?.int(f);
                e.int(key, f, (old & !mask) | if bool_value()? { mask } else { 0 })?;
                if nurb {
                    match f {
                        "flagu" => {
                            recalc_knots(e, key, "u")?;
                            recalc_handles(e, key)?;
                        }
                        "flagv" => recalc_knots(e, key, "v")?,
                        _ => (),
                    }
                }
            }
            Field::Int(f, min, max) => {
                let n = value
                    .as_i64()
                    .ok_or_else(|| ShimError::value("expected an integer"))?;
                let knot_dir = match f {
                    "orderu" => Some(("u", "pntsu")),
                    "orderv" => Some(("v", "pntsv")),
                    _ => None,
                };
                let mut n = n.clamp(min, max);
                if let Some((_, count)) = knot_dir {
                    n = n.min((staged_uint(e, key, count)? as i64).max(min));
                }
                e.int(key, f, n)?;
                if let Some((dir, _)) = knot_dir {
                    recalc_knots(e, key, dir)?;
                }
            }
            Field::Float(f, min, max) => {
                let n = value
                    .as_f64()
                    .ok_or_else(|| ShimError::value("expected a number"))?
                    as f32;
                e.floats(key, f, &[n.clamp(min, max)])?;
            }
            Field::Enum(f, options) => {
                let n = enum_code(options, str_value()?)?;
                if nurb && f == "type" {
                    convert_spline(e, key, n)?;
                } else {
                    e.int(key, f, n)?;
                }
            }
        }
        if !nurb && matches!(name, "resolution_u" | "resolution_v") {
            let f = if name == "resolution_u" {
                "resolu"
            } else {
                "resolv"
            };
            let res = staged_uint(e, key, f)? as i64;
            let splines: Vec<_> = e.value(key)?.list("nurb").map(|v| v.old()).collect();
            for old in splines {
                e.int(Key::data(key.old, old), f, res)?;
            }
        }
        Ok(())
    })?;
    Ok(true)
}

fn point_storage(is_bezier: bool) -> (&'static str, &'static str) {
    if is_bezier {
        ("bezt", "BezTriple")
    } else {
        ("bp", "BPoint")
    }
}

fn floats_bytes(n: f32, endian: Endian) -> [u8; 4] {
    match endian {
        Endian::Little => n.to_le_bytes(),
        Endian::Big => n.to_be_bytes(),
    }
}

fn write_float(bytes: &mut [u8], offset: usize, n: f32, endian: Endian) {
    bytes[offset..offset + 4].copy_from_slice(&floats_bytes(n, endian));
}

fn point_layout(e: &Edit<'_>, bezier: bool) -> Result<(usize, usize, usize)> {
    let ty = point_storage(bezier).1;
    let dna = e.file.dna();
    let missing = || ShimError::missing(format!("missing {ty} spline point layout"));
    let sdna = dna.find(ty).ok_or_else(missing)?;
    Ok((
        dna.structure(sdna).ok_or_else(missing)?.size,
        dna.field(sdna, "vec").ok_or_else(missing)?.offset,
        dna.field(sdna, "radius").ok_or_else(missing)?.offset,
    ))
}

pub(super) fn recalc_handles(e: &mut Edit<'_>, spline: Key) -> Result<()> {
    let count = staged_uint(e, spline, "pntsu")? as usize;
    if staged_uint(e, spline, "type")? != BEZIER as u64 || count < 2 {
        return Ok(());
    }
    let cyclic = staged_uint(e, spline, "flagu")? & 1 != 0;
    let key = Key::data(spline.owner, staged_uint(e, spline, "bezt")?);
    let dna = e.file.dna();
    let sdna = dna
        .find("BezTriple")
        .ok_or_else(|| ShimError::missing("BezTriple schema"))?;
    let (stride, vec, _) = point_layout(e, true)?;
    let h1 = dna
        .field(sdna, "h1")
        .ok_or_else(|| ShimError::missing("BezTriple.h1"))?
        .offset;
    let h2 = dna
        .field(sdna, "h2")
        .ok_or_else(|| ShimError::missing("BezTriple.h2"))?
        .offset;
    let endian = e.file.header().endian;
    let bytes = e.bytes_mut(key)?;
    if count > bytes.len() / stride {
        return Err(ShimError::range("invalid Bézier points"));
    }
    let co = |bytes: &[u8], i: usize, column: usize| {
        let start = i * stride + vec + column * 12;
        Vec3::from_array(std::array::from_fn(|axis| {
            let raw: [u8; 4] = bytes[start + axis * 4..start + axis * 4 + 4]
                .try_into()
                .unwrap();
            match endian {
                Endian::Little => f32::from_le_bytes(raw),
                Endian::Big => f32::from_be_bytes(raw),
            }
        }))
    };
    for i in 0..count {
        let center = co(bytes, i, 1);
        let left = if i > 0 {
            center - co(bytes, i - 1, 1)
        } else if cyclic {
            center - co(bytes, count - 1, 1)
        } else {
            co(bytes, 1, 1) - center
        };
        let right = if i + 1 < count {
            co(bytes, i + 1, 1) - center
        } else if cyclic {
            co(bytes, 0, 1) - center
        } else {
            left
        };
        let len = |v: Vec3| {
            let n = v.length();
            if n == 0. { 1. } else { n }
        };
        let (a, b) = (len(left), len(right));
        let tangent = (left / a + right / b).normalize_or_zero() / 2.5614;
        let settings = [bytes[i * stride + h1], bytes[i * stride + h2]];
        for (column, result) in [
            (
                0,
                match settings[0] {
                    // Opposed neighbours cancel out: the auto handles stay.
                    1 => (tangent != Vec3::ZERO).then(|| center - tangent * a.min(5. * b)),
                    2 => Some(center - left / 3.),
                    _ => None,
                },
            ),
            (
                2,
                match settings[1] {
                    1 => (tangent != Vec3::ZERO).then(|| center + tangent * b.min(5. * a)),
                    2 => Some(center + right / 3.),
                    _ => None,
                },
            ),
        ] {
            if let Some(result) = result {
                for (axis, n) in result.to_array().into_iter().enumerate() {
                    write_float(bytes, i * stride + vec + column * 12 + axis * 4, n, endian);
                }
            }
        }
    }
    Ok(())
}

fn convert_spline(e: &mut Edit<'_>, key: Key, kind: i64) -> Result<()> {
    let v = e.value(key)?;
    let old_kind = v.int("type");
    if old_kind == kind {
        return Ok(());
    }
    let count = v.int("pntsu") as usize;
    let (old_field, _) = point_storage(old_kind == BEZIER);
    let (field, ty) = point_storage(kind == BEZIER);
    if old_field != field {
        if v.int("pntsv") != 1 || count > MAX_POINTS {
            return Err(ShimError::value("cannot convert this spline to Bézier"));
        }
        let old = Key::data(key.owner, v.ptr(old_field));
        let points: Vec<_> = v
            .array(old_field)
            .take(count)
            .map(|v| {
                let vec = if old_kind == BEZIER {
                    let a = v.floats::<9>("vec");
                    [a[3], a[4], a[5]]
                } else {
                    let a = v.floats::<4>("vec");
                    [a[0], a[1], a[2]]
                };
                (vec, v.float("radius"), v.float(saved_field(v,"alfa","tilt")), v.float("weight"))
            })
            .collect();
        if points.len() != count || count == 0 {
            return Err(ShimError::value("invalid spline point storage"));
        }
        let new = e.add(key.owner, ty, count)?;
        let (stride, vec, radius) = point_layout(e, kind == BEZIER)?;
        let dna = e.file.dna();
        let sdna = dna.find(ty).unwrap();
        let tilt = dna.field(sdna, "alfa").or_else(||dna.field(sdna,"tilt")).map(|v| v.offset);
        let weight = dna.field(sdna, "weight").map(|v| v.offset);
        let handles = ["h1", "h2"].map(|f| dna.field(sdna, f).map(|v| v.offset));
        let endian = e.file.header().endian;
        for (bytes, (co, r, t, w)) in e.bytes_mut(new)?.chunks_exact_mut(stride).zip(points) {
            let columns = if kind == BEZIER { 3 } else { 1 };
            for column in 0..columns {
                for (axis, n) in co.into_iter().enumerate() {
                    write_float(bytes, vec + column * 12 + axis * 4, n, endian);
                }
            }
            if kind != BEZIER {
                write_float(bytes, vec + 12, 1., endian);
            }
            for (offset, n) in [(Some(radius), r), (tilt, t), (weight, w)] {
                if let Some(offset) = offset {
                    write_float(bytes, offset, n, endian);
                }
            }
            for offset in handles.into_iter().flatten() {
                bytes[offset] = 1;
            }
        }
        e.ptr(key, field, new.old)?;
        e.ptr(key, old_field, 0)?;
        e.delete(old)?;
    }
    e.int(key, "type", kind)?;
    recalc_knots(e, key, "u")?;
    recalc_knots(e, key, "v")?;
    recalc_handles(e, key)
}

fn delete_spline(e: &mut Edit<'_>, curve: Key, key: Key) -> Result<()> {
    let n = e.value(key)?;
    let data = ["bp", "bezt", "knotsu", "knotsv"].map(|f| n.ptr(f));
    e.unlink(curve, "nurb", key)?;
    for old in data.into_iter().filter(|p| *p != 0) {
        e.delete(Key::data(key.owner, old))?;
    }
    e.delete(key)
}

#[derive(Clone, Copy)]
enum PointField {
    Vector(usize, usize),
    Float(&'static str),
    Handle(&'static str),
    Bit(&'static str),
    Hidden,
}

fn point_field(bezier: bool, name: &str) -> Result<PointField> {
    use PointField::*;
    Ok(match name {
        "co" => {
            if bezier {
                Vector(3, 3)
            } else {
                Vector(0, 4)
            }
        }
        "handle_left" if bezier => Vector(0, 3),
        "handle_right" if bezier => Vector(6, 3),
        "handle_left_type" if bezier => Handle("h1"),
        "handle_right_type" if bezier => Handle("h2"),
        "select_left_handle" if bezier => Bit("f1"),
        "select_right_handle" if bezier => Bit("f3"),
        "select_control_point" if bezier => Bit("f2"),
        "select" if !bezier => Bit("f1"),
        "radius" => Float("radius"),
        "tilt" => Float("tilt"),
        "weight_softbody" => Float("weight"),
        "weight" if !bezier => Vector(3, 1),
        "hide" => Hidden,
        _ => return Err(ShimError::missing(name)),
    })
}

/// One legacy Bézier point. Coordinates are ordered as left, control, right.
/// Handle codes use the Blender `BezTriple` enumeration.
#[derive(Clone, Copy)]
pub struct LegacyBezierPoint {
    pub coordinates: [[f32; 3]; 3],
    pub handle_types: [u8; 2],
    pub softbody_weight: f32,
}

pub enum LegacySplineGeometry<'a> {
    Bezier { points: &'a [LegacyBezierPoint], cyclic: bool },
    Nurbs {
        points: &'a [[f32; 4]],
        dimensions: [u16; 2],
        orders: [u16; 2],
        flags: [u8; 2],
        radius_and_softbody_weight: f32,
    },
}

#[derive(Clone, Copy, PartialEq)]
pub struct LegacyEditPoint {
    pub co: Vec3,
    pub handles: [Vec3; 2],
    pub handle_types: [i64; 2],
    pub selection: [bool; 3],
    pub hidden: bool,
    pub nurbs_weight: f32,
    pub radius: f32,
    pub tilt: f32,
    pub softbody_weight: f32,
}

impl LegacyEditPoint {
    pub fn selected(self) -> bool {
        !self.hidden && self.selection.iter().any(|&value| value)
    }

    pub fn select(&mut self, select: bool) {
        self.selection = [select; 3];
    }

    pub fn translate(&mut self, delta: Vec3) {
        self.co += delta;
        self.handles.iter_mut().for_each(|h| *h += delta);
    }
}

#[derive(Clone)]
pub struct LegacyEditSpline {
    pub kind: i64,
    pub size: [usize; 2],
    pub flags: [i64; 2],
    pub order: [i64; 2],
    pub resolution: [i64; 2],
    pub material: i64,
    pub smooth: bool,
    pub points: Vec<LegacyEditPoint>,
}

/// Adjacent equal samples coalesce only when all fitted channels, including pressure, agree.
pub fn fit_draw_stroke(
    samples: &mut Vec<[f32; 4]>, pressure: bool, error: f32, angle: f32, refit: bool, cyclic: bool,
) -> Result<(Vec<([[f32; 4]; 3], bool)>, bool)> {
    samples.dedup_by(|a, b| {
        let channels = if pressure { 4 } else { 3 };
        a[..channels].iter().zip(&b[..channels]).all(|(a, b)| a.to_bits() == b.to_bits())
    });
    let cyclic = cyclic && samples.len() > 2;
    let fitted = if pressure {
        crate::grease_pencil_curve_fit::fit_stroke(samples, error, angle, refit, cyclic)?
    } else {
        let locations: Vec<_> = samples.iter().map(|p| [p[0], p[1], p[2]]).collect();
        crate::grease_pencil_curve_fit::fit_stroke(&locations, error, angle, refit, cyclic)?
            .into_iter().map(|(controls, c)| (controls.map(|[x,y,z]| [x,y,z,0.]), c)).collect()
    };
    Ok((fitted, cyclic))
}

impl NativeEngine {
    /// Convert the legacy spline component of an unfilled curve to native Curves.
    pub fn legacy_curves_component(&mut self, curve: Handle, name: &str) -> Result<Option<Handle>> {
        use super::{MeshAttributeType as Ty, MeshAttributeValues as Values};
        let normal_mode = u8::from(self.value(curve)?.int("twist_mode") != 3);
        let materials = self.material_slots(curve)?;
        let splines = self.collection_items(curve, "splines")?;
        let mut sizes = Vec::with_capacity(splines.len());
        let mut types = Vec::with_capacity(splines.len());
        let mut cyclic = Vec::with_capacity(splines.len());
        let mut resolution = Vec::with_capacity(splines.len());
        let mut orders = Vec::with_capacity(splines.len());
        let mut knots_modes = Vec::with_capacity(splines.len());
        let mut knots = Vec::new();
        let (mut positions, mut radii, mut tilts, mut weights) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut left, mut right, mut left_type, mut right_type) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let handle_type = |value| match value { 4 => 1, 5 => 3, 0..=3 => value as u8, _ => 1 };
        for spline in splines {
            let data = self.legacy_edit_spline(spline)?;
            let count = data.size[0].min(data.points.len());
            if count == 0 { continue; }
            let kind = match data.kind { 1 => 2, 4 => 3, _ => 1 };
            let flags = data.flags[0];
            let knots_mode = if flags & 8 != 0 { 4 } else { ((flags >> 1) & 3) as u8 };
            sizes.push(count as i32);
            types.push(kind);
            cyclic.push((flags & 1) as u8);
            resolution.push(if kind == 1 { 12 } else { data.resolution[0] as i32 });
            orders.push(if kind == 3 { data.order[0] as u8 } else { 4 });
            knots_modes.push(if kind == 3 { knots_mode } else { 0 });
            if kind == 3 && knots_mode == 4 {
                let row = self.value(spline)?;
                let bytes = row.local_payload(row.ptr("knotsu")).unwrap_or_default();
                let len = count + data.order[0] as usize * if flags & 1 != 0 { 2 } else { 1 } - usize::from(flags & 1 != 0);
                let endian = row.header().endian;
                knots.extend(bytes.as_chunks::<4>().0.iter().take(len).map(|&v| match endian {
                    Endian::Little => f32::from_le_bytes(v),
                    Endian::Big => f32::from_be_bytes(v),
                }));
            }
            for p in data.points.into_iter().take(count) {
                positions.extend(p.co.to_array());
                radii.push(p.radius);
                tilts.push(p.tilt);
                weights.push(if kind == 3 { p.nurbs_weight } else { 1.0 });
                left.extend(if kind == 2 { p.handles[0].to_array() } else { [0.0; 3] });
                right.extend(if kind == 2 { p.handles[1].to_array() } else { [0.0; 3] });
                left_type.push(if kind == 2 { handle_type(p.handle_types[0]) } else { 0 });
                right_type.push(if kind == 2 { handle_type(p.handle_types[1]) } else { 0 });
            }
        }
        if sizes.is_empty() { return Ok(None); }
        let bezier = types.contains(&2);
        let nurbs = types.contains(&3);
        self.transaction(|e| {
            let output = e.create(Kind::Curves, name)?;
            e.curves_add(output, &sizes)?;
            e.curves_attribute_set_i8(output, "curve_type", true, types)?;
            e.curves_bool_attribute_set(output, "cyclic", true, cyclic)?;
            for (name, ty, values) in [("position", Ty::FloatVector, &positions), ("radius", Ty::Float, &radii), ("tilt", Ty::Float, &tilts)] {
                e.curves_attribute_typed(output, name, false, ty, Values::Floats(values))?;
            }
            if bezier || nurbs { e.curves_set_resolution(output, &resolution)?; }
            if bezier {
                e.curves_attribute_typed(output, "handle_left", false, Ty::FloatVector, Values::Floats(&left))?;
                e.curves_attribute_typed(output, "handle_right", false, Ty::FloatVector, Values::Floats(&right))?;
                e.curves_attribute_set_i8(output, "handle_type_left", false, left_type)?;
                e.curves_attribute_set_i8(output, "handle_type_right", false, right_type)?;
            }
            if nurbs {
                e.curves_attribute_typed(output, "nurbs_weight", false, Ty::Float, Values::Floats(&weights))?;
                e.curves_attribute_set_i8(output, "nurbs_order", true, orders)?;
                e.curves_attribute_set_i8(output, "knots_mode", true, knots_modes)?;
                if !knots.is_empty() { e.curves_set_custom_knots(output, &knots)?; }
            }
            e.curves_attribute_set_i8(output, "normal_mode", true, vec![normal_mode; sizes.len()])?;
            if !materials.is_empty() { e.set_mesh_materials(output, &materials)?; }
            Ok(Some(output))
        })
    }

    /// Append the stroke, deselect the old splines and set the active point.
    pub fn legacy_draw_spline(&mut self, curve: Handle, value: &LegacyEditSpline) -> Result<()> {
        let mut updates = Vec::new();
        let splines = self.collection_items(curve, "splines")?;
        let next = splines.len() as i64;
        for h in splines {
            let mut spline = self.legacy_edit_spline(h)?;
            if spline.points.iter().any(|p| p.selection.iter().any(|&on| on)) {
                for p in &mut spline.points { p.select(false); }
                updates.push((h, spline));
            }
        }
        self.defer_evaluation(|e| {
            e.legacy_write_edit_spline(curve, None, value, false)?;
            for (h, spline) in updates {
                e.legacy_write_edit_spline(curve, Some(h), &spline, false)?;
            }
            e.edit(|edit| {
                edit.int(curve.key, "actnu", next)?;
                edit.int(curve.key, "actvert", value.size[0] as i64 - 1)
            })
        })
    }

    pub fn legacy_next_select_row(&mut self, curve: Handle, spline: usize, point: usize) -> (bool,bool) {
        let id=(curve,spline,point);
        let repeated=self.legacy_curve_row.is_some_and(|(old,_)|old==id);
        let by_row=self.legacy_curve_row.is_some_and(|(_,by_row)|by_row)^repeated;
        self.legacy_curve_row=Some((id,by_row));
        (by_row,repeated)
    }

    pub fn legacy_decimate_spline(&mut self, curve: Handle, spline: Handle, ratio: f32) -> Result<bool> {
        use std::cmp::Ordering;
        use std::collections::BinaryHeap;

        let mut s=self.legacy_edit_spline(spline)?;
        let len=s.points.len();
        let target=((len as f32*ratio) as usize).max(2);
        if s.kind!=BEZIER || len<=target || !s.points.iter().any(|p|p.selection[1]) {return Ok(false);}
        let cyclic=s.flags[0]&1!=0;
        let resolution=usize::try_from(self.value(curve)?.int("resolu")).ok().filter(|&n|n>0)
            .ok_or_else(||ShimError::value("Bézier decimation requires positive resolution_u"))?;
        let segments=if cyclic {len}else{len-1};
        let sample_count=segments.checked_mul(resolution)
            .and_then(|n|if cyclic {n.checked_mul(2)}else{n.checked_add(1)})
            .filter(|&n|n<=8_000_000)
            .ok_or_else(||ShimError::range("Bézier decimation exceeds the sample budget"))?;
        let mut samples=Vec::with_capacity(sample_count);
        let f=resolution as f32;
        let f2=f*f;
        let f3=f2*f;
        for i in 0..segments {
            let a=s.points[i];
            let b=s.points[(i+1)%len];
            let q1=3.*(a.handles[1]-a.co)/f;
            let q2=3.*(a.co-2.*a.handles[1]+b.handles[0])/f2;
            let q3=(b.co-a.co+3.*(a.handles[1]-b.handles[0]))/f3;
            let mut q=a.co;
            let mut delta=q1+q2+q3;
            let mut dd=2.*q2+6.*q3;
            let ddd=6.*q3;
            for _ in 0..resolution {
                samples.push(q.to_array());
                q+=delta; delta+=dd; dd+=ddd;
            }
        }
        if cyclic {samples.extend_from_within(..);}else{samples.push(s.points[len-1].co.to_array());}
        let mut neighbors:Vec<_>=(0..len).map(|i|[
            if i>0 {Some(i-1)}else{cyclic.then_some(len-1)},
            if i+1<len {Some(i+1)}else{cyclic.then_some(0)},
        ]).collect();
        let tangents:Vec<_>=s.points.iter().map(|p|[(p.handles[0]-p.co).normalize_or_zero(),(p.co-p.handles[1]).normalize_or_zero()]).collect();
        struct Candidate {error:f32, index:usize, adjacent:[usize;2], handles:[[f32;3];2]}
        impl PartialEq for Candidate {fn eq(&self,b:&Self)->bool { self.error==b.error&&self.index==b.index }}
        impl Eq for Candidate {}
        impl PartialOrd for Candidate {fn partial_cmp(&self,b:&Self)->Option<Ordering>{Some(self.cmp(b))}}
        impl Ord for Candidate {fn cmp(&self,b:&Self)->Ordering{b.error.total_cmp(&self.error).then_with(||b.index.cmp(&self.index))}}
        let fit=|i:usize,neighbors:&[[Option<usize>;2]],points:&[LegacyEditPoint]|->Result<Option<Candidate>> {
            let [Some(a),Some(b)]=neighbors[i] else{return Ok(None);};
            if !points[i].selection[1] {return Ok(None);}
            let end=(if b<=a {b+len}else{b})*resolution;
            let start=a*resolution;
            let end=end.min(samples.len()-1);
            let (handles,error)=crate::grease_pencil_curve_fit::fit_between(
                &samples[start..=end],[tangents[a][1].to_array(),tangents[b][0].to_array()],
            ).ok_or_else(||ShimError::unsupported("Bézier decimation could not fit the selected segment"))?;
            Ok(Some(Candidate{error,index:i,adjacent:[a,b],handles}))
        };
        let mut queue=BinaryHeap::new();
        for i in 0..len {if let Some(candidate)=fit(i,&neighbors,&s.points)? {queue.push(candidate);}}
        let mut removed=vec![false;len];
        let mut remaining=len;
        while remaining>target {
            let Some(c)=queue.pop() else{break;};
            let [a,b]=c.adjacent;
            if removed[c.index] || neighbors[c.index]!=[Some(a),Some(b)] {continue;}
            removed[c.index]=true;
            neighbors[a][1]=Some(b);
            neighbors[b][0]=Some(a);
            for (i,side,h) in [(a,1,c.handles[0]),(b,0,c.handles[1])] {
                let p=&mut s.points[i];
                let tangent=tangents[i][side];
                p.handles[side]=p.co+tangent*(Vec3::from(h)-p.co).dot(tangent);
                p.handle_types[side]=match p.handle_types[side] {2=>0,1|4=>3,v=>v};
                if matches!(p.handle_types[1-side],1|4) {p.handle_types[1-side]=3;}
            }
            remaining-=1;
            for i in [a,b] { if let Some(candidate)=fit(i,&neighbors,&s.points)? {queue.push(candidate);} }
        }
        if remaining==len {return Ok(false);}
        let mut index=0;
        s.points.retain(|_| {let keep=!removed[index];index+=1;keep});
        s.size[0]=remaining;
        self.legacy_write_edit_spline(curve,Some(spline),&s,false)?;
        self.edit(|e|{
            for field in ["actnu","actvert"] {
                if e.value(curve.key)?.field(field).is_some() {e.int(curve.key,field,-1)?;}
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn legacy_match_texture_space(&mut self, curve: Handle) -> Result<()> {
        self.writable(curve)?;
        let value=self.value(curve)?;
        let flag=saved_field(value,"texflag","texspace_flag");
        let loc=saved_field(value,"loc","texspace_location");
        let size=saved_field(value,"size","texspace_size");
        let flags=value.int(flag)&!1;
        let mesh=if object_type(value)==FONT { ba_blend::font::tessellate(self.document(),curve.old(),self.doc.path.parent(),None) }
            else { ba_blend::curves::tessellate(&self.document(),curve.old()) };
        let mesh=mesh.ok_or_else(||ShimError::unsupported("the curve display geometry could not be evaluated"))?;
        let mut bounds=mesh.positions.iter().map(|p|Vec3::from(*p));
        let first=bounds.next().ok_or_else(||ShimError::unsupported("the curve display geometry is empty"))?;
        let (min,max)=bounds.fold((first,first),|(lo,hi),p|(lo.min(p),hi.max(p)));
        let extents=((max-min)*0.5).to_array().map(|v|if v==0. {1.} else {v.max(0.00001)});
        self.edit(|e| {
            e.int(curve.key,flag,flags)?;
            e.floats(curve.key,loc,&((max+min)*0.5).to_array())?;
            e.floats(curve.key,size,&extents)
        })
    }

    pub fn legacy_edit_spline(&self, spline: Handle) -> Result<LegacyEditSpline> {
        let v = self.value(spline)?;
        let kind = v.int("type");
        let bezier = kind == BEZIER;
        let size = ["pntsu", "pntsv"].map(|k| v.int(k).max(0) as usize);
        let count = size[0] * size[1].max(1);
        let points = v.array(point_storage(bezier).0).take(count).map(|p| {
            let mut selection = [p.int("f1") & 1 != 0; 3];
            let (co, handles, nurbs_weight) = if bezier {
                selection[1] = p.int("f2") & 1 != 0;
                selection[2] = p.int("f3") & 1 != 0;
                let [a,b,c,d,e,f,g,h,i] = p.floats::<9>("vec");
                (Vec3::new(d,e,f), [Vec3::new(a,b,c),Vec3::new(g,h,i)], 1.0)
            } else {
                let [a,b,c,d] = p.floats::<4>("vec");
                (Vec3::new(a,b,c), [Vec3::ZERO;2], d)
            };
            LegacyEditPoint {
                co, handles, selection, nurbs_weight,
                handle_types: [p.int("h1"), p.int("h2")],
                hidden: p.int("hide") != 0,
                radius: p.float("radius"),
                tilt: p.float(saved_field(p,"alfa","tilt")),
                softbody_weight: p.float("weight"),
            }
        }).collect::<Vec<_>>();
        if points.len() != count {
            return Err(ShimError::invalid("truncated legacy spline"));
        }
        Ok(LegacyEditSpline {
            kind, size, points,
            flags: [v.int("flagu"),v.int("flagv")],
            order: [v.int("orderu"),v.int("orderv")],
            resolution: [v.int("resolu"),v.int("resolv")],
            material: v.int("mat_nr"), smooth: v.int("flag") & 1 != 0,
        })
    }

    /// Replace or append one spline without rebuilding unrelated spline blocks.
    pub fn legacy_write_edit_spline(
        &mut self,
        curve: Handle,
        spline: Option<Handle>,
        value: &LegacyEditSpline,
        recalc: bool,
    ) -> Result<Handle> {
        self.writable(curve)?;
        if value.size[0] == 0 || value.size[0].checked_mul(value.size[1].max(1)) != Some(value.points.len())
            || value.size.iter().any(|&n| n > i16::MAX as usize)
        {
            return Err(ShimError::range("invalid spline dimensions"));
        }
        let old = spline.map(|h| self.value(h)).transpose()?;
        let bezier = value.kind == BEZIER;
        let (field, ty) = point_storage(bezier);
        let other = point_storage(!bezier).0;
        let old_points = old.map_or(0, |v| v.ptr(field));
        let old_other = old.map_or(0, |v| v.ptr(other));
        let same_size = old.is_some_and(|v| v.int("pntsu") as usize == value.size[0] && v.int("pntsv") as usize == value.size[1]) && old_points != 0;
        let key = self.edit(|e| {
            let key = if let Some(h) = spline { h.key } else {
                let n = e.add(curve.old(),"Nurb",1)?;
                e.push(curve.key,"nurb",n)?;
                n
            };
            for (field,v) in [("type",value.kind),("pntsu",value.size[0] as i64),("pntsv",value.size[1] as i64),
                ("flagu",value.flags[0]),("flagv",value.flags[1]),("orderu",value.order[0]),("orderv",value.order[1]),
                ("resolu",value.resolution[0]),("resolv",value.resolution[1]),("mat_nr",value.material),
                ("flag",i64::from(value.smooth))] {
                e.int(key,field,v)?;
            }
            let points = if same_size { Key::data(curve.old(),old_points) } else {
                let points = e.add(curve.old(),ty,value.points.len())?;
                e.ptr(key,field,points.old)?;
                if old_points != 0 { e.delete(Key::data(curve.old(),old_points))?; }
                points
            };
            if old_other != 0 {
                e.ptr(key, other, 0)?;
                e.delete(Key::data(curve.old(),old_other))?;
            }
            let (stride, vec, radius) = point_layout(e,bezier)?;
            let dna = e.file.dna();
            let schema = dna.find(ty).unwrap();
            let offset = |name| dna.field(schema,name).map(|f| (f.offset,f.size)).ok_or_else(|| ShimError::missing(name));
            let (tilt,_) = offset("alfa").or_else(|_|offset("tilt"))?;
            let (soft,_) = offset("weight")?;
            let (hide,hide_size) = offset("hide")?;
            let flags = if bezier { [offset("f1")?,offset("f2")?,offset("f3")?] } else { [offset("f1")?;3] };
            let handle_types = if bezier { [offset("h1")?.0,offset("h2")?.0] } else { [0;2] };
            let endian = e.file.header().endian;
            let least_significant = |at: usize, width: usize| if endian == Endian::Little { at } else { at+width-1 };
            let bytes = e.bytes_mut(points)?;
            for (bytes,p) in bytes.chunks_exact_mut(stride).zip(&value.points) {
                if bezier {
                    for (i,x) in [p.handles[0],p.co,p.handles[1]].iter().flat_map(|v|v.to_array()).enumerate() {
                        write_float(bytes,vec+4*i,x,endian);
                    }
                    for (at, value) in handle_types.into_iter().zip(p.handle_types) { bytes[at]=value as u8; }
                } else {
                    for (i,x) in p.co.to_array().into_iter().chain([p.nurbs_weight]).enumerate() { write_float(bytes,vec+4*i,x,endian); }
                }
                for (at,x) in [(radius,p.radius),(tilt,p.tilt),(soft,p.softbody_weight)] { write_float(bytes,at,x,endian); }
                for ((at,width),selected) in flags.into_iter().zip(p.selection).take(if bezier {3} else {1}) {
                    let f=&mut bytes[least_significant(at,width)];
                    *f=(*f&!1)|u8::from(selected);
                }
                bytes[hide..hide+hide_size].fill(0);
                bytes[least_significant(hide,hide_size)]=u8::from(p.hidden);
            }
            if !same_size || old_other != 0 || recalc {
                recalc_knots(e,key,"u")?;
                recalc_knots(e,key,"v")?;
            }
            if recalc { recalc_handles(e,key)?; }
            Ok(key)
        })?;
        self.handle(key)
    }
}

impl NativeEngine {
    /// Append a fully authored spline in one edit, calculating stored knots and handles.
    pub fn legacy_spline_append(
        &mut self,
        curve: Handle,
        geometry: LegacySplineGeometry<'_>,
        selected: bool,
    ) -> Result<Handle> {
        self.writable(curve)?;
        let value = self.value(curve)?;
        if value.ty() != "Curve" || object_type(value) == FONT {
            return Err(ShimError::value("expected a Curve or Surface"));
        }
        let (ru, rv) = (value.int("resolu"), value.int("resolv"));
        let (count, dimensions, orders, flags, bezier) = match &geometry {
            LegacySplineGeometry::Bezier { points, cyclic } => (
                // Blender creates every spline with order 4, which a Bezier one ignores.
                points.len(), [points.len(), 0], [4; 2], [u8::from(*cyclic), 0], true,
            ),
            LegacySplineGeometry::Nurbs { points, dimensions, orders, flags, .. } => (
                points.len(), dimensions.map(usize::from), *orders, *flags, false,
            ),
        };
        if dimensions[0] == 0 || dimensions[0] * dimensions[1].max(1) != count
            || dimensions.iter().any(|&n| n > i16::MAX as usize)
        {
            return Err(ShimError::range("invalid spline dimensions"));
        }
        let key = self.edit(|e| {
            let spline = e.add(curve.old(), "Nurb", 1)?;
            for (field, data) in [
                ("type", if bezier { BEZIER } else { NURBS }),
                ("pntsu", dimensions[0] as i64), ("pntsv", dimensions[1] as i64),
                ("orderu", i64::from(orders[0])), ("orderv", i64::from(orders[1])),
                ("flagu", i64::from(flags[0])), ("flagv", i64::from(flags[1])),
                ("resolu", ru), ("resolv", rv), ("flag", 1),
            ] {
                e.int(spline, field, data)?;
            }
            let (field, ty) = point_storage(bezier);
            let record = e.add(curve.old(), ty, count)?;
            let (stride, vector, radius) = point_layout(e, bezier)?;
            let dna = e.file.dna();
            let schema = dna.find(ty).unwrap();
            let offset = |field| dna.field(schema, field).map(|field| field.offset).ok_or_else(|| ShimError::missing(field));
            let weight = offset("weight")?;
            let f1 = offset("f1")?;
            let endian = e.file.header().endian;
            match geometry {
                LegacySplineGeometry::Bezier { points, .. } => {
                    let (h1, h2, f2, f3) = (offset("h1")?, offset("h2")?, offset("f2")?, offset("f3")?);
                    for (bytes, point) in e.bytes_mut(record)?.chunks_exact_mut(stride).zip(points) {
                        for (i, &v) in point.coordinates.iter().flatten().enumerate() {
                            write_float(bytes, vector + i * 4, v, endian);
                        }
                        write_float(bytes, radius, 1., endian);
                        write_float(bytes, weight, point.softbody_weight, endian);
                        for (offset, kind) in [(h1, point.handle_types[0]), (h2, point.handle_types[1])] {
                            bytes[offset] = kind;
                        }
                        for offset in [f1, f2, f3] {
                            bytes[offset] = u8::from(selected);
                        }
                    }
                }
                LegacySplineGeometry::Nurbs { points, radius_and_softbody_weight, .. } => {
                    for (bytes, point) in e.bytes_mut(record)?.chunks_exact_mut(stride).zip(points) {
                        for (i, &v) in point.iter().enumerate() {
                            write_float(bytes, vector + i * 4, v, endian);
                        }
                        write_float(bytes, radius, radius_and_softbody_weight, endian);
                        write_float(bytes, weight, radius_and_softbody_weight, endian);
                        bytes[f1] = u8::from(selected);
                    }
                }
            }
            e.ptr(spline, field, record.old)?;
            e.push(curve.key, "nurb", spline)?;
            if bezier {
                recalc_handles(e, spline)?;
            } else {
                recalc_knots(e, spline, "u")?;
                recalc_knots(e, spline, "v")?;
            }
            Ok(spline)
        })?;
        self.handle(key)
    }

    /// Store the exact parameter vector of an imported legacy NURBS curve.
    pub fn legacy_spline_custom_knots(&mut self, spline: Handle, knots: &[f32]) -> Result<()> {
        let value = self.value(spline)?;
        let expected = value.int("pntsu") + value.int("orderu");
        if value.ty() != "Nurb" || value.int("type") != NURBS || knots.len() as i64 != expected
            || knots.iter().any(|k| !k.is_finite()) || knots.windows(2).any(|k| k[0] > k[1])
        {
            return Err(ShimError::value("invalid custom NURBS knots"));
        }
        let old = value.ptr("knotsu");
        let flags = value.int("flagu");
        self.edit(|e| {
            let endian = e.file.header().endian;
            let data: Vec<_> = knots.iter().flat_map(|&v| floats_bytes(v, endian)).collect();
            let new = e.raw(spline.owner(), &data)?;
            e.ptr(spline.key, "knotsu", new.old)?;
            e.int(spline.key, "flagu", flags | 8)?;
            if old != 0 { e.delete(Key::data(spline.owner(), old))?; }
            Ok(())
        })
    }

    pub fn legacy_curve_new(&mut self, name: &str, kind: &str) -> Result<Handle> {
        let kind = match kind {
            "CURVE" => 2,
            "SURFACE" => 3,
            "FONT" => FONT,
            _ => return Err(ShimError::value("curve type is CURVE, SURFACE or FONT")),
        };
        let key = self.edit(|e| {
            let name = super::unique_name(e.file, Kind::Curve, name)?;
            let key = e.add_id(Kind::Curve, &name)?;
            init_curve(e, key, kind)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn legacy_spline_new(&mut self, curve: Handle, kind: &str) -> Result<Handle> {
        self.writable(curve)?;
        let v = self.value(curve)?;
        if v.ty() != "Curve" {
            return Err(ShimError::value("expected a Curve"));
        }
        let kind = enum_code(TYPES, kind)?;
        let (ru, rv) = (v.int("resolu"), v.int("resolv"));
        let key = self.edit(|e| {
            let n = e.add(curve.old(), "Nurb", 1)?;
            for (f, code) in [
                ("type", kind),
                ("pntsu", 1),
                ("pntsv", 1),
                ("orderu", 4),
                ("orderv", 4),
                ("resolu", ru),
                ("resolv", rv),
                ("flag", 1),
            ] {
                e.int(n, f, code)?;
            }
            let (field, ty) = point_storage(kind == BEZIER);
            let point = e.add(curve.old(), ty, 1)?;
            e.floats(point, "radius", &[1.])?;
            e.ptr(n, field, point.old)?;
            e.push(curve.key, "nurb", n)?;
            Ok(n)
        })?;
        self.handle(key)
    }

    /// `ed_dissolve_bez_segment`: before the `len` points from `first` are
    /// removed, refit the handles of their two neighbours to the removed shape.
    pub fn legacy_curve_fit_removed_span(&self,curve:Handle,spline:&mut LegacyEditSpline,first:usize,len:usize)->Result<()> {
        let count=spline.points.len();
        if spline.kind!=BEZIER || count<3 || len==0 || len>=count
            || spline.flags[0]&1==0 && (first==0||first+len>=count) {return Ok(());}
        let prev=(first+count-1)%count;
        let next=(first+len)%count;
        let [a,c]=[spline.points[prev],spline.points[next]];
        let steps=(self.value(curve)?.int("resolu")-1).max(1) as usize;
        let mut samples=Vec::with_capacity(steps*(len+1)+1);
        for segment in 0..=len {
            let p=spline.points[(prev+segment)%count];
            let q=spline.points[(prev+segment+1)%count];
            for j in 0..steps {
                let t=j as f32/steps as f32;
                let x=p.co.lerp(p.handles[1],t);
                let y=p.handles[1].lerp(q.handles[0],t);
                let z=q.handles[0].lerp(q.co,t);
                samples.push(x.lerp(y,t).lerp(y.lerp(z,t),t).to_array());
            }
        }
        samples.push(c.co.to_array());
        let tangents=[a.co-a.handles[1],c.handles[0]-c.co].map(|v|v.normalize_or_zero().to_array());
        let (handles,_)=crate::grease_pencil_curve_fit::fit_between(&samples,tangents)
            .ok_or_else(||ShimError::invalid("could not fit merged Bézier segment"))?;
        for (p,side,handle) in [(prev,1,handles[0]),(next,0,handles[1])] {
            let p=&mut spline.points[p];
            p.handles[side]=Vec3::from_array(handle);
            p.handle_types[side]=match p.handle_types[side]{0|3=>p.handle_types[side],2=>0,_=>3};
        }
        Ok(())
    }

    pub fn legacy_spline_remove(&mut self, curve: Handle, spline: Handle) -> Result<()> {
        self.writable(curve)?;
        if !self.collection_items(curve, "splines")?.contains(&spline) {
            return Err(ShimError::value("spline does not belong to this curve"));
        }
        self.edit(|e| delete_spline(e, curve.key, spline.key))
    }

    /// Append a copy of `source`'s record, without points, keeping settings the edit model omits.
    pub fn legacy_spline_fork(&mut self, curve: Handle, source: Handle) -> Result<Handle> {
        self.writable(curve)?;
        let key = self.edit(|e| {
            let bytes = e.bytes(source.key)?.to_vec();
            let key = e.add(curve.old(), "Nurb", 1)?;
            e.bytes_mut(key)?.copy_from_slice(&bytes);
            for field in ["next", "prev", "bp", "bezt", "knotsu", "knotsv"] {
                e.ptr(key, field, 0)?;
            }
            e.push(curve.key, "nurb", key)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    /// Put these splines of `curve` last, in this order.
    pub fn legacy_splines_reorder(&mut self, curve: Handle, order: &[Handle]) -> Result<()> {
        self.writable(curve)?;
        self.edit(|e| {
            for spline in order {
                e.unlink(curve.key, "nurb", spline.key)?;
                e.push(curve.key, "nurb", spline.key)?;
            }
            Ok(())
        })
    }

    pub fn legacy_spline_clear(&mut self, curve: Handle) -> Result<()> {
        self.writable(curve)?;
        let splines = self.collection_items(curve, "splines")?;
        self.edit(|e| {
            for spline in splines {
                delete_spline(e, curve.key, spline.key)?;
            }
            Ok(())
        })
    }

    pub fn legacy_spline_length(&self, spline: Handle, resolution: i32) -> Result<f32> {
        let v = self.value(spline)?;
        if v.ty() != "Nurb" || !(0..=1024).contains(&resolution) {
            return Err(ShimError::value("invalid spline length resolution"));
        }
        ba_blend::curves::spline_length(v, resolution)
            .ok_or_else(|| ShimError::range("spline length sample limit exceeded"))
    }

    pub fn legacy_point_count(&self, spline: Handle, bezier: bool) -> Result<usize> {
        let v = self.value(spline)?;
        if v.ty() != "Nurb" {
            return Err(ShimError::value("expected a spline"));
        }
        if (v.int("type") == BEZIER) != bezier {
            return Ok(0);
        }
        let count = v.int("pntsu").max(0) as usize;
        Ok(if bezier { count } else { count.saturating_mul(v.int("pntsv").max(0) as usize) })
    }

    pub fn legacy_points_add(
        &mut self,
        spline: Handle,
        bezier: bool,
        additional: usize,
    ) -> Result<()> {
        self.writable(spline)?;
        let n = self.value(spline)?;
        let count = self.legacy_point_count(spline, bezier)?;
        if (n.int("type") == BEZIER) != bezier || (!bezier && n.int("pntsv") != 1) {
            return Err(ShimError::value(
                "cannot add points to this spline collection",
            ));
        }
        if additional == 0 {
            return Ok(());
        }
        let size = count
            .checked_add(additional)
            .filter(|&n| n <= MAX_POINTS)
            .ok_or_else(|| ShimError::range("too many spline points"))?;
        let (field, ty) = point_storage(bezier);
        let old = n.ptr(field);
        self.edit(|e| {
            let (stride, _, radius) = point_layout(e, bezier)?;
            let old = Key::data(spline.owner(), old);
            let record = e.add(spline.owner(), ty, size)?;
            let bytes = e.bytes(old)?.to_vec();
            if bytes.len() != stride * count {
                return Err(ShimError::value("invalid spline point storage"));
            }
            let endian = e.file.header().endian;
            let dst = e.bytes_mut(record)?;
            dst[..bytes.len()].copy_from_slice(&bytes);
            for point in dst[bytes.len()..].chunks_exact_mut(stride) {
                write_float(point, radius, 1., endian);
            }
            e.ptr(spline.key, field, record.old)?;
            e.int(spline.key, "pntsu", size as i64)?;
            e.delete(old)?;
            recalc_knots(e, spline.key, "u")
        })
    }

    pub fn legacy_point_get(
        &self,
        spline: Handle,
        bezier: bool,
        index: usize,
        name: &str,
    ) -> Result<Value> {
        if index >= self.legacy_point_count(spline, bezier)? {
            return Err(ShimError::range("spline point index out of range"));
        }
        let v = self
            .value(spline)?
            .array(point_storage(bezier).0)
            .nth(index)
            .ok_or_else(|| ShimError::missing("missing spline point"))?;
        Ok(match point_field(bezier, name)? {
            PointField::Vector(offset, len) => {
                let mut vector = [0.0; 9];
                if bezier {
                    vector = v.floats::<9>("vec");
                } else {
                    vector[..4].copy_from_slice(&v.floats::<4>("vec"));
                }
                if len == 1 {
                    json!(vector[offset])
                } else {
                    json!(&vector[offset..offset + len])
                }
            }
            PointField::Float(f) => json!(v.float(if f=="tilt" {saved_field(v,"alfa","tilt")} else {f})),
            PointField::Handle(f) => {
                json!(HANDLES.get(v.int(f) as usize).copied().unwrap_or("ALIGNED"))
            }
            PointField::Bit(f) => json!(v.int(f) & 1 != 0),
            PointField::Hidden => json!(v.int("hide") != 0),
        })
    }

    pub fn legacy_point_set(
        &mut self,
        spline: Handle,
        bezier: bool,
        index: usize,
        name: &str,
        value: Value,
    ) -> Result<()> {
        self.writable(spline)?;
        if index >= self.legacy_point_count(spline, bezier)? {
            return Err(ShimError::range("spline point index out of range"));
        }
        let (field, ty) = point_storage(bezier);
        let addr = self.value(spline)?.ptr(field);
        let property = point_field(bezier, name)?;
        self.edit(|e| {
            let (stride, vec, _) = point_layout(e, bezier)?;
            let key = Key::data(spline.owner(), addr);
            let dna = e.file.dna();
            let endian = e.file.header().endian;
            let sdna = dna.find(ty).unwrap();
            let scalar = |v: &Value| {
                v.as_f64()
                    .map(|n| n as f32)
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| ShimError::value("expected a finite number"))
            };
            match property {
                PointField::Vector(offset, len) => {
                    let bytes = e.bytes_mut(key)?;
                    let start = index * stride + vec + offset * 4;
                    if len == 1 {
                        write_float(bytes, start, scalar(&value)?, endian);
                    } else {
                        let a = value
                            .as_array()
                            .filter(|v| v.len() == len)
                            .ok_or_else(|| ShimError::value("wrong spline point vector length"))?;
                        for (i, v) in a.iter().enumerate() {
                            write_float(bytes, start + i * 4, scalar(v)?, endian);
                        }
                    }
                }
                PointField::Float(f) => {
                    let offset = dna
                        .field(sdna, f)
                        .or_else(|| if f=="tilt" { dna.field(sdna,"alfa") } else {None})
                        .ok_or_else(|| ShimError::missing(name))?
                        .offset;
                    let n = scalar(&value)?;
                    write_float(e.bytes_mut(key)?, index * stride + offset, n, endian);
                }
                PointField::Handle(f) => {
                    let offset = dna
                        .field(sdna, f)
                        .ok_or_else(|| ShimError::missing(name))?
                        .offset;
                    let code = enum_code(HANDLES, value.as_str().unwrap_or_default())?;
                    e.bytes_mut(key)?[index * stride + offset] = code as u8;
                }
                PointField::Bit(f) => {
                    let offset = dna
                        .field(sdna, f)
                        .ok_or_else(|| ShimError::missing(name))?
                        .offset;
                    let bit = u8::from(
                        value
                            .as_bool()
                            .ok_or_else(|| ShimError::value("expected a boolean"))?,
                    );
                    let byte = &mut e.bytes_mut(key)?[index * stride + offset];
                    *byte = (*byte & !1) | bit;
                }
                PointField::Hidden => {
                    let field = dna
                        .field(sdna, "hide")
                        .ok_or_else(|| ShimError::missing(name))?;
                    let bit = u8::from(
                        value
                            .as_bool()
                            .ok_or_else(|| ShimError::value("expected a boolean"))?,
                    );
                    let start = index * stride + field.offset;
                    let bytes = &mut e.bytes_mut(key)?[start..start + field.size];
                    bytes.fill(0);
                    let i = if endian == Endian::Little {
                        0
                    } else {
                        bytes.len() - 1
                    };
                    bytes[i] = bit;
                }
            }
            if matches!(name, "co" | "handle_left_type" | "handle_right_type") {
                recalc_handles(e, spline.key)?;
            }
            Ok(())
        })
    }
}
