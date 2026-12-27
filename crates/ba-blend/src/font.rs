//! Text objects: fonts loaded as Blender loads them, laid out like
//! `vfont_to_curve` and evaluated as legacy curves.
//!
//! Glyph curves are filled character by character, so filled characters are
//! cached by their glyph and placement; editing a long text recomputes only the
//! characters that moved.

use crate::curves::{BPointData, BezData, CurveParams, NurbKind, NurbSpec, PieceUnit};
use crate::mesh::Mesh;
use crate::{Blend, Value};
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

mod bfont;
mod builtin;
mod coverage;
mod fallback;
mod glyph;
mod layout;
mod node_text;
mod woff;

pub use bfont::builtin_glyph_outline;
pub use node_text::{GlyphPlacement, GlyphPoint, NodeGlyph, NodeTextLayout, NodeTextSettings, node_text_layout};
use glyph::{Face, VChar};
use layout::{Faces, Layout, TextPath, TextSettings};

/// Cached vertices kept before entries from older evaluations are dropped.
const CACHE_VERTS: usize = 2_000_000;

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let b = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let b = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// FreeType-style family and style label for the first face in an SFNT, WOFF or WOFF2 file.
pub fn sfnt_display_name(data: &[u8]) -> Option<String> {
    let data: &[u8] = &woff::sfnt(data)?;
    let face = if data.get(..4)? == b"ttcf" {
        usize::try_from(u32_at(data, 12)?).ok()?
    } else { 0 };
    let header = data.get(face..)?;
    if !matches!(u32_at(header, 0)?, 0x0001_0000 | 0x7472_7565 | 0x4f54_544f) { return None; }
    let count = usize::from(u16_at(header, 4)?);
    let tables = header.get(12..12 + count * 16)?;
    let name = tables.chunks_exact(16).find(|row| row.get(..4) == Some(b"name"))?;
    let start = usize::try_from(u32_at(name, 8)?).ok()?;
    let len = usize::try_from(u32_at(name, 12)?).ok()?;
    let table = data.get(start..start.checked_add(len)?)?;
    let count = usize::from(u16_at(table, 2)?);
    let strings = usize::from(u16_at(table, 4)?);
    let records = table.get(6..6 + count * 12)?;
    let lookup = |ids: &[u16]| -> Option<String> {
        for &id in ids {
            let best = records.chunks_exact(12).filter_map(|row| {
                if u16_at(row, 6)? != id { return None; }
                let platform = u16_at(row, 0)?;
                let lang = u16_at(row, 4)?;
                let priority = match (platform,lang) {
                    (3,0x409) => 0, (0,_) => 1, (3,_) => 2, (1,0) => 3, _ => return None,
                };
                let start = strings + usize::from(u16_at(row, 10)?);
                let bytes = table.get(start..start+usize::from(u16_at(row, 8)?))?;
                Some((priority,platform,bytes))
            }).min_by_key(|r|r.0);
            if let Some((_,platform,bytes)) = best {
                let value=if platform==1 { std::str::from_utf8(bytes).ok().map(str::to_owned) }
                    else { String::from_utf16(&bytes.chunks_exact(2).map(|b|u16::from_be_bytes([b[0],b[1]])).collect::<Vec<_>>()).ok() };
                if let Some(value)=value.filter(|s| !s.is_empty()&&!s.contains('\0')) {return Some(value);}
            }
        }
        None
    };
    let family = lookup(&[16,1]);
    let style = lookup(&[17,2]);
    match (family,style) {
        (Some(family),Some(style)) => Some(format!("{family} {style}")),
        (Some(family),None) => Some(family),
        _ => lookup(&[4]),
    }
}

fn font_path(font: Value<'_>) -> &str {
    if font.field("filepath").is_some() { font.string("filepath") } else { font.string("name") }
}

fn is_builtin_font(font: Value<'_>) -> bool {
    matches!(font_path(font), "<builtin>" | ".Bfont")
}

fn packed_font<'a>(vfont: Value<'a>) -> Option<&'a [u8]> {
    if vfont.ty() != "VFont" {
        return None;
    }
    let packed = vfont.follow("packedfile")?;
    if packed.ty() != "PackedFile" {
        return None;
    }
    let size = usize::try_from(packed.int("size")).ok()?;
    if size == 0 {
        return None;
    }
    packed.data("data")?.get(..size)
}

pub fn text_path_scale(object:Option<&crate::scene::Mat4>, path:&crate::scene::Mat4)->Option<f32> {
    let dot=|a:[f32;4],b:[f32;4]|a[0]*b[0]+a[1]*b[1]+a[2]*b[2];
    let cross=|a:[f32;4],b:[f32;4]|[
        a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0], 0.,
    ];
    let mut x=path[0];
    if let Some(&[a,b,c,_])=object {
        let cofactors=[cross(b,c),cross(c,a),cross(a,b)];
        let determinant=dot(a,cofactors[0]);
        if !determinant.is_finite() || determinant==0. {return None;}
        // Blender uses the first column of path_world * inverse(text_world).
        let inverse_x=cofactors.map(|row|row[0]/determinant);
        x=std::array::from_fn(|axis| {
            path[0][axis]*inverse_x[0]+path[1][axis]*inverse_x[1]+path[2][axis]*inverse_x[2]
        });
    }
    let scale=dot(x,x).sqrt();
    (scale.is_finite() && scale>0.).then_some(scale)
}

fn path_scale_for_object(file:&Blend<'_>,old:u64,curve:Value<'_>)->Option<f32> {
    let path=file.object(curve.ptr("textoncurve"))?;
    let object=file.object(old);
    text_path_scale(object.as_ref().map(|ob|&ob.matrix_world),&path.matrix_world)
}

fn curve_value<'a>(file: &'a Blend<'_>, old: u64) -> Option<Value<'a>> {
    let value = file.get(old)?;
    if value.ty() == "Curve" {
        Some(value)
    } else if value.ty() == "Object" && value.int("type") == 4 {
        let data = value.ptr("data");
        let curve = file.get(data)?;
        (curve.ty() == "Curve").then_some(curve)
    } else {
        None
    }
}

/// The face of a `VFont`, parsed once per distinct font file. A file that
/// cannot be read draws placeholders, as in Blender.
fn load_face(font: Value<'_>, dir: Option<&std::path::Path>) -> Arc<Face> {
    static FACES: OnceLock<Mutex<FxHashMap<u128, Arc<Face>>>> = OnceLock::new();
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let bytes = match packed_font(font) {
        Some(bytes) => Some(std::borrow::Cow::Borrowed(bytes)),
        None => {
            if is_builtin_font(font) {
                return Face::builtin();
            }
            read_font_file(font, font_path(font), dir).map(std::borrow::Cow::Owned)
        }
    };
    let Some(bytes) = bytes else {
        return Face::missing();
    };
    let key = twox_hash::XxHash3_128::oneshot(&bytes);
    let faces = FACES.get_or_init(Mutex::default);
    if let Some(face) = faces.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return face.clone();
    }
    let face = woff::sfnt(&bytes)
        .and_then(|data| Face::new(Arc::from(&data[..]), NEXT_ID.fetch_add(1, Ordering::Relaxed)))
        .map_or_else(Face::missing, Arc::new);
    faces.lock().unwrap_or_else(|e| e.into_inner()).insert(key, face.clone());
    face
}

fn read_font_file(font: Value<'_>, raw: &str, dir: Option<&std::path::Path>) -> Option<Vec<u8>> {
    use std::path::Path;
    if raw.is_empty() {
        return None;
    }
    let resolve = |raw: &str, base: Option<&Path>| {
        if let Some(relative) = raw.strip_prefix("//") {
            Some(base?.join(relative))
        } else if Path::new(raw).is_absolute() {
            Some(Path::new(raw).to_path_buf())
        } else {
            Some(base?.join(raw))
        }
    };
    let library = font.follow("id.lib").and_then(|lib| resolve(lib.string("filepath"), dir));
    let path = resolve(raw, library.as_deref().and_then(Path::parent).or(dir))?.canonicalize().ok()?;
    if let Some(root) = font.file().root_bound()
        && !path.starts_with(root.canonicalize().ok()?)
    {
        return None;
    }
    std::fs::read(path).ok()
}

/// Regular, bold, italic and bold italic faces; unset styles use the regular.
fn load_faces(curve: Value<'_>, dir: Option<&std::path::Path>) -> Faces {
    let regular = curve.follow("vfont").map_or_else(Face::builtin, |f| load_face(f, dir));
    let style = |field: &str| curve.follow(field).map_or_else(|| regular.clone(), |f| load_face(f, dir));
    Faces([regular.clone(), style("vfontb"), style("vfonti"), style("vfontbi")])
}

fn read_text(curve: Value<'_>) -> Option<Vec<char>> {
    let bytes = curve.data("str")?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = std::str::from_utf8(&bytes[..end]).ok()?;
    let limit = usize::try_from(curve.int("len_char32")).ok().filter(|&n| n > 0).unwrap_or(usize::MAX);
    Some(text.chars().take(limit).collect())
}

/// A text object's settings, faces and layout.
struct Text {
    settings: TextSettings,
    faces: Faces,
    placeholders: [Arc<VChar>; 2],
    layout: Layout,
}

impl Text {
    fn new(curve: Value<'_>, dir: Option<&std::path::Path>, path_scale: f32) -> Option<Self> {
        let settings = TextSettings::read(curve, read_text(curve)?)?;
        let faces = load_faces(curve, dir);
        let placeholders = layout::placeholders(faces.primary_metrics());
        let path = curve
            .follow("textoncurve")
            .and_then(|o| o.follow("data"))
            .and_then(crate::curves::font_path)
            .map(|(points, cyclic)| TextPath { points, cyclic, scale: path_scale });
        let layout = Layout::new(&settings, &faces, &placeholders, path.as_ref());
        Some(Self { settings, faces, placeholders, layout })
    }

    /// The characters that get geometry, with the glyph each draws.
    fn drawn(&self, truncate: bool) -> impl Iterator<Item = (usize, char)> + '_ {
        self.settings
            .text
            .iter()
            .enumerate()
            .take_while(move |&(i, _)| !(truncate && self.layout.chars[i].overflow))
            .map(|(i, &ch)| {
                let upper = if self.layout.chars[i].smallcaps {
                    ch.to_uppercase().next().unwrap_or(ch)
                } else {
                    ch
                };
                (i, upper)
            })
            .filter(|&(_, ch)| ch != '\n')
    }

    /// The contours of character `i`, transformed like `vfont_char_build_impl`.
    fn glyph_nurbs(&self, i: usize, vchar: &VChar, resolution: i32, out: &mut Vec<NurbSpec>) {
        let info = self.settings.info[i];
        let pos = self.layout.chars[i];
        let fsize = self.layout.font_size;
        let shear = self.settings.shear;
        let (sin, cos) = pos.rotate.sin_cos();
        let smallcaps = pos.smallcaps.then_some(self.settings.smallcaps_scale);
        let mat_nr = info.mat_nr.clamp(0, i64::from(i16::MAX)) as i32;
        for contour in &vchar.contours {
            if contour.len() < 2 {
                continue;
            }
            let points: Vec<BezData> = contour
                .iter()
                .map(|b| {
                    let mut b = *b;
                    for v in &mut b.vec {
                        if shear != 0.0 {
                            v[0] += shear * v[1];
                        }
                        if pos.rotate != 0.0 {
                            let x = v[0];
                            v[0] = cos * x + sin * v[1];
                            v[1] = -sin * x + cos * v[1];
                        }
                        if let Some(scale) = smallcaps {
                            v[0] *= scale;
                            v[1] *= scale;
                        }
                        v[0] = (v[0] + pos.offset[0]) * fsize;
                        v[1] = (v[1] + pos.offset[1]) * fsize;
                    }
                    b
                })
                .collect();
            out.push(NurbSpec {
                pntsu: points.len(),
                kind: NurbKind::Bezier(points),
                resolution,
                mat_nr,
                flag: 1,
                cyclic: true,
                tilt_interp: 0,
                radius_interp: 0,
                charidx: i as i32,
            });
        }
    }

    /// Underline rectangles by character, welded to their neighbours.
    fn underlines(&self, truncate: bool) -> Vec<(usize, [[f32; 2]; 4], i32)> {
        let mut out: Vec<(usize, [[f32; 2]; 4], i32)> = Vec::new();
        let mut previous: Option<usize> = None;
        let text = &self.settings.text;
        let chars = &self.layout.chars;
        let fsize = self.layout.font_size;
        for (i, ch) in self.drawn(truncate) {
            let info = self.settings.info[i];
            if info.flag & layout::UNDERLINE == 0 {
                continue;
            }
            let pos = chars[i];
            let width = layout::character(&self.faces, info.flag, ch, &self.placeholders).width;
            let width = if pos.smallcaps { width * self.settings.smallcaps_scale } else { width };
            let spacing = self.settings.spacing();
            let mut overlap = 0.0;
            if i + 1 < text.len()
                && text[i + 1] != '\n'
                && (text[i + 1] != ' ' || self.settings.info[i + 1].flag & layout::UNDERLINE != 0)
                && !chars[i + 1].is_wrap()
            {
                overlap = if spacing < 1.0 { (spacing - 1.0) * width } else { 0.5 * spacing - 0.5 };
            }
            let width = (width * (1.0 + (info.kern / 40.0))) + overlap;
            let xmin = pos.offset[0];
            let xmax = xmin + width;
            let ymin = pos.offset[1];
            let ymax = ymin - self.settings.ulheight;
            let yofs = self.settings.ulpos - 0.05;
            let mut rect = [[xmin, ymax + yofs], [xmax, ymax + yofs], [xmax, ymin + yofs], [xmin, ymin + yofs]];
            if pos.rotate != 0.0 {
                let (si, co) = pos.rotate.sin_cos();
                for p in &mut rect {
                    let (x, y) = (p[0] - xmin, p[1] - ymin);
                    *p = [(co * x + si * y) + xmin, (-si * x + co * y) + ymin];
                }
            }
            for p in &mut rect {
                *p = p.map(|v| v * fsize);
            }
            if previous.is_some_and(|j| j + 1 == i && chars[j].line == pos.line)
                && let Some((_, last, _)) = out.last_mut()
            {
                for (a, b) in [(1, 0), (2, 3)] {
                    for axis in 0..2 {
                        let mid = (f64::from(last[a][axis]) * 0.5 + f64::from(rect[b][axis] * 0.5)) as f32;
                        last[a][axis] = mid;
                        rect[b][axis] = mid;
                    }
                }
            }
            let mat_nr = info.mat_nr.clamp(0, i64::from(i16::MAX)) as i32;
            out.push((i, rect, mat_nr));
            previous = Some(i);
        }
        out
    }
}

fn underline_nurb(rect: [[f32; 2]; 4], mat_nr: i32, charidx: usize, resolution: i32) -> NurbSpec {
    NurbSpec {
        kind: NurbKind::Poly(
            rect.iter()
                .map(|&[x, y]| BPointData { vec: [x, y, 0.0, 1.0], tilt: 0.0, radius: 1.0 })
                .collect(),
        ),
        pntsu: 4,
        resolution,
        mat_nr,
        flag: 0,
        cyclic: true,
        tilt_interp: 0,
        radius_interp: 0,
        charidx: charidx as i32,
    }
}

/// Everything that determines one character group's geometry.
#[derive(Clone, PartialEq, Eq, Hash)]
struct UnitKey {
    params: u64,
    glyph: Option<GlyphKey>,
    underline: Option<([u32; 8], i32, u32)>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct GlyphKey {
    face: u64,
    ch: char,
    offset: [u32; 2],
    rotate: u32,
    smallcaps: u32,
    fsize: u32,
    shear: u32,
    mat_nr: i64,
    metrics: [u32; 2],
    resolution: i32,
}

#[derive(Default)]
struct UnitCache {
    units: FxHashMap<UnitKey, (Arc<PieceUnit>, u64)>,
    verts: usize,
    generation: u64,
}

struct PendingUnit {
    charidx: i32,
    glyph: Option<(usize, char, Arc<VChar>)>,
    underline: Option<([[f32; 2]; 4], i32)>,
    /// Display order index of each spline of the group.
    order: Vec<usize>,
}

/// Tessellate a text object into a mesh. `old` may be a `Curve` (FONT) ID
/// block or an `Object` whose data is one.
pub fn tessellate(file:&Blend<'_>,old:u64,dir:Option<&std::path::Path>,path_scale:Option<f32>)->Option<Mesh> {
    let curve = curve_value(file, old)?;
    let render = file.evaluation() == crate::scene::InstanceMode::Render;
    let params = CurveParams::read(file, curve, render)?;
    let path_scale = path_scale.or_else(|| path_scale_for_object(file, old, curve)).unwrap_or(1.0);
    let text = Text::new(curve, dir, path_scale)?;
    let truncate = text.settings.overflow == layout::OVERFLOW_TRUNCATE
        && !file.get(old).is_some_and(|v| v.ty() == "Object" && v.int("mode") & 1 != 0);
    let resolution = if render && curve.int("resolu_ren") != 0 { curve.int("resolu_ren") } else { curve.int("resolu") };
    let resolution = i32::try_from(resolution.max(1)).ok()?;
    let mut mesh = build(&text, &params, truncate, resolution)?;
    crate::curves::clamp_materials(curve, &mut mesh);
    mesh.old = old;
    mesh.name = curve.id_name().to_owned();
    Some(mesh)
}

fn build(text: &Text, params: &CurveParams, truncate: bool, resolution: i32) -> Option<Mesh> {
    static CACHE: OnceLock<Mutex<UnitCache>> = OnceLock::new();
    let underlines = text.underlines(truncate);
    let drawn: Vec<(usize, char)> = text.drawn(truncate).collect();
    // Splines are in display order: each character's contours, then its underline.
    let mut unit_of: FxHashMap<i32, usize> = FxHashMap::default();
    let mut glyphs = FxHashMap::default();
    let mut units: Vec<PendingUnit> = Vec::with_capacity(drawn.len());
    let mut next_underline = 0;
    let mut order = 0;
    let mut unit = |units: &mut Vec<PendingUnit>, charidx: i32| {
        *unit_of.entry(charidx).or_insert_with(|| {
            units.push(PendingUnit { charidx, glyph: None, underline: None, order: Vec::new() });
            units.len() - 1
        })
    };
    for &(i, ch) in &drawn {
        let info = text.settings.info[i];
        if ch as u32 >= 32 {
            let (glyph, contours) = glyphs.entry((Faces::index(info.flag), ch)).or_insert_with(|| {
                let glyph = layout::character(&text.faces, info.flag, ch, &text.placeholders);
                let contours = glyph.contours.iter().filter(|c| c.len() >= 2).count();
                (glyph, contours)
            });
            if *contours > 0 {
                let at = unit(&mut units, i as i32);
                units[at].glyph = Some((i, ch, glyph.clone()));
                units[at].order.extend(order..order + *contours);
                order += *contours;
            }
        }
        if underlines.get(next_underline).is_some_and(|u| u.0 == i) {
            let (_, rect, mat_nr) = underlines[next_underline];
            next_underline += 1;
            let charidx = i as i32 + 1000;
            let at = unit(&mut units, charidx);
            units[at].underline = Some((rect, mat_nr));
            units[at].order.insert(0, order);
            order += 1;
        }
    }

    let fingerprint = params.fingerprint();
    let primary = text.faces.primary_metrics();
    let keys: Vec<UnitKey> = units
        .iter()
        .map(|u| UnitKey {
            params: fingerprint,
            glyph: u.glyph.as_ref().map(|&(i, ch, _)| {
                let info = text.settings.info[i];
                let pos = text.layout.chars[i];
                GlyphKey {
                    face: text.faces.face(info.flag).id,
                    ch,
                    offset: pos.offset.map(f32::to_bits),
                    rotate: pos.rotate.to_bits(),
                    smallcaps: if pos.smallcaps { text.settings.smallcaps_scale.to_bits() } else { 0 },
                    fsize: text.layout.font_size.to_bits(),
                    shear: text.settings.shear.to_bits(),
                    mat_nr: info.mat_nr,
                    metrics: [primary.ascend_ratio.to_bits(), primary.em_ratio.to_bits()],
                    resolution,
                }
            }),
            underline: u.underline.map(|(rect, mat_nr)| {
                (std::array::from_fn(|k| rect[k / 2][k % 2].to_bits()), mat_nr, resolution as u32)
            }),
        })
        .collect();

    let cache = CACHE.get_or_init(Mutex::default);
    let mut found: Vec<Option<Arc<PieceUnit>>> = {
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.generation += 1;
        let generation = cache.generation;
        keys.iter()
            .map(|k| {
                cache.units.get_mut(k).map(|entry| {
                    entry.1 = generation;
                    entry.0.clone()
                })
            })
            .collect()
    };
    use rayon::prelude::*;
    let glyph_fills = crate::curves::GlyphFillCache::default();
    let made: Vec<(usize, Option<Arc<PieceUnit>>)> = (0..units.len())
        .into_par_iter()
        .filter(|&u| found[u].is_none())
        .map(|u| {
            let pending = &units[u];
            let mut nurbs = Vec::new();
            if let Some((rect, mat_nr)) = pending.underline {
                nurbs.push(underline_nurb(rect, mat_nr, pending.charidx as usize, resolution));
            }
            if let Some((i, _, glyph)) = &pending.glyph {
                text.glyph_nurbs(*i, glyph, resolution, &mut nurbs);
            }
            (u, PieceUnit::evaluate_text(&nurbs, params, &glyph_fills).map(Arc::new))
        })
        .collect();
    {
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        let generation = cache.generation;
        for (u, unit) in made {
            let unit = unit?;
            cache.verts += unit.vertex_count();
            if let Some((old, _)) = cache.units.insert(keys[u].clone(), (unit.clone(), generation)) {
                cache.verts -= old.vertex_count();
            }
            found[u] = Some(unit);
        }
        // Keep other texts' characters only while they are small next to the
        // ones in use, so that retyped text does not accumulate.
        let used: usize = found.iter().flatten().map(|u| u.vertex_count()).sum();
        if cache.verts > (2 * used).max(CACHE_VERTS) {
            cache.units.retain(|_, entry| entry.1 == generation);
            cache.verts = cache.units.values().map(|e| e.0.vertex_count()).sum();
        }
    }
    let parts: Vec<(i32, &PieceUnit, &[usize])> = units
        .iter()
        .zip(&found)
        .map(|(u, unit)| Some((u.charidx, unit.as_deref()?, u.order.as_slice())))
        .collect::<Option<_>>()?;
    crate::curves::compose_units(&parts, params.fill.cdt)
}

pub struct TextBezierPoint {
    pub vectors: [[f32;3];3],
    pub vector_left: bool,
    pub vector_right: bool,
}

/// The splines Blender's `Object.to_curve` gives for a text object.
pub fn text_splines(curve: Value<'_>, dir: Option<&std::path::Path>) -> Option<Vec<Vec<TextBezierPoint>>> {
    let text = Text::new(curve, dir, 1.0)?;
    let underlines = text.underlines(false);
    let mut next_underline = 0;
    let mut nurbs = Vec::new();
    for (i, ch) in text.drawn(false) {
        if ch as u32 >= 32 {
            let glyph = layout::character(&text.faces, text.settings.info[i].flag, ch, &text.placeholders);
            text.glyph_nurbs(i, &glyph, 1, &mut nurbs);
        }
        if underlines.get(next_underline).is_some_and(|u| u.0 == i) {
            let (_, rect, mat_nr) = underlines[next_underline];
            next_underline += 1;
            nurbs.push(underline_nurb(rect, mat_nr, i + 1000, 1));
        }
    }
    Some(
        nurbs
            .iter()
            .map(|n| match &n.kind {
                NurbKind::Bezier(points) => points
                    .iter()
                    .map(|p| TextBezierPoint {
                        vectors: p.vec,
                        vector_left: p.h1 == 2,
                        vector_right: p.h2 == 2,
                    })
                    .collect(),
                NurbKind::Poly(points) | NurbKind::Nurbs { points, .. } => points
                    .iter()
                    .map(|p| {
                        let co = [p.vec[0], p.vec[1], p.vec[2]];
                        TextBezierPoint { vectors: [co; 3], vector_left: true, vector_right: true }
                    })
                    .collect(),
            })
            .collect(),
    )
}

/// The splines of a text object using the built-in font.
pub fn builtin_text_splines(curve: Value<'_>) -> Option<Vec<Vec<TextBezierPoint>>> {
    let font = curve.follow("vfont")?;
    if !is_builtin_font(font) || packed_font(font).is_some() {
        return None;
    }
    text_splines(curve, None)
}

/// Resolve a pointer gesture against a single set of evaluated insertion positions.
pub fn text_selection(curve:Value<'_>, points:&[[f32;2]], path_scale:f32, dir:Option<&std::path::Path>)->Option<Vec<usize>>{
    let text=Text::new(curve,dir,path_scale)?;
    points.iter().map(|&point|text.layout.cursor(&text.settings.text,point)).collect()
}

pub fn text_cursor_move(curve:Value<'_>,index:usize,step:i32,line_end:bool,dir:Option<&std::path::Path>)->Option<usize>{
    Text::new(curve,dir,1.)?.layout.move_cursor(index,step,line_end)
}
