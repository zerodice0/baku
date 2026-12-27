//! Rasterize Grease Pencil in camera space and merge its premultiplied layer buffers
//! before display color management. The Cycles graph never contains ink geometry.
use super::{Camera, NativeEngine, Projection, RenderOutput, Result, Snapshot, snapshot_camera};
use crate::blend_bridge::{BlendSidecar, grease_nodes};
use crate::dom::grease_pencil_splines::Spline;
use crate::preview_raster::Frame;
use ba_blend::{Blend, Value, grease_pencil as gp};
use glam::{EulerRot, Mat4, Quat, Vec2, Vec3, Vec4};
use std::{borrow::Cow, collections::HashMap, sync::Arc};

#[path = "grease_pencil_build.rs"]
mod build;
#[path = "grease_pencil_deform.rs"]
mod deform;
#[path = "grease_pencil_evaluated.rs"]
mod evaluated;
#[path = "grease_pencil_fill.rs"]
mod fill;
#[path = "grease_pencil_fx.rs"]
mod fx;
#[path = "grease_pencil_influence.rs"]
pub(crate) mod influence;
#[path = "grease_pencil_lights.rs"]
mod lights;
#[path = "grease_pencil_lineart.rs"]
pub(in crate::dom) mod lineart;
#[path = "grease_pencil_material.rs"]
pub(in crate::dom) mod material;
#[path = "grease_pencil_modifiers.rs"]
mod modifiers;
#[path = "grease_pencil_stamps.rs"]
mod stamps;
#[path = "grease_pencil_time.rs"]
mod time;
pub(crate) use time::{evaluated_keys,node_input_frame,node_input_modifier_layers};
#[path = "grease_pencil_topology.rs"]
mod topology;
pub(in crate::dom) use evaluated::{drawing as evaluated_drawing,layer_drawings as evaluated_layer_drawings};

#[derive(Clone)]
pub(in crate::dom) struct Point {
    xyz: Vec3,
    radius: f32,
    opacity: f32,
    color: Vec4,
    rotation: f32,
    miter: f32,
    u: f32,
    time: f32,
    origin: evaluated::Origin,
    weights: Vec<(usize, f32)>,
}
impl Point {
    fn mix(&self, other: &Self, t: f32) -> Self {
        if t == 0. {
            return self.clone();
        }
        if t == 1. {
            return other.clone();
        }
        let mut weights = Vec::new();
        let mut a = self.weights.iter().peekable();
        let mut b = other.weights.iter().peekable();
        loop {
            match (a.peek(), b.peek()) {
                (Some(&&(i, w)), Some(&&(j, v))) if i == j => {
                    weights.push((i, w + (v - w) * t));
                    a.next();
                    b.next();
                }
                (Some(&&(i, w)), Some(&&(j, _))) if i < j => {
                    weights.push((i, w * (1. - t)));
                    a.next();
                }
                (_, Some(&&(j, v))) => {
                    weights.push((j, v * t));
                    b.next();
                }
                (Some(&&(i, w)), None) => {
                    weights.push((i, w * (1. - t)));
                    a.next();
                }
                (None, None) => break,
            }
        }
        Self {
            xyz: self.xyz.lerp(other.xyz, t),
            radius: self.radius + (other.radius - self.radius) * t,
            opacity: self.opacity + (other.opacity - self.opacity) * t,
            color: self.color.lerp(other.color, t),
            rotation: self.rotation + (other.rotation - self.rotation) * t,
            miter: 0.,
            u: self.u + (other.u - self.u) * t,
            time: self.time + (other.time - self.time) * t,
            origin: self.origin.mix(&other.origin, t),
            weights,
        }
    }
}
#[derive(Clone)]
pub(in crate::dom) struct Stroke {
    points: Vec<Point>,
    material_index: i32,
    fill_id: i32,
    spline: Spline,
    cyclic: bool,
    hidden: bool,
    shape: i64,
    placement: stamps::Placement,
    random: stamps::Random,
    cap: [bool; 2],
    softness: f32,
    aspect: f32,
    fill: Vec4,
    line: Vec4,
    fill_vertex: Vec4,
    fill_opacity: f32,
    hide_material: bool,
    hold: [bool; 2],
    fill_texture: Option<Arc<material::Texture>>,
    line_texture: Option<Arc<material::Texture>>,
    fill_uv_rotation: f32,
    fill_uv_offset: Vec2,
    fill_uv_scale: Vec2,
    u_scale: f32,
    u_translation: f32,
    closing_u: f32,
    alignment: i64,
    alignment_rotation: f32,
    object_screen_x: Vec2,
    overlap: bool,
    init_time: f32,
    source_curve: usize,
}
impl Stroke {
    fn set_material(
        &mut self,
        slot: i32,
        mats: &[Option<Value<'_>>],
        textures: &[[Option<Arc<material::Texture>>; 2]],
    ) {
        self.material_index = slot;
        let i = slot.max(0) as usize;
        let mat = mats.get(i).copied().flatten();
        let flag = mat.map_or(0, |m| m.int("flag"));
        [self.line_texture, self.fill_texture] = textures.get(i).cloned().unwrap_or_default();
        self.line = mat.map_or(Vec4::W, |m| vec4(m, "stroke_rgba"));
        self.fill = mat.map_or(Vec4::W, |m| vec4(m, "fill_rgba"));
        self.shape = mat.map_or(0, |m| m.int("mode"));
        self.placement = stamps::Placement::read(mat);
        self.random = stamps::Random::read(mat);
        self.hide_material = flag & 2 != 0;
        self.hold = [flag & 8192 != 0, flag & 16384 != 0];
        self.overlap = flag & 4096 != 0;
        self.alignment = mat.map_or(0, |m| m.int("alignment_mode"));
        self.alignment_rotation = mat.map_or(0., |m| m.float("alignment_rotation"));
    }
}
#[derive(Clone, Copy)]
struct Pixel {
    rgba: Vec4,
    z: f32,
    knockout: f32,
}
impl Default for Pixel {
    fn default() -> Self {
        Self {
            rgba: Vec4::ZERO,
            z: f32::INFINITY,
            knockout: 0.,
        }
    }
}
struct InkLayer<'a> {
    name: Cow<'a, str>,
    opacity: f32,
    mode: i64,
    masks: Vec<(&'a str, bool)>,
    strokes: Vec<Stroke>,
    fills: HashMap<usize, Vec<[fill::Vertex; 3]>>,
    use_lights: bool,
}
struct InkObject<'a> {
    layers: Vec<InkLayer<'a>>,
    effects: Vec<fx::Effect<'a>>,
    order3d: bool,
    in_front: bool,
    depth: f32,
    normal: Vec3,
}

fn vec4(v: Value<'_>, name: &str) -> Vec4 {
    Vec4::from_array(v.floats(name))
}
fn rgb_mix(a: Vec4, b: Vec4) -> Vec4 {
    a.truncate()
        .lerp(b.truncate(), b.w.clamp(0., 1.))
        .extend(a.w)
}
pub(in crate::dom) fn record_transform(v: Value<'_>, loc: &str, rot: &str, scale: &str) -> Mat4 {
    let [x, y, z] = v.floats(rot);
    Mat4::from_scale_rotation_translation(
        Vec3::from_array(v.floats(scale)),
        Quat::from_euler(EulerRot::XYZ, x, y, z),
        Vec3::from_array(v.floats(loc)),
    )
}
pub(in crate::dom) fn entity_matrix(
    side: &BlendSidecar,
    snapshot: &Snapshot,
    old: u64,
) -> Option<Mat4> {
    let b = snapshot.entity(side.gp_object_id(old))?.transform;
    Some(Mat4::from_cols_array(&[
        b[0], b[4], b[8], 0., b[1], b[5], b[9], 0., b[2], b[6], b[10], 0., b[3], b[7], b[11], 1.,
    ]))
}

#[derive(Clone, Copy)]
struct Project {
    view: Mat4,
    inverse_view: Mat4,
    half: Vec2,
    scale: Vec2,
    shift: Vec2,
    near: f32,
    far: f32,
    perspective: bool,
    radius_scale: f32,
}
impl Project {
    fn new(cam: Camera, w: usize, h: usize) -> Self {
        let (extent, perspective) = match cam.projection {
            Projection::Perspective { vertical_fov } => ((0.5 * vertical_fov).tan(), true),
            Projection::Orthographic { height } => (0.5 * height, false),
        };
        let aspect = w as f32 * cam.pixel_aspect / h as f32;
        let half = Vec2::new(w as f32, h as f32) * 0.5;
        let view = Mat4::look_at_rh(cam.eye, cam.target, cam.up);
        Self {
            view,
            inverse_view: view.inverse(),
            half,
            scale: Vec2::new(1. / (extent * aspect), 1. / extent),
            shift: cam.shift * 2.,
            near: cam.near,
            far: cam.far,
            perspective,
            radius_scale: half.y / extent,
        }
    }
    fn coordinate(self, p: Vec3) -> Vec3 {
        let view = self.view.transform_point3(p);
        let z = -view.z;
        let w = if self.perspective {
            z.max(self.near)
        } else {
            1.
        };
        let projected = view.truncate() * self.scale / w - self.shift;
        ((Vec2::ONE + Vec2::new(projected.x, -projected.y)) * self.half).extend(z)
    }
    fn project(self, p: &mut Point) {
        p.xyz = self.coordinate(p.xyz);
        let w = if self.perspective {
            p.xyz.z.max(self.near)
        } else {
            1.
        };
        p.radius = (p.radius * self.radius_scale / w).clamp(0., 32768.);
    }
    fn unproject(self, p: Vec3) -> Vec3 {
        let s = p.truncate() / self.half - Vec2::ONE;
        let xy = (Vec2::new(s.x, -s.y) + self.shift) / self.scale;
        let xy = if self.perspective {
            xy * p.z.max(self.near)
        } else {
            xy
        };
        self.inverse_view.transform_point3(xy.extend(-p.z))
    }
}
#[derive(Clone, Default)]
struct Drawing {
    curves: Vec<Stroke>,
    has_weights: bool,
}

#[derive(Default)]
pub(in crate::dom) struct DrawingCache {
    revision: u64,
    records: usize,
    drawings: HashMap<(u64, u64, bool), Drawing>,
}

impl DrawingCache {
    fn get_or_decode(
        &mut self,
        revision: u64,
        owner: Value<'_>,
        drawing: Value<'_>,
        groups: usize,
        decode: impl FnOnce() -> Option<Drawing>,
    ) -> Option<Drawing> {
        // Animated data can change within an authored revision. Cache only
        // drawings that are immutable across frame evaluations.
        if owner.ptr("adt") != 0 || owner.ptr("id.lib") != 0 {
            return decode();
        }
        if revision != self.revision {
            *self = Self { revision, ..Self::default() };
        }
        let key = (owner.old(), drawing.old(), groups != 0);
        if let Some(strokes) = self.drawings.get(&key) {
            return Some(strokes.clone());
        }
        let strokes = decode()?;
        let size = strokes.curves.iter().map(|s| s.points.len() + 1).sum::<usize>();
        const MAX_RECORDS: usize = 256 * 1024;
        if size <= MAX_RECORDS {
            if self.drawings.len() >= 64 || self.records + size > MAX_RECORDS {
                self.drawings.clear();
                self.records = 0;
            }
            self.records += size;
            self.drawings.insert(key, strokes.clone());
        }
        Some(strokes)
    }
}

#[derive(Clone, Copy)]
enum DrawingColumn<'a> {
    Authored(gp::Attribute<'a>),
    Evaluated(grease_nodes::InkColumn<'a>),
}

impl DrawingColumn<'_> {
    fn int(self, index: usize) -> Option<i32> {
        match self { Self::Authored(a) => a.int(index), Self::Evaluated(a) => a.int(index) }
    }

    fn float<const N: usize>(self, index: usize) -> Option<[f32; N]> {
        match self { Self::Authored(a) => a.float(index), Self::Evaluated(a) => a.float(index) }
    }
}

fn strokes(v: Value<'_>, layer: Option<Value<'_>>, groups: usize) -> Option<Drawing> {
    let mut weight_vertices = layer.into_iter().flat_map(|data| data.array("data"));
    let offsets = gp::offsets(v)?;
    if offsets.len() == 1 { return Some(Drawing::default()); }
    let attr = |name: &'static str| gp::attr(v, gp::GEOMETRY, name);
    let position = attr("position")?;
    let color = [attr("vertex_color"), attr("fill_color")];
    let cyclic = attr("cyclic");
    let curves = decode_strokes(&offsets[1..], |name| attr(name).map(DrawingColumn::Authored),
        |k| position.float(k).unwrap_or_default(),
        |fill, k| color[usize::from(fill)].and_then(|a| a.color(k)),
        |k| cyclic.and_then(|a| a.int(k)).is_some_and(|v| v != 0),
        |curve, _| Spline::read(v, curve, &offsets),
        |_| weight_vertices.next().map(|v| {
            let mut a: Vec<_> = v.array("dw")
                .take(v.int("totweight").clamp(0, groups as i64) as usize)
                .filter_map(|w| {
                    let i = usize::try_from(w.int("def_nr")).ok()?;
                    let x = w.float("weight");
                    (i < groups && x.is_finite() && x > 0.).then_some((i, x))
                }).collect();
            a.sort_unstable_by_key(|x| x.0);
            a
        }).unwrap_or_default()
    );
    Some(Drawing { curves, has_weights: layer.is_some() })
}

fn evaluated_strokes(drawing: grease_nodes::InkDrawingView<'_>) -> Vec<Stroke> {
    let weights = drawing.column("nurbs_weight");
    decode_strokes(drawing.ends(), |name| drawing.column(name).map(DrawingColumn::Evaluated),
        |i| drawing.positions()[i], |fill, i| drawing.color(fill, i), |i| drawing.cyclic(i),
        |i, range| Spline::read_columns(i, range,
            |name, j, default| {
                if name == "cyclic" { i32::from(drawing.cyclic(j)) }
                else { drawing.column(name).and_then(|a| a.int(j)).unwrap_or(default) }
            },
            |name, j| drawing.column(name)?.float(j),
            weights.map(|a| move |j| a.float::<1>(j).map_or(1., |w| w[0])),
            |_, _| drawing.knots(i).map(<[f32]>::to_vec),
        ),
        |_| Vec::new(),
    )
}

fn decode_strokes<'a>(
    ends: &[usize], attr: impl Fn(&'static str) -> Option<DrawingColumn<'a>>,
    position: impl Fn(usize) -> [f32; 3], color: impl Fn(bool, usize) -> Option<[f32; 4]>,
    cyclic: impl Fn(usize) -> bool,
    spline: impl Fn(usize, std::ops::Range<usize>) -> Spline,
    mut weights: impl FnMut(usize) -> Vec<(usize, f32)>,
) -> Vec<Stroke> {
    let radius = attr("radius");
    let opacity = attr("opacity");
    let rotation = attr("rotation");
    let material = attr("material_index");
    let fill_id = attr("fill_id");
    let fill_opacity = attr("fill_opacity");
    let hide = attr("hide_stroke");
    let guides = attr(".is_fill_guide");
    let softness = attr("softness");
    let aspect = attr("aspect_ratio");
    let start_cap = attr("start_cap");
    let end_cap = attr("end_cap");
    let miter = attr("miter_angle");
    let time = attr("delta_time");
    let init_time = attr("init_time");
    let uv_rotation = attr("uv_rotation");
    let uv_scale = attr("uv_scale");
    let uv_translation = attr("uv_translation");
    let u_scale = attr("u_scale");
    let u_translation = attr("u_translation");
    let i = |a: Option<DrawingColumn<'_>>, idx, default| a.and_then(|a| a.int(idx)).unwrap_or(default);
    let f = |a: Option<DrawingColumn<'_>>, idx, default| {
        a.and_then(|a| a.float::<1>(idx)).map_or(default, |x| x[0])
    };
    let mut start = 0;
    ends.iter().enumerate().filter_map(|(j, &end)| {
                let range = std::mem::replace(&mut start, end)..end;
                if range.is_empty() { return None; }
                let material_index = i(material, j, 0);
                let points = range.clone().map(|k| Point {
                    xyz: Vec3::from_array(position(k)),
                    radius: f(radius, k, 0.01),
                    opacity: f(opacity, k, 1.),
                    color: Vec4::from_array(color(false, k).unwrap_or([0.; 4])),
                    rotation: f(rotation, k, 0.),
                    miter: f(miter, k, 0.),
                    u: 0.,
                    time: f(time, k, 0.),
                    origin: evaluated::Origin::None,
                    weights: weights(k),
                }).collect();
                Some(Stroke {
                    points,
                    material_index,
                    fill_id: if i(guides, j, 0) == 0 { i(fill_id, j, 0) } else { 0 },
                    spline: spline(j, range),
                    cyclic: cyclic(j),
                    hidden: i(hide, j, 0) != 0 && i(guides, j, 0) == 0,
                    shape: 0,
                    placement: stamps::Placement::Points,
                    random: stamps::Random::default(),
                    cap: [i(start_cap, j, 0) == 0, i(end_cap, j, 0) == 0],
                    softness: f(softness, j, 0.),
                    aspect: f(aspect, j, 1.),
                    fill: Vec4::W,
                    line: Vec4::W,
                    fill_vertex: Vec4::from_array(color(true, j).unwrap_or([0.; 4])),
                    fill_opacity: f(fill_opacity, j, 1.),
                    hide_material: false,
                    hold: [false; 2],
                    line_texture: None,
                    fill_texture: None,
                    fill_uv_rotation: f(uv_rotation, j, 0.),
                    fill_uv_offset: Vec2::from_array(
                        uv_translation.and_then(|a| a.float(j)).unwrap_or([0.; 2]),
                    ),
                    fill_uv_scale: Vec2::from_array(
                        uv_scale.and_then(|a| a.float(j)).unwrap_or([1.; 2]),
                    ),
                    u_scale: f(u_scale, j, 1.),
                    u_translation: f(u_translation, j, 0.),
                    closing_u: 0.,
                    alignment: 0,
                    alignment_rotation: 0.,
                    object_screen_x: Vec2::X,
                    overlap: false,
                    init_time: f(init_time, j, 0.),
                    source_curve: j,
                })
    }).collect()
}
fn evaluated_polyline(stroke: &mut Stroke) {
    let mut out = Vec::new();
    if stroke.spline.sample(
        stroke.points.len(),
        stroke.cyclic,
        |i| stroke.points[i].xyz,
        |xyz, weights| {
            let mut p = Point {
                xyz,
                radius: 0.,
                opacity: 0.,
                rotation: 0.,
                miter: weights
                    .iter()
                    .find(|&&(_, w)| w == 1.)
                    .map_or(0., |&(idx, _)| stroke.points[idx].miter),
                u: 0.,
                time: 0.,
                origin: evaluated::Origin::None,
                color: Vec4::ZERO,
                weights: Vec::new(),
            };
            for &(i, w) in weights {
                if w == 0. {
                    continue;
                }
                let point = &stroke.points[i];
                p.radius += point.radius * w;
                p.opacity += point.opacity * w;
                p.rotation += point.rotation * w;
                p.time += point.time * w;
                p.origin.accumulate(&point.origin, w);
                p.color += point.color * w;
                for &(i, v) in &point.weights {
                    match p.weights.binary_search_by_key(&i, |x| x.0) {
                        Ok(j) => p.weights[j].1 += v * w,
                        Err(j) => p.weights.insert(j, (i, v * w)),
                    }
                }
            }
            out.push(p);
        },
    ) && !out.is_empty()
    {
        stroke.points = out;
        stroke.spline = Spline::Poly;
    }
}
fn push_warning(warnings: &mut Vec<String>, object: Value<'_>, feature: &str) {
    let msg = format!(
        "Object '{}': unsupported Grease Pencil {feature}",
        object.id_name()
    );
    if !warnings.contains(&msg) {
        warnings.push(msg);
    }
}
fn modifier_warning(warnings: &mut Vec<String>, object: Value<'_>, m: Value<'_>, detail: &str) {
    push_warning(
        warnings,
        object,
        &format!(
            "modifier '{}' ({}): {detail}",
            m.string("modifier.name"),
            m.ty()
        ),
    );
}
type InkTextures = [Option<Arc<material::Texture>>; 2];

fn ink_materials<'a>(
    file: &'a Blend<'a>, material_ids: &[u64],
    textures: &mut HashMap<u64, InkTextures>, images: &mut HashMap<u64, Option<Arc<material::ImageTexture>>>,
    path: &std::path::Path,
) -> (Vec<Option<Value<'a>>>, Vec<InkTextures>) {
    let mats: Vec<_> = material_ids.iter().map(|&old| file.get(old).and_then(|m| m.follow("gp_style"))).collect();
    let sampled = mats.iter().map(|m| m.map_or_else(Default::default, |m| {
        textures.entry(m.old()).or_insert_with(|| [
            material::Texture::read(m, false, path, images),
            material::Texture::read(m, true, path, images),
        ]).clone()
    })).collect();
    (mats, sampled)
}

enum InkLayerSource<'a, 'g> {
    Authored(usize, Value<'a>),
    Evaluated(grease_nodes::InkLayerView<'g>),
}

fn collect<'a>(
    engine: &NativeEngine,
    side: &'a BlendSidecar,
    snapshot: &Snapshot,
    project: Project,
    size: [u32; 2],
    layer_name: &str,
    preview: bool,
    warnings: &mut Vec<String>,
) -> Vec<InkObject<'a>> {
    let file = side.blend();
    let scene = engine
        .active_scene()
        .ok()
        .and_then(|h| engine.value(h).ok());
    let frame = snapshot.root_record().frame;
    let outline_view = scene.and_then(|scene| entity_matrix(side, snapshot, scene.ptr("camera")))
        .map(|camera| camera.inverse()).filter(|m| m.is_finite());
    let dir = engine.doc.path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let mut poses = deform::PoseCache::new(file, dir, frame as f32 + snapshot.root_record().subframe);
    let mut output = Vec::new();
    let mut images = HashMap::new();
    let mut texture_slots = HashMap::new();
    for object in file
        .ids("OB")
        .filter(|o| o.int("type") == 30 && (preview || o.int("restrictflag") & 4 == 0))
    {
        let Some(entity) = snapshot
            .entity(side.gp_object_id(object.old()))
            .filter(|e| e.visibility & 1 != 0)
        else {
            continue;
        };
        let Some(data) = object.follow("data") else {
            continue;
        };
        let Some(root) = data.follow("root_group_ptr") else {
            continue;
        };
        let Some(model) = entity_matrix(side, snapshot, object.old()) else {
            continue;
        };
        let object_scale = ((model.x_axis.truncate().length_squared()
            + model.y_axis.truncate().length_squared()
            + model.z_axis.truncate().length_squared())
            / 3.)
            .sqrt();
        let material_ids = crate::dom::shader_slots::object_materials_value(file, object);
        let (mats, textures) = ink_materials(file, &material_ids, &mut texture_slots, &mut images, &engine.doc.path);
        for (mat, textures) in mats.iter().zip(&textures) {
            if let Some(mat) = mat {
                for (i, style, kind, field, label) in [
                    (0, "stroke_style", 1, "sima", "stroke"),
                    (1, "fill_style", 3, "ima", "fill"),
                ] {
                    if mat.int(style) == kind
                        && textures[i].is_none()
                        && let Some(ima) = mat.follow(field)
                    {
                        push_warning(
                            warnings,
                            object,
                            &format!(
                                "{} {label} texture '{}' could not be decoded",
                                if material::ImageTexture::packed(ima).is_some() {
                                    "packed"
                                } else {
                                    "external"
                                },
                                ima.id_name()
                            ),
                        );
                    }
                }
            }
        }
        let modifier_mode = if preview { 1 } else { 2 };
        let evaluated = match grease_nodes::evaluated_ink(file, object.old(), frame, modifier_mode,
            |id| entity_matrix(side, snapshot, id)) {
            Ok(evaluated) => evaluated,
            Err(error) => {
                push_warning(warnings, object, &format!("Geometry Nodes: {error:#}"));
                None
            }
        };
        let mods: Vec<_> = object
            .list("modifiers")
            .filter(|m| m.int("modifier.mode") & modifier_mode != 0)
            .take(gp::MAX_RECORDS)
            .collect();
        let mut ink = InkObject {
            layers: Vec::new(),
            effects: fx::read(object, model, project, preview, scene, side, snapshot),
            order3d: evaluated.as_ref().map_or_else(|| data.int("flag") & 4 != 0, |g| g.order_3d()),
            in_front: preview && object.int("dtx") & 64 != 0,
            depth: -project.view.transform_point3(model.w_axis.truncate()).z,
            normal: Vec3::ZERO,
        };
        let lit = !preview && object.int("dtx") & 1024 != 0;
        let mut bounds = [Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)];
        let inverse_model = if lit { model.inverse() } else { Mat4::IDENTITY };
        let tint = gp::attr(data, gp::LAYER_ATTRIBUTES, "tint_color");
        let offset = gp::attr(data, gp::LAYER_ATTRIBUTES, "radius_offset");
        let authored = if evaluated.is_none() { gp::nodes(root) } else { Vec::new() };
        let authored = authored.into_iter().filter(|l| l.ty() == gp::LAYER).enumerate()
            .map(|(i, layer)| InkLayerSource::Authored(i, layer));
        let generated = evaluated.iter().flat_map(|g| g.layers()).map(InkLayerSource::Evaluated);
        for source in authored.chain(generated) {
            let (name, opacity, blend_mode, layer, world, mut strokes) = match source {
                InkLayerSource::Evaluated(row) => {
                    let source = row.source.and_then(|id| file.get(id));
                    if source.is_some_and(|l| !layer_name.is_empty() && !l.string("viewlayername").is_empty()
                        && l.string("viewlayername") != layer_name) { continue; }
                    let Some(drawing) = row.drawing else { continue; };
                    let (mats, textures) = ink_materials(file, drawing.materials(), &mut texture_slots, &mut images, &engine.doc.path);
                    let mut strokes = evaluated_strokes(drawing);
                    for stroke in &mut strokes {
                        stroke.set_material(stroke.material_index, &mats, &textures);
                    }
                    (Cow::Owned(row.name.to_owned()), row.opacity, i64::from(row.blend_mode), source, model * row.transform, strokes)
                }
                InkLayerSource::Authored(layer_index, layer) => {
            if layer.int("base.flag") & 1 != 0 {
                continue;
            }
            let mut parent = layer.follow("base.parent");
            let mut skip = false;
            let mut count = 0;
            while let Some(p) = parent {
                if p.int("base.flag") & 1 != 0 || count >= gp::MAX_RECORDS {
                    skip = true;
                    break;
                }
                parent = p.follow("base.parent");
                count += 1;
            }
            if skip
                || (!layer_name.is_empty()
                    && !layer.string("viewlayername").is_empty()
                    && layer.string("viewlayername") != layer_name)
            {
                continue;
            }
            let timeline = scene.map_or_else(
                || time::Timeline::unmodified(layer, frame),
                |scene| {
                    time::frame_at(
                        layer,
                        data,
                        layer_index,
                        &mods,
                        scene,
                        frame,
                        |m, detail| modifier_warning(warnings, object, m, detail),
                    )
                },
            );
            let drawing = timeline
                .finish()
                .key
                .and_then(|k| gp::drawing_at(data, k.index))
                .filter(|v| v.ty() == gp::DRAWING);
            let need_weights = mods.iter().any(|m| {
                !m.string("influence.vertex_group_name").is_empty()
                    || !m.string("target_vgname").is_empty()
                    || m.ty() == "GreasePencilArmatureModifierData"
            });
            let groups = if need_weights {
                drawing
                    .into_iter()
                    .flat_map(|d| d.list("geometry.vertex_group_names"))
                    .take(gp::MAX_RECORDS)
                    .map(|g| g.string("name"))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let Drawing { curves: mut strokes, has_weights } = drawing.and_then(|d| {
                let mut invalid_weights = None;
                let mut cache = engine.doc.cache.gp_drawings.lock().unwrap_or_else(|err| err.into_inner());
                let result = cache.get_or_decode(engine.authored_rev(), data, d, groups.len(), || {
                    let weight_layer = if groups.is_empty() { None } else {
                        match gp::deform_layer(d) {
                            Ok(layer) => layer,
                            Err(error) => {
                                invalid_weights = Some(error);
                                return None;
                            }
                        }
                    };
                    strokes(d, weight_layer, groups.len())
                });
                drop(cache);
                if let Some(error) = invalid_weights {
                    push_warning(warnings, object, error);
                    strokes(d, None, 0)
                } else { result }
            }).unwrap_or_default();
            for stroke in &mut strokes {
                stroke.set_material(stroke.material_index, &mats, &textures);
            }
            let mut lineart_names = Vec::new();
            let mut lineart = HashMap::new();
            let groups = if mods.iter().any(|m| {
                m.ty() == lineart::MODIFIER && m.string("target_layer") == layer.string("base.name")
            }) {
                lineart_names.extend(groups.iter().map(|s| s.to_string()));
                lineart = lineart::layer_strokes(
                    engine,
                    snapshot,
                    side,
                    object,
                    layer,
                    &mods,
                    model,
                    size,
                    &mut lineart_names,
                    &material_ids,
                    &mats,
                    &textures,
                    warnings,
                );
                lineart_names.iter().map(String::as_str).collect()
            } else {
                groups
            };
            if strokes.is_empty() && lineart.values().all(Vec::is_empty) {
                continue;
            }
            let local = record_transform(layer, "translation", "rotation", "scale");
            let parent_id = layer.ptr("parent");
            let mut parent = model;
            if parent_id != 0 {
                if let Some(p) = entity_matrix(side, snapshot, parent_id) {
                    let name = layer.string("parsubstr");
                    let bone = poses.bone(parent_id, name);
                    if !name.is_empty() && bone.is_none() {
                        push_warning(
                            warnings,
                            object,
                            &format!(
                                "parent bone '{name}' on layer '{}'",
                                layer.string("base.name")
                            ),
                        );
                    }
                    parent = p
                        * bone.unwrap_or(Mat4::IDENTITY)
                        * Mat4::from_cols_array(&layer.floats("parentinv"));
                } else {
                    push_warning(
                        warnings,
                        object,
                        &format!("parent object on layer '{}'", layer.string("base.name")),
                    );
                }
            }
            let world = parent * local;
            let tint = Vec4::from_array(tint.and_then(|a| a.float(layer_index)).unwrap_or([0.; 4]));
            let radius_offset = offset
                .and_then(|a| a.float::<1>(layer_index))
                .map_or(0., |a| a[0]);
            let has_outline = outline_view.is_some() && mods.iter().any(|m|
                m.ty() == "GreasePencilOutlineModifierData" && modifiers::allow_layer(*m, layer, data, layer_index));
            for s in &mut strokes {
                for p in &mut s.points {
                    p.radius += radius_offset;
                    p.color = modifiers::blend_vertex(p.color, tint);
                }
                s.fill_vertex = modifiers::blend_vertex(s.fill_vertex, tint);
                if !has_outline && matches!(s.spline, Spline::Bezier { .. } | Spline::Nurbs { .. }) {
                    evaluated_polyline(s);
                }
            }
            modifiers::evaluate(
                &mods,
                layer,
                data,
                layer_index,
                frame,
                &timeline,
                object,
                model,
                outline_view.map(|camera| camera * world),
                |old| entity_matrix(side, snapshot, old),
                &mut poses,
                &groups,
                has_weights || !lineart_names.is_empty(),
                &material_ids,
                &mats,
                &textures,
                &mut lineart,
                &mut strokes,
                |_,_|{},
                |m, detail| modifier_warning(warnings, object, m, detail),
            );
                    (Cow::Borrowed(layer.string("base.name")), layer.float("opacity"), layer.int("blend_mode"), Some(layer), world, strokes)
                }
            };
            if !world.is_finite() {
                push_warning(warnings, object, &format!("non-finite transform on layer '{name}'"));
                continue;
            }
            let masks = layer.filter(|layer| layer.int("base.flag") & 128 == 0)
                .into_iter().flat_map(|layer| layer.list("masks"))
                .filter(|mask| mask.int("flag") & 1 == 0)
                .take(gp::MAX_RECORDS)
                .map(|mask| (mask.string("layer_name"), mask.int("flag") & 2 != 0)).collect();
            let mut groups = HashMap::<i32, Vec<usize>>::new();
            let use_lights = lit && layer.is_none_or(|l| l.int("base.flag") & 16 != 0);
            for (i, s) in strokes.iter_mut().enumerate() {
                if s.fill_id != 0 {
                    groups.entry(s.fill_id).or_default().push(i);
                }
                evaluated_polyline(s);
            }
            let fills = groups
                .values()
                .filter_map(|g| {
                    let s = &strokes[g[0]];
                    if s.hide_material
                        || (s.fill.w <= 0.
                            && !s.fill_texture.as_ref().is_some_and(|t| t.gradient()))
                        || g.iter().all(|&i| strokes[i].points.len() < 3)
                    {
                        return None;
                    }
                    fill::build(&strokes, g, world, project)
                        .map(|tri| (g[0], tri))
                        .or_else(|| {
                            push_warning(
                                warnings,
                                object,
                                &format!(
                                    "fill tessellation on layer '{}', fill {}",
                                    name,
                                    s.fill_id
                                ),
                            );
                            None
                        })
                })
                .collect();
            let mut stamps_left =
                gp::MAX_POINTS.saturating_sub(strokes.iter().map(|s| s.points.len()).sum());
            for s in &mut strokes {
                if s.shape != 0 && s.alignment == 1 {
                    let a = world.transform_point3(s.points[0].xyz);
                    s.object_screen_x = (project.coordinate(a + model.x_axis.truncate())
                        - project.coordinate(a))
                    .truncate();
                }
                let has_gradient = s.fill_texture.as_ref().is_some_and(|t| t.gradient());
                if has_gradient {
                    s.fill.w = 1.;
                }
                s.fill = rgb_mix(s.fill, if s.hold[1] { Vec4::ZERO } else { s.fill_vertex });
                s.fill.w =
                    (s.fill.w * s.fill_opacity + (s.fill_opacity - 1.).max(0.)).clamp(0., 1.);
                if s.shape != 0 {
                    if let Some(count) = stamps::generate(s, stamps_left) {
                        stamps_left -= count;
                    } else {
                        push_warning(
                            warnings,
                            object,
                            &format!(
                                "dot placement on layer '{}' exceeds the drawing budget",
                                name
                            ),
                        );
                    }
                } else if let Some(texture) = &s.line_texture {
                    let factor = s.u_scale * texture.line_scale;
                    let mut len = 0.;
                    let mut prev = s.points[0].xyz;
                    for p in &mut s.points {
                        len += prev.distance(p.xyz);
                        prev = p.xyz;
                        p.u = len * factor + s.u_translation * texture.line_scale;
                    }
                    s.closing_u = (len + prev.distance(s.points[0].xyz)) * factor
                        + s.u_translation * texture.line_scale;
                }
                for p in &mut s.points {
                    p.xyz = world.transform_point3(p.xyz);
                    if lit {
                        let v = inverse_model.transform_point3(p.xyz);
                        bounds[0] = bounds[0].min(v);
                        bounds[1] = bounds[1].max(v);
                    }
                    p.radius = p.radius.max(0.) * object_scale;
                    p.color = rgb_mix(s.line, if s.hold[0] { Vec4::ZERO } else { p.color });
                    p.color.w *= p.opacity.clamp(0., 1.);
                    project.project(p);
                }
            }
            ink.layers.push(InkLayer {
                name,
                opacity: opacity.clamp(0., 1.),
                mode: blend_mode,
                masks,
                strokes,
                fills,
                use_lights,
            });
        }
        if !ink.layers.is_empty() {
            if lit {
                ink.normal = lights::object_normal(model, bounds[0], bounds[1], project);
            }
            output.push(ink);
        }
        let _ = entity;
    }
    output.sort_by(|a, b| {
        a.in_front
            .cmp(&b.in_front)
            .then_with(|| b.depth.total_cmp(&a.depth))
    });
    output
}
fn over(src: Vec4, dest: Vec4) -> Vec4 {
    src + dest * (1. - src.w)
}
fn ink_pixel(dst: &mut Pixel, z: f32, rgba: Vec4, hold: bool, order3d: bool, scene_z: f32) {
    if !(z <= scene_z + 0.00001)
        || rgba.w < if hold { 0.000001 } else { 0.001 }
        || order3d && z > dst.z + 0.00001
    {
        return;
    }
    if hold {
        dst.rgba *= 1. - rgba.w;
        dst.knockout = 1. - (1. - dst.knockout) * (1. - rgba.w);
    } else {
        dst.rgba = over((rgba.truncate() * rgba.w).extend(rgba.w), dst.rgba);
        dst.z = dst.z.min(z);
    }
}
fn span(x0: f32, x1: f32, jitter: f32, width: usize) -> std::ops::Range<usize> {
    let bound = |x: f32| (x - jitter).ceil().clamp(0., width as f32) as usize;
    bound(x0)..bound(x1)
}
fn interp_depth(a: f32, b: f32, t: f32, perspective: bool) -> f32 {
    if perspective {
        1. / ((1. - t) / a + t / b)
    } else {
        a + (b - a) * t
    }
}
fn triangle_row<T: Copy>(
    vertices: [(Vec2, T); 3],
    y: f32,
    mix: impl Fn(T, T, f32) -> T,
) -> Option<[(f32, T); 2]> {
    let mut hits = vertices;
    let mut n = 0;
    for i in 0..3 {
        let (a, u) = vertices[i];
        let (b, v) = vertices[(i + 1) % 3];
        if (a.y > y) == (b.y > y) {
            continue;
        }
        let t = (y - a.y) / (b.y - a.y);
        hits[n] = (a.lerp(b, t), mix(u, v, t));
        n += 1;
    }
    if n != 2 {
        return None;
    }
    let [a, b, _] = hits;
    let (a, b) = if a.0.x <= b.0.x { (a, b) } else { (b, a) };
    (a.0.x < b.0.x).then_some([(a.0.x, a.1), (b.0.x, b.1)])
}
fn hardness(metric: f32, soft: f32) -> f32 {
    let d = (1. - metric).clamp(0., 1.);
    let soft = (soft.clamp(0., 1.) * 255.).round() / 255.;
    if soft < 0.001 {
        if d >= 1e-8 { 1. } else { 0. }
    } else {
        lights::smoothstep(d.powf(10. * soft))
    }
}
fn clip_segment(project: Project, a: &Point, b: &Point) -> Option<[Point; 2]> {
    let d = b.xyz.z - a.xyz.z;
    if !a.xyz.is_finite() || !b.xyz.is_finite() || d == 0. {
        return None;
    }
    let u = (project.near - a.xyz.z) / d;
    let v = (project.far - a.xyz.z) / d;
    let lo = u.min(v).max(0.);
    let hi = u.max(v).min(1.);
    if hi <= lo {
        return None;
    }
    let end = |t: f32| {
        if t == 0. {
            return a.clone();
        }
        if t == 1. {
            return b.clone();
        }
        let mut p = a.mix(b, t);
        p.xyz = project.coordinate(project.unproject(a.xyz).lerp(project.unproject(b.xyz), t));
        if project.perspective {
            let r0 = a.radius * a.xyz.z.max(project.near);
            let r1 = b.radius * b.xyz.z.max(project.near);
            p.radius = (r0 + (r1 - r0) * t) / p.xyz.z.max(project.near);
        }
        p
    };
    Some([end(lo), end(hi)])
}
fn paint_layer(
    layer: &InkLayer<'_>,
    row: &mut [Pixel],
    scene_z: &[f32],
    y: f32,
    jx: f32,
    project: Project,
    order3d: bool,
    in_front: bool,
    lighting: Option<(&lights::Lights, Vec3)>,
    stroke_row: &mut [Pixel],
) {
    row.fill(Pixel::default());
    let width = row.len();
    let scene_at = |x: usize| if in_front { f32::INFINITY } else { scene_z[x] };
    let shade = |x: f32, z: f32, c: Vec4| {
        if let Some((lights, normal)) = lighting {
            (c.truncate() * lights.at(project.unproject(Vec3::new(x, y, z)), normal)).extend(c.w)
        } else {
            c
        }
    };
    for (i, s) in layer.strokes.iter().enumerate() {
        if s.hide_material {
            continue;
        }
        if s.fill.w > 0.
            && let Some(triangles) = layer.fills.get(&i)
        {
            for tri in triangles {
                let values = tri.map(|p| {
                    let w = if project.perspective {
                        p.xyz.z.recip()
                    } else {
                        1.
                    };
                    (
                        p.xyz.truncate(),
                        (p.uv * w).extend(if project.perspective { w } else { p.xyz.z }),
                    )
                });
                let Some([(a, l), (b, r)]) = triangle_row(values, y, Vec3::lerp) else {
                    continue;
                };
                for x in span(a, b, jx, width) {
                    let px = x as f32 + jx;
                    let p = l.lerp(r, (px - a) / (b - a));
                    let z = if project.perspective {
                        p.z.recip()
                    } else {
                        p.z
                    };
                    if z > scene_at(x) + 0.00001 {
                        continue;
                    }
                    let uv = if project.perspective {
                        p.truncate() * z
                    } else {
                        p.truncate()
                    };
                    let color = s
                        .fill_texture
                        .as_ref()
                        .map_or(s.fill, |tex| tex.shade(uv, s.fill));
                    ink_pixel(
                        &mut row[x],
                        z,
                        shade(px, z, color),
                        s.hold[1],
                        order3d,
                        scene_at(x),
                    );
                }
            }
        }
        if s.hidden || s.points.is_empty() || s.line.w <= 0. {
            continue;
        }
        let mut start = width;
        let mut end = 0usize;
        let n = s.points.len();
        let mut store = |x: usize, z: f32, color: Vec4| {
            if z > scene_at(x) + 0.00001 || color.w < 0.001 {
                return;
            }
            let p = &mut stroke_row[x];
            if order3d && z > p.z + 0.00001 {
                return;
            }
            let c = shade(x as f32 + jx, z, color);
            if s.overlap && !order3d && !s.hold[0] {
                let alpha = c.w + p.rgba.w * (1. - c.w);
                let rgb = c.truncate() * c.w + p.rgba.truncate() * p.rgba.w * (1. - c.w);
                p.rgba = (rgb / alpha).extend(alpha);
                p.z = p.z.min(z);
            } else if c.w > p.rgba.w || order3d && z < p.z - 0.00001 {
                p.rgba = c;
                p.z = z;
            }
            start = start.min(x);
            end = end.max(x + 1);
        };
        let mut segment = |a: &Point,
                           b: &Point,
                           flat_start: bool,
                           flat_end: bool,
                           dot_base: Option<(f32, stamps::Variation)>,
                           closing: bool| {
            let visible =
                |p: &Point| p.xyz.is_finite() && p.xyz.z >= project.near && p.xyz.z <= project.far;
            let clipped;
            let (a, b) = if visible(a) && visible(b) {
                (a, b)
            } else {
                let Some(ends) = clip_segment(project, a, b) else {
                    return;
                };
                clipped = ends;
                (&clipped[0], &clipped[1])
            };
            let dot = dot_base.is_some();
            let original_max = a.radius.max(b.radius);
            let max = original_max.max(0.5)
                * if dot && s.shape == 2 {
                    std::f32::consts::SQRT_2
                } else {
                    1.
                };
            if max <= 0. || y < a.xyz.y.min(b.xyz.y) - max || y > a.xyz.y.max(b.xyz.y) + max {
                return;
            }
            let delta = b.xyz.truncate() - a.xyz.truncate();
            let norm = delta.length_squared();
            for x in span(
                a.xyz.x.min(b.xyz.x) - max,
                a.xyz.x.max(b.xyz.x) + max,
                jx,
                width,
            ) {
                let p = Vec2::new(x as f32 + jx, y);
                let raw = if norm > 1e-12 {
                    (p - a.xyz.truncate()).dot(delta) / norm
                } else {
                    0.
                };
                if raw < 0. && flat_start || raw > 1. && flat_end {
                    continue;
                }
                let t = raw.clamp(0., 1.);
                let radius = a.radius + (b.radius - a.radius) * t;
                if radius <= 0. {
                    continue;
                }
                let d = p - a.xyz.truncate() - delta * t;
                let r = radius.max(0.5);
                let (metric, uv) = if let Some((base, random)) = dot_base {
                    let (sin, cos) =
                        (base + a.rotation + s.alignment_rotation + random.rotation).sin_cos();
                    let q = Vec2::new(d.x * cos + d.y * sin, -d.x * sin + d.y * cos);
                    let aspect = (s.aspect.clamp(0., 2.) * 255.).round() / 255.;
                    let a = if aspect > 1. {
                        Vec2::new(1., aspect - 1.)
                    } else {
                        Vec2::new(aspect, 1.)
                    };
                    let q = q / (a.max(Vec2::splat(0.0039)) * r * random.scale.max(1e-6));
                    let metric = if s.shape == 2 {
                        q.abs().max_element()
                    } else {
                        q.length()
                    };
                    (metric, q * Vec2::new(0.5, -0.5) + Vec2::splat(0.5))
                } else {
                    let side = if norm > 0. {
                        delta.perp_dot(d) / norm.sqrt() / r
                    } else {
                        0.
                    };
                    let depth = interp_depth(a.xyz.z, b.xyz.z, t, project.perspective);
                    let u = if project.perspective {
                        t * depth / b.xyz.z
                    } else {
                        t
                    };
                    let bu = if closing { s.closing_u } else { b.u };
                    (
                        d.length() / r,
                        Vec2::new(a.u + (bu - a.u) * u, 0.5 - 0.5 * side),
                    )
                };
                if metric > 1. {
                    continue;
                }
                let z = interp_depth(a.xyz.z, b.xyz.z, t, project.perspective);
                let u = if project.perspective {
                    t * z / b.xyz.z
                } else {
                    t
                };
                let color = a.color.lerp(b.color, u);
                let color = s
                    .line_texture
                    .as_ref()
                    .map_or(color, |tex| tex.shade(uv, color));
                let color = dot_base.map_or(color, |(_, random)| random.shade(color));
                let fade = hardness(metric, s.softness)
                    * if dot && s.shape == 2 {
                        1.
                    } else {
                        lights::smoothstep(radius * 2.)
                    };
                store(x, z, color.truncate().extend(color.w * fade));
            }
        };
        if n == 1 || s.shape != 0 {
            for (j, p) in s.points.iter().enumerate() {
                let d = match s.alignment {
                    0 if n > 1 => {
                        s.points[(j + 1).min(n - 1)].xyz.truncate()
                            - s.points[j.saturating_sub(1)].xyz.truncate()
                    }
                    1 => s.object_screen_x,
                    _ => Vec2::X,
                };
                segment(
                    p,
                    p,
                    false,
                    false,
                    Some((d.y.atan2(d.x), s.random.at(p.u))),
                    false,
                );
            }
        } else {
            for j in 0..n - 1 + usize::from(s.cyclic) {
                segment(
                    &s.points[j],
                    &s.points[(j + 1) % n],
                    if !s.cyclic && j == 0 {
                        !s.cap[0]
                    } else {
                        s.points[j].miter > 0.
                    },
                    if !s.cyclic && j == n - 2 {
                        !s.cap[1]
                    } else {
                        s.points[(j + 1) % n].miter > 0.
                    },
                    None,
                    j + 1 == n,
                );
            }
        }
        if s.shape == 0 && n >= 3 {
            for j in 0..n {
                if !s.cyclic && (j == 0 || j + 1 == n) {
                    continue;
                }
                let p = &s.points[j];
                if p.miter <= 0.
                    || p.radius <= 0.
                    || p.xyz.z < project.near
                    || p.xyz.z > project.far
                {
                    continue;
                }
                let xy = p.xyz.truncate();
                let a = (xy - s.points[(j + n - 1) % n].xyz.truncate()).normalize_or_zero();
                let b = (s.points[(j + 1) % n].xyz.truncate() - xy).normalize_or_zero();
                let side = -a.perp_dot(b).signum();
                if a == Vec2::ZERO || b == Vec2::ZERO || side == 0. {
                    continue;
                }
                let na = a.perp() * side;
                let nb = b.perp() * side;
                let r = p.radius.max(0.5);
                let m = (na + nb).normalize_or_zero();
                let dot = m.dot(na);
                let miter =
                    p.miter < std::f32::consts::PI && -a.dot(b) <= p.miter.cos() && dot >= 0.5;
                let tip = if miter {
                    xy + m * (r / dot)
                } else {
                    xy + (na + nb) * (0.5 * r)
                };
                let af = xy + na * r;
                let bf = xy + nb * r;
                let hits = [
                    [(xy, 0.), (af, 1.), (tip, 1.)],
                    [(xy, 0.), (tip, 1.), (bf, 1.)],
                ];
                for triangle in hits {
                    let Some([(l, u), (h, v)]) =
                        triangle_row(triangle, y, |a, b, t| a + (b - a) * t)
                    else {
                        continue;
                    };
                    for x in span(l, h, jx, width) {
                        let t = (x as f32 + jx - l) / (h - l);
                        let col = s.line_texture.as_ref().map_or(p.color, |tex| {
                            tex.shade(Vec2::new(p.u, 0.5 - 0.5 * side), p.color)
                        });
                        store(
                            x,
                            p.xyz.z,
                            col.truncate().extend(
                                col.w
                                    * hardness(u + (v - u) * t, s.softness)
                                    * lights::smoothstep(2. * p.radius),
                            ),
                        );
                    }
                }
            }
        }
        if start < end {
            for x in start..end {
                let paint = std::mem::take(&mut stroke_row[x]);
                ink_pixel(
                    &mut row[x],
                    paint.z,
                    paint.rgba,
                    s.hold[0],
                    order3d,
                    scene_at(x),
                );
            }
        }
    }
}
#[derive(Clone, Copy)]
struct Composite {
    color: Vec3,
    reveal: Vec3,
    z: f32,
}
impl Default for Composite {
    fn default() -> Self {
        Self {
            color: Vec3::ZERO,
            reveal: Vec3::ONE,
            z: f32::INFINITY,
        }
    }
}
impl Composite {
    fn layer(&mut self, mode: i64, s: Pixel, opacity: f32) {
        let alpha = s.rgba.w * opacity;
        let rgb = s.rgba.truncate();
        let hole = s.knockout * opacity;
        self.color *= 1. - hole;
        self.reveal = self.reveal.lerp(Vec3::ONE, hole);
        match mode {
            1 => {
                let c = Vec3::splat(0.5).lerp(rgb, alpha) * 2.;
                let mul = c.min(Vec3::splat(2.) - c);
                let add = (c - Vec3::ONE).max(Vec3::ZERO);
                self.color = self.color * mul + add;
                self.reveal = self.reveal * mul + add;
            }
            2 => self.color += rgb * alpha,
            3 => self.color -= rgb * alpha,
            4 | 5 => {
                let factor = if mode == 4 {
                    Vec3::splat(1. - alpha) + rgb * opacity
                } else {
                    (Vec3::ONE - rgb * alpha).max(Vec3::splat(1e-6)).recip()
                };
                self.color *= factor;
                self.reveal *= factor;
            }
            _ => {
                self.color = rgb * opacity + self.color * (1. - alpha);
                self.reveal *= 1. - alpha;
            }
        }
        self.z = self.z.min(s.z);
    }
    fn over(self, dst: Vec4) -> Vec4 {
        let reveal = self
            .reveal
            .element_sum()
            .mul_add(0.333334, 0.)
            .clamp(0., 1.);
        (self.color + dst.truncate() * self.reveal).extend(1. - (1. - dst.w) * reveal)
    }
}
const PREVIEW_JITTER: [[f32; 2]; 4] = [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]];

fn render_jitter(index: u32, radius: f32) -> [f32; 2] {
    // Blender samples a Gaussian by transforming the Halton bases 2 and 3.
    let axis = |mut index: u32, base| {
        let mut value = 0f64;
        let mut weight = 1. / f64::from(base);
        while index != 0 {
            value += f64::from(index % base) * weight;
            index /= base;
            weight /= f64::from(base);
        }
        let x = (value as f32 * 2. - 1.) * 0.93;
        // Mike Giles' inverse error function polynomial (|x| <= 0.93).
        let w = -(1. - x * x).ln() - 2.5;
        let p = [2.8102264e-8, 3.4327394e-7, -3.5233877e-6, -4.3915065e-6,
            0.00021858087, -0.001253725, -0.0041776816, 0.24664073, 1.5014094]
            .into_iter().reduce(|p, c| p * w + c).unwrap();
        p * x * 0.284f32.sqrt() * radius
    };
    // Sample the unshifted raster at the inverse projection translation.
    [0.5 - axis(index, 2), 0.5 + axis(index, 3)]
}

fn paint_object_row(
    o: &InkObject<'_>,
    rows: &mut [Pixel],
    stroke: &mut [Pixel],
    z: &[f32],
    y: f32,
    jx: f32,
    project: Project,
    lights: Option<&lights::Lights>,
) {
    let w = z.len();
    for (i, layer) in o.layers.iter().enumerate() {
        paint_layer(
            layer,
            &mut rows[i * w..(i + 1) * w],
            z,
            y,
            jx,
            project,
            o.order3d,
            o.in_front,
            lights.filter(|_| layer.use_lights).map(|l| (l, o.normal)),
            stroke,
        );
    }
}

fn object_pixel(
    o: &InkObject<'_>,
    rows: &[Pixel],
    masks: &[Vec<(usize, bool)>],
    w: usize,
    x: usize,
) -> Composite {
    let mut ink = Composite::default();
    for (i, layer) in o.layers.iter().enumerate() {
        let p = rows[i * w + x];
        if p.rgba.w == 0. && p.knockout == 0.
            || layer.opacity == 0.
            || o.order3d && p.z > ink.z && p.knockout == 0.
        {
            continue;
        }
        let mask = if let Some((first, rest)) = masks[i].split_first() {
            let mut reveal = 1. - rows[first.0 * w + x].rgba.w;
            let mut inverted = first.1;
            for &(m, invert) in rest {
                if invert != inverted {
                    reveal = 1. - reveal;
                    inverted = invert;
                }
                reveal *= 1. - rows[m * w + x].rgba.w;
            }
            if inverted { reveal } else { 1. - reveal }
        } else {
            1.
        };
        let coverage = layer.opacity * mask;
        if coverage > 0. {
            ink.layer(layer.mode, p, coverage);
        }
    }
    ink
}
fn composite_object(dst: &mut Composite, ink: Composite) {
    dst.color = ink.color + dst.color * ink.reveal;
    dst.reveal *= ink.reveal;
    dst.z = dst.z.min(ink.z);
}

fn overlay(
    engine: &NativeEngine,
    side: &BlendSidecar,
    snapshot: &Snapshot,
    camera: Camera,
    size: [usize; 2],
    layer_name: &str,
    preview: bool,
    depth: &mut [f32],
    warnings: &mut Vec<String>,
    mut read_write: impl FnMut(usize, Option<Vec4>) -> Vec4,
) -> Result<()> {
    let [w, h] = size;
    let project = Project::new(camera, w, h);
    let objects = collect(
        engine,
        side,
        snapshot,
        project,
        [w as u32, h as u32],
        layer_name,
        preview,
        warnings,
    );
    if objects.is_empty() {
        return Ok(());
    }
    let scene = engine.value(engine.active_scene()?)?;
    let radius = scene.float("r.gauss").clamp(0., 100.);
    let samples = scene.int("grease_pencil_settings.aa_samples").max(1);
    let render_samples;
    let jitter: &[[f32; 2]] = if preview {
        &PREVIEW_JITTER
    } else if samples == 1 || radius == 0. {
        &[[0.5, 0.5]]
    } else {
        if samples > 256 {
            return Err(super::ShimError::range("Grease Pencil antialiasing exceeds 256 samples"));
        }
        render_samples = (0..samples as u32).map(|i| render_jitter(i, radius)).collect::<Vec<_>>();
        &render_samples
    };
    let sample_weight = 1. / jitter.len() as f32;
    let max_layers = objects.iter().map(|o| o.layers.len()).max().unwrap_or(0);
    let count = max_layers
        .checked_mul(w)
        .filter(|&n| n <= 2_000_000)
        .ok_or_else(|| super::ShimError::range("Grease Pencil layer raster exceeds budget"))?;
    let mut rows = vec![Pixel::default(); count];
    let mut stroke = vec![Pixel::default(); w];
    let mut sum = vec![Vec4::ZERO; w];
    let mut acc = vec![Composite::default(); w];
    let mut visible = vec![f32::INFINITY; w];
    let lights = objects
        .iter()
        .any(|o| o.layers.iter().any(|l| l.use_lights))
        .then(|| lights::Lights::read(side, snapshot));
    let indexed_masks: Vec<Vec<Vec<(usize, bool)>>> = objects
        .iter()
        .map(|o| {
            o.layers
                .iter()
                .enumerate()
                .map(|(own, layer)| {
                    let mut masks: Vec<_> = layer
                        .masks
                        .iter()
                        .filter_map(|&(name, invert)| {
                            let index = o.layers.iter().position(|l| l.name.as_ref() == name)?;
                            (index != own).then_some((index, invert))
                        })
                        .collect();
                    masks.sort_unstable_by_key(|&(i, _)| i);
                    masks
                })
                .collect()
        })
        .collect();
    let mut effected = HashMap::<usize, Vec<Composite>>::new();
    for (i, (o, masks)) in objects
        .iter()
        .zip(&indexed_masks)
        .enumerate()
        .filter(|(_, (o, _))| !o.effects.is_empty())
    {
        let pixels = w
            .checked_mul(h)
            .filter(|&n| n.saturating_mul(effected.len() + 2) <= 20_000_000)
            .ok_or_else(|| {
                super::ShimError::range("Grease Pencil shader effects exceed raster budget")
            })?;
        let mut plane = vec![Composite::default(); pixels];
        for (y, z) in depth.chunks_exact(w).take(h).enumerate() {
            let dst = &mut plane[y * w..(y + 1) * w];
            for &[jx, jy] in jitter {
                paint_object_row(
                    o,
                    &mut rows,
                    &mut stroke,
                    z,
                    y as f32 + jy,
                    jx,
                    project,
                    lights.as_ref(),
                );
                for (x, out) in dst.iter_mut().enumerate() {
                    let p = object_pixel(o, &rows, masks, w, x);
                    out.color += p.color * sample_weight;
                    out.reveal += (p.reveal - Vec3::ONE) * sample_weight;
                    out.z = out.z.min(p.z);
                }
            }
        }
        fx::apply(&mut plane, size, &o.effects);
        effected.insert(i, plane);
    }
    for y in 0..h {
        let z = &mut depth[y * w..(y + 1) * w];
        sum.fill(Vec4::ZERO);
        visible.fill(f32::INFINITY);
        for &[jx, jy] in jitter {
            acc.fill(Composite::default());
            for (i, (o, masks)) in objects.iter().zip(&indexed_masks).enumerate() {
                if let Some(plane) = effected.get(&i) {
                    for (dst, &ink) in acc.iter_mut().zip(&plane[y * w..(y + 1) * w]) {
                        composite_object(dst, ink);
                    }
                } else {
                    paint_object_row(
                        o,
                        &mut rows,
                        &mut stroke,
                        z,
                        y as f32 + jy,
                        jx,
                        project,
                        lights.as_ref(),
                    );
                    for (x, dst) in acc.iter_mut().enumerate() {
                        composite_object(dst, object_pixel(o, &rows, masks, w, x));
                    }
                }
            }
            for x in 0..w {
                let index = y * w + x;
                sum[x] += acc[x].over(read_write(index, None)) * sample_weight;
                visible[x] = visible[x].min(acc[x].z);
            }
        }
        for (x, &s) in sum.iter().enumerate() {
            let index = y * w + x;
            if visible[x].is_finite() {
                read_write(index, Some(s));
                if s.w >= 0.5 {
                    z[x] = z[x].min(visible[x]);
                }
            }
        }
    }
    Ok(())
}
fn linear(n: u8) -> f32 {
    let v = f32::from(n) / 255.;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}
fn srgb(n: f32) -> u8 {
    let v = n.clamp(0., 1.);
    ((if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1. / 2.4) - 0.055
    }) * 255.)
        .round() as u8
}

pub(super) fn preview(
    engine: &NativeEngine,
    side: &BlendSidecar,
    snapshot: &Snapshot,
    camera: Camera,
    frame: &mut Frame,
    layer: &str,
) -> Result<()> {
    if side.blend().ids("GP").next().is_none() {
        return Ok(());
    }
    let mut warnings = Vec::new();
    let result = overlay(
        engine,
        side,
        snapshot,
        camera,
        [frame.width, frame.height],
        layer,
        true,
        &mut frame.depth,
        &mut warnings,
        |i, write| {
            let p = &mut frame.rgba[i];
            if let Some(v) = write {
                let rgb = v.truncate() / v.w.max(1e-8);
                *p = [
                    srgb(rgb.x),
                    srgb(rgb.y),
                    srgb(rgb.z),
                    (v.w.clamp(0., 1.) * 255.).round() as u8,
                ];
                return v;
            }
            let a = f32::from(p[3]) / 255.;
            (Vec3::new(linear(p[0]), linear(p[1]), linear(p[2])) * a).extend(a)
        },
    );
    for warning in warnings {
        eprintln!("{warning}");
    }
    result
}
impl NativeEngine {
    pub fn has_grease_pencil_render(&self) -> bool {
        let file = self.document();
        file.ids("GP").next().is_some()
            && file
                .ids("OB")
                .any(|o| o.int("type") == 30 && o.int("restrictflag") & 4 == 0)
    }
    pub fn composite_grease_pencil(
        &self,
        out: &mut RenderOutput,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        if !self.has_grease_pencil_render()
            || out.linear.len() != out.pixel_count()
            || out.depth.len() != out.pixel_count()
        {
            return Ok(());
        }
        let (snapshot, side) = self.preview_snapshot_and_sidecar();
        let camera = snapshot_camera(&snapshot, out.width, out.height)?;
        composite_linear(self, &side, &snapshot, camera, false, out, warnings)
    }
}

pub(super) fn composite_linear(
    engine: &NativeEngine, side: &BlendSidecar, snapshot: &Snapshot, camera: Camera,
    viewport: bool, out: &mut RenderOutput, warnings: &mut Vec<String>,
) -> Result<()> {
    if !engine.has_grease_pencil_render() { return Ok(()); }
    let layer = engine.value(engine.view_layer()?)?;
    overlay(
            engine,
            side,
            snapshot,
            camera,
            [out.width as usize, out.height as usize],
            layer.string("name"),
            viewport,
            &mut out.depth,
            warnings,
            |i, write| {
                let p = &mut out.linear[i];
                if let Some(v) = write {
                    *p = v.to_array();
                    v
                } else {
                    Vec4::from_array(*p)
                }
            },
        )?;
    out.rgba.clear();
    Ok(())
}
/// Report unsupported source features without touching the original records.
pub(crate) fn warnings(
    file: &Blend<'_>,
    object: &ba_blend::scene::Object,
    frame: i32,
    warnings: &mut Vec<String>,
) {
    if let Some(ob) = file.get(object.old) {
        warnings_raw(ob, frame, warnings);
    }
}
pub(in crate::dom) fn warnings_raw(ob: Value<'_>, frame: i32, warnings: &mut Vec<String>) {
    let file = ob.file();
    let Some(data) = ob.follow("data") else {
        return;
    };
    let Some(root) = data.follow("root_group_ptr") else {
        return;
    };
    let warn = |warnings: &mut Vec<String>, feature: &str| {
        warnings.push(format!(
            "Object '{}': unsupported Grease Pencil {feature}",
            ob.id_name()
        ));
    };
    for m in ob
        .list("modifiers")
        .filter(|m| m.int("modifier.mode") & 3 != 0)
        .take(gp::MAX_RECORDS)
    {
        if let Some(detail) = modifiers::limitation(m) {
            warn(
                warnings,
                &format!(
                    "modifier '{}' ({}): {detail}",
                    m.string("modifier.name"),
                    m.ty()
                ),
            );
        }
    }
    for effect in ob
        .list("shader_fx")
        .take(gp::MAX_RECORDS)
        .filter(|&v| !fx::supported(v))
    {
        warn(
            warnings,
            &format!(
                "shader effect '{}' ({})",
                effect.string("shaderfx.name"),
                effect.ty()
            ),
        );
    }
    for layer in gp::nodes(root)
        .into_iter()
        .filter(|l| l.ty() == gp::LAYER && l.int("base.flag") & 1 == 0)
    {
        let name = layer.string("base.name");
        if let Some(f) = gp::frame_at(layer, frame)
            && gp::drawing_at(data, f.index).is_none_or(|v| v.ty() != gp::DRAWING)
        {
            warn(warnings, &format!("drawing reference on layer '{name}'"));
        }
    }
    for old in data
        .pointers("material_array")
        .take(data.int("material_array_size").max(0) as usize)
    {
        let Some(m) = file.get(old) else { continue };
        if let Some(s) = m.follow("gp_style") {
            if s.int("fill_style") == 2 {
                warn(
                    warnings,
                    &format!("obsolete checker material '{}'", m.id_name()),
                );
            }
        }
    }
}
