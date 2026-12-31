//! The realtime material subset uses the same scalar and texture kernels as
//! Geometry Nodes. Graphs are lowered before rasterization; no node names,
//! sockets or hash tables are resolved while shading a surface.
use super::{Material, Surface, principled::{self, Principled}, nodes::{self, Context as Ctx, ColorSpace, Curve, Kind, VoronoiOutput}};
use crate::blend_bridge::{
    eval::{node_noise::fractal_distorted_channels, nodes_mesh::{gn_textures::eval_wave, map_range, math}},
    BOOL_OPS, INT_OPS, ROTATE_TYPES,
};
use anyhow::{Context, Result, bail, ensure};
use ba_scene_graph::{Snapshot, shader::{MaterialGraph, Node, Value}};
use glam::{EulerRot, Mat4, Vec2, Vec3, Vec4};
use rustc_hash::{FxHashMap, FxHashSet};

const LANES: usize = 8;
const LUMA: Vec3 = Vec3::new(0.2126, 0.7152, 0.0722);

#[derive(Clone, Copy)]
enum Input { Constant(Vec4), Slot(usize), Generated, Uv, Normal, Position }
impl Input {
    fn get(self, slots: &[[Vec4; LANES]], points: &Points, lane: usize) -> Vec4 {
        match self {
            Self::Constant(v) => v, Self::Slot(slot) => slots[slot][lane], Self::Generated => points.generated[lane].extend(1.),
            Self::Uv => points.uv[lane].extend(0.).extend(1.),
            Self::Normal => points.normal[lane].extend(0.),
            Self::Position => points.position[lane].extend(1.),
        }
    }
}

#[derive(Clone, Copy)]
enum Coord { Position, Generated, Object, ObjectNormal, Normal, Uv, Transformed(Mat4) }

#[derive(Clone, Copy)]
pub(super) enum Projection { Flat, Box(f32), Sphere, Tube }

enum Op {
    Copy(Input), Coord(Coord), Math(i32, bool, [Input; 3]), Range(i32, bool, [Input; 6]),
    Checker([Input; 4], bool), Gradient(Input, usize), Noise([Input; 9], usize, i32, bool, bool),
    Wave([Input; 7], [i32; 4]), Ramp(Input, Box<[Vec4]>, bool, bool),
    Join([Input; 3]), Split(Input, usize), Mix([Input; 3], bool),
    Mapping(usize, [Input; 4]), Image(Input, TextureSet, bool, Projection),
    Environment(Input, Texture, bool, bool, bool), Squeeze([Input; 3]),
    Attribute(Box<str>, Vec4, &'static str),
    PointInfo(&'static str),
    Node(Kind, Box<[Input]>),
    // bump index, invert; strength, distance, filter width, height, normal
    Bump(usize, bool, [Input; 5]),
    // space, DirectX convention; strength, color
    NormalMap(usize, bool, [Input; 2]),
    Invert(Input, Input), Clamp([Input; 3], bool),
    Displacement([Input;4],bool), VectorDisplacement([Input;3],usize),
    Principled(Box<[Input; 19]>, bool), Diffuse(Input), Glossy(Input, Input, bool), Emission(Input, Input),
    /// Color, edge tint, IOR, extinction, roughness; conductor Fresnel, multiscatter.
    Metallic(Box<[Input; 5]>, bool, bool),
    /// Color, roughness, IOR; with reflection, multiscatter.
    Glass(Box<[Input; 3]>, bool, bool), Translucent(Input), EeveeSpecular(Box<[Input; 7]>),
    LightIndex, LightInfo(&'static str, Input), LightEval(&'static str, bool, [Input; 4]),
    LightAttribute(Box<str>, &'static str),
    LightShadow(Input, Input, Input), LightAccumulation(Box<[Input; 8]>),
    Closure(Option<usize>, Option<usize>, Option<Input>), Empty,
}

pub(super) struct Program {
    code: Vec<Op>,
    root: usize,
    pub uv: bool,
    /// Whether any node reads screen derivatives or the window position.
    pub pixels: bool,
    light_slots: Vec<usize>,
    /// (height, filter width) of each bump node, sampled at the pixel and its
    /// two derivative offsets.
    bumps: Vec<(Input, Input)>,
    uniform: Option<(Principled,Option<Box<principled::Opaque>>)>,
}

/// Screen-space data of one shaded pixel: view-space position and UV
/// derivatives, and the window coordinate.
#[derive(Clone, Copy, Default)]
pub(super) struct Pixel {
    pub dpdx: Vec3, pub dpdy: Vec3, pub uv_dx: Vec2, pub uv_dy: Vec2, pub window: Vec2,
    pub source: crate::preview_raster::SurfaceSource,
    pub shadow_texel: [u8;2],
}

pub(super) struct Texture { pixels: Box<[Vec4]>, size: [i32; 2], extension: usize, interpolation: usize }

pub(super) enum TextureSet {
    Image(Texture),
    Tiles(rustc_hash::FxHashMap<u32,Texture>),
}

impl TextureSet {
    fn load(node: &Node, snapshot: &Snapshot) -> Result<Self> {
        let (data,transform,_) = texture_source(node,snapshot,false)?;
        let extension = choice(node,"extension",&["periodic","clamp","black","mirror"],"periodic")?;
        let interpolation = choice(node,"interpolation",&["linear","closest","cubic","smart"],"linear")?;
        if let Some(data) = data.strip_prefix(b"BAUDIM01") {
            let word = |data: &[u8]| -> Result<u32> {
                Ok(u32::from_le_bytes(data.get(..4).context("truncated UDIM record")?.try_into()?))
            };
            let count = word(data)?;
            let mut rest = &data[4..];
            let mut tiles = rustc_hash::FxHashMap::default();
            for _ in 0..count {
                let number = word(rest)?;
                let len = word(&rest[4..])? as usize;
                let (bytes,tail) = rest[8..].split_at_checked(len).context("truncated UDIM pixels")?;
                ensure!(number >= 1001 && !tiles.contains_key(&number),"invalid UDIM tile {number}");
                tiles.insert(number,Texture::decode(bytes,&transform,1,interpolation)?);
                rest = tail;
            }
            ensure!(!tiles.is_empty() && rest.is_empty(),"invalid UDIM payload");
            Ok(Self::Tiles(tiles))
        } else { Ok(Self::Image(Texture::decode(data,transform,extension,interpolation)?)) }
    }

    pub(super) fn sample(&self, uv: Vec2, missing: Vec4) -> Vec4 {
        match self {
            Self::Image(texture) => texture.sample(uv),
            Self::Tiles(tiles) => {
                let cell = uv.floor();
                if !cell.is_finite() || cell.x < 0. || cell.x >= 10. || cell.y < 0. { return missing; }
                let Some(number) = (cell.y as u32).checked_mul(10).and_then(|row| row.checked_add(1001+cell.x as u32))
                    else { return missing; };
                tiles.get(&number).map_or(missing,|tile| tile.sample(uv-cell))
            }
        }
    }
}

pub(super) fn texture_asset<'a>(node: &Node, snapshot: &'a Snapshot) -> Result<&'a [u8]> {
    let Some(Value::Asset(hash)) = node.params.get("filename") else { bail!("image texture has no image"); };
    snapshot.bytes(*hash).or_else(|| snapshot.asset(hash[..16].try_into().ok()?)).context("image texture has no embedded pixels")
}

fn texture_source<'a>(node: &Node, snapshot: &'a Snapshot, environment: bool)
    -> Result<(&'a [u8],impl Fn(Vec4) -> Vec4 + use<>,bool)>
{
    let mut data = texture_asset(node,snapshot)?;
    let space = token(node,"colorspace","sRGB");
    let color = ba_imaging::view::ColorTransform::new(space,"Linear Rec.709")
        .with_context(|| format!("unsupported realtime image color space {space}"))?;
    let premul = token(node,"alpha_type","auto") == "premul";
    let mut alpha_mode = 0;
    if let Some(tag) = data.strip_prefix(b"BAALPH01") {
        alpha_mode = u32::from_le_bytes(tag.get(..4).context("truncated image alpha tag")?.try_into()?);
        data = &tag[4..];
    }
    let premultiply_output = environment && !premul && alpha_mode < 2 && space != "Non-Color";
    Ok((data,move |v: Vec4| {
        let rgb = if premul && !environment && v.w > 0. { v.truncate()/v.w } else { v.truncate() };
        Vec3::from_array(color.apply(rgb.to_array())).extend(if alpha_mode == 3 { 1. } else { v.w })
    },premultiply_output))
}

impl Texture {
    pub(super) fn load(node: &Node, snapshot: &Snapshot) -> Result<Self> {
        let (bytes,transform,_) = texture_source(node,snapshot,false)?;
        let extension = choice(node,"extension",&["periodic","clamp","black","mirror"],"periodic")?;
        let interpolation = choice(node,"interpolation",&["linear","closest","cubic","smart"],"linear")?;
        Self::decode(bytes,transform,extension,interpolation)
    }

    fn load_environment(node: &Node, snapshot: &Snapshot) -> Result<(Self,bool)> {
        let (bytes,transform,premultiply) = texture_source(node,snapshot,true)?;
        let interpolation = choice(node,"interpolation",&["linear","closest","cubic","smart"],"linear")?;
        Ok((Self::decode(bytes,transform,0,interpolation)?,premultiply))
    }

    fn decode(data: &[u8], transform: impl Fn(Vec4) -> Vec4, extension: usize, interpolation: usize) -> Result<Self> {
        let is_hdr = data.starts_with(&[0x76,0x2f,0x31,0x01]) || data.starts_with(b"#?RADIANCE") || data.starts_with(b"#?RGBE");
        let ((width,height),pixels) = if is_hdr {
            let image = image::load_from_memory(data)?.into_rgba32f();
            let size = image.dimensions();
            (size,image.as_raw().as_chunks::<4>().0.iter().map(|&px| transform(Vec4::from_array(px))).collect())
        } else {
            let image = ba_imaging::texture::decode(data)?;
            let size = image.dimensions();
            (size,image.as_raw().as_chunks::<4>().0.iter().map(|px| transform(Vec4::from_array(px.map(|v| f32::from(v)/255.)))).collect())
        };
        ensure!(width != 0 && height != 0, "empty realtime image texture");
        let size = [width as i32,height as i32];
        Ok(Self { pixels,size,extension,interpolation })
    }

    pub(super) fn workbench(image: crate::dom::media::ImagePixels, color: ba_imaging::view::ColorTransform, extension: usize, nearest: bool) -> Self {
        let stride = image.width as usize*4;
        let pixels = image.rgba.chunks_exact(stride).rev().flat_map(|row| row.as_chunks::<4>().0)
            .map(|&[r,g,b,a]| Vec3::from_array(color.apply([r,g,b])).extend(a)).collect();
        Self { pixels,size:[image.width as i32,image.height as i32],extension,interpolation:usize::from(nearest) }
    }

    pub(super) fn studio(image: image::DynamicImage) -> Result<Self> {
        let image = image.into_rgba32f();
        let (w,h) = image.dimensions();
        ensure!(w != 0 && h != 0,"empty studio light");
        let pixels = image.as_raw().as_chunks::<4>().0.iter().map(|&p| Vec4::from_array(p)).collect();
        Ok(Self { pixels,size:[w as i32,h as i32],extension:0,interpolation:0 })
    }

    pub(super) fn blur(&mut self, amount: f32) {
        let max_levels = self.size[0].max(self.size[1]).ilog2();
        let levels = (amount.clamp(0.,1.) * max_levels as f32).round() as u32;
        for _ in 0..levels {
            let [w,h] = self.size.map(|n| n as usize);
            let [dw,dh] = [w.div_ceil(2),h.div_ceil(2)];
            let mut pixels = Vec::with_capacity(dw*dh);
            for y in 0..dh {
                for x in 0..dw {
                    let [x0,x1,y0,y1] = [x*2,(x*2+1).min(w-1),y*2,(y*2+1).min(h-1)];
                    pixels.push((self.pixels[y0*w+x0]+self.pixels[y0*w+x1]+self.pixels[y1*w+x0]+self.pixels[y1*w+x1])*0.25);
                }
            }
            self.size = [dw as i32,dh as i32];
            self.pixels = pixels.into_boxed_slice();
        }
    }

    pub(super) fn sample_environment(&self, direction: Vec3, mirror: bool) -> Vec4 {
        let dir = direction.normalize_or_zero();
        let uv = if mirror {
            let div = (2. * (0.5 * (1. - dir.y)).max(0.).sqrt()).max(1e-8);
            Vec2::new(dir.x,dir.z) * (0.5 / div) + Vec2::splat(0.5)
        } else if dir.x != 0. && dir.y != 0. {
            Vec2::new(0.5 - dir.y.atan2(dir.x)/std::f32::consts::TAU,
                0.5 + dir.z.atan2(dir.x.hypot(dir.y))/std::f32::consts::PI)
        } else { Vec2::ZERO };
        self.sample_impl(uv,if mirror { [1,1] } else { [0,1] })
    }

    pub(super) fn sample(&self, uv: Vec2) -> Vec4 { self.sample_impl(uv,[self.extension;2]) }

    fn sample_impl(&self, uv: Vec2, extension: [usize;2]) -> Vec4 {
        let index = |p: i32, size: i32, extension| -> Option<usize> {
            Some(match extension {
                0 => p.rem_euclid(size),
                1 => p.clamp(0,size-1),
                2 => if !(0..size).contains(&p) { return None } else { p },
                _ => { let x=p.rem_euclid(2*size); x.min(2*size-1-x) }
            } as usize)
        };
        let pixel = |x,y| {
            let Some(x) = index(x,self.size[0],extension[0]) else { return Vec4::ZERO; };
            let Some(y) = index(y,self.size[1],extension[1]) else { return Vec4::ZERO; };
            self.pixels[y*self.size[0] as usize+x]
        };
        let xy = Vec2::new(uv.x,1.-uv.y)*Vec2::new(self.size[0] as f32,self.size[1] as f32) - Vec2::splat(0.5);
        if self.interpolation == 1 { let p=xy.round().as_ivec2(); return pixel(p.x,p.y); }
        let p = xy.floor().as_ivec2();
        let f = xy - p.as_vec2();
        if self.interpolation == 0 {
            return pixel(p.x,p.y).lerp(pixel(p.x+1,p.y),f.x).lerp(pixel(p.x,p.y+1).lerp(pixel(p.x+1,p.y+1),f.x),f.y);
        }
        let weights = |x: f32| [
            (1.-x).powi(3)/6.,
            (3.*x.powi(3)-6.*x*x+4.)/6.,
            (-3.*x.powi(3)+3.*x*x+3.*x+1.)/6.,
            x.powi(3)/6.,
        ];
        let [wx,wy] = [weights(f.x),weights(f.y)];
        let mut out = Vec4::ZERO;
        for (y, wy) in wy.into_iter().enumerate() {
            for (x, wx) in wx.into_iter().enumerate() { out += pixel(p.x + x as i32-1,p.y + y as i32-1) * (wx*wy); }
        }
        out
    }
}

struct Compiler<'a> {
    graph: &'a MaterialGraph,
    snapshot: &'a Snapshot,
    code: Vec<Op>,
    active: FxHashSet<(u32, &'static str)>,
    slots: FxHashMap<(u32, &'static str), usize>,
    uv: bool,
    pixels: bool,
    bumps: Vec<(Input, Input)>,
}

fn token<'a>(node: &'a Node, key: &str, default: &'a str) -> &'a str {
    match node.params.get(key) { Some(Value::Enum(s) | Value::Str(s)) => s, _ => default }
}
fn boolean(node: &Node, key: &str, default: bool) -> bool {
    match node.params.get(key) { Some(Value::Bool(value)) => *value, _ => default }
}
fn scalar(v: Vec4) -> f32 {
    if v.x == v.y && v.x == v.z { v.x } else { v.truncate().dot(LUMA) }
}
fn number(v: f32) -> Vec4 { Vec3::splat(v).extend(1.) }
fn choice(node: &Node, key: &str, choices: &[&str], default: &str) -> Result<usize> {
    let value = token(node, key, default);
    choices.iter().position(|&entry| entry == value).with_context(|| format!("unsupported {} parameter {key}={value}", node.ty))
}

impl<'a> Compiler<'a> {
    fn sources(&mut self, id: u32, key: &str) -> Result<Option<usize>> {
        self.graph.links.iter().find(|link| link.dst == id && link.inlet == key)
            .map(|link| self.node(link.src, link.out)).transpose()
    }

    fn input(&mut self, id: u32, key: &str, default: Input) -> Result<Input> {
        if let Some(slot) = self.sources(id, key)? { return Ok(Input::Slot(slot)); }
        Ok(match self.graph.nodes[&id].params.get(key) {
            Some(Value::F32(v)) => Input::Constant(number(*v)),
            Some(Value::F3(v)) => Input::Constant(Vec3::from_array(*v).extend(1.)),
            Some(Value::I32(v)) => Input::Constant(number(*v as f32)),
            _ => default,
        })
    }

    fn node(&mut self, id: u32, out: &'static str) -> Result<usize> {
        if let Some(&slot) = self.slots.get(&(id, out)) { return Ok(slot); }
        ensure!(self.active.insert((id, out)), "cyclic realtime shader dependency");
        let node = &self.graph.nodes[&id];
        let k = |v| Input::Constant(number(v));
        let vector = Input::Generated;
        let volume_emission = node.ty == "emission" && super::volume::is_volume_node(self.snapshot,self.graph,id);
        if let Some(op) = self.curve(id)? { return Ok(self.push(id,out,op)); }
        let mut input = |key, default| self.input(id, key, default);
        let op = match node.ty {
            "color" | "value" => Op::Copy(input("value", k(0.))?),
            "texture_coordinate" => Op::Coord(match out {
                "generated" => Coord::Generated, "object" if boolean(node,"use_transform",false) => {
                    let column = |key| match node.params.get(key) { Some(Value::F3(v)) => Vec3::from_array(*v), _ => Vec3::ZERO };
                    let matrix = Mat4::from_cols(column("ob_tfm_x").extend(0.),column("ob_tfm_y").extend(0.),
                        column("ob_tfm_z").extend(0.),column("ob_tfm_t").extend(1.));
                    Coord::Transformed(matrix.inverse())
                }
                "object" => Coord::Object, "normal" => Coord::ObjectNormal,
                "UV" | "uv" => Coord::Uv,
                "camera" | "window" | "reflection" => {
                    let kind = match out { "camera" => Ctx::CameraCoord, "window" => Ctx::WindowCoord, _ => Ctx::Reflection };
                    self.pixels |= out == "window";
                    return Ok(self.push(id,out,Op::Node(Kind::Context(kind),Box::new([]))));
                }
                _ => bail!("unsupported realtime texture coordinate {out}"),
            }),
            "point_info" => Op::PointInfo(out),
            "geometry" if out == "position" => Op::Coord(Coord::Position),
            "geometry" if matches!(out, "normal" | "true_normal") => Op::Coord(Coord::Normal),
            "geometry" if matches!(out, "incoming" | "backfacing" | "tangent") => Op::Node(Kind::Context(match out {
                "incoming" => Ctx::Incoming, "backfacing" => Ctx::Backfacing, _ => Ctx::Tangent,
            }),Box::new([])),
            "math" => {
                let op = choice(node, "math_type", MATH, "add")? as i32;
                ensure!(math(op, 1., 1., 1.).is_some(), "unsupported realtime Math operation");
                Op::Math(op, boolean(node, "use_clamp", false), [input("value1", k(0.5))?, input("value2", k(0.5))?, input("value3", k(0.5))?])
            }
            "map_range" => Op::Range(choice(node, "range_type", &["linear", "stepped", "smoothstep", "smootherstep"], "linear")? as i32,
                boolean(node, "clamp", true), [input("value", k(1.))?, input("from_min", k(0.))?, input("from_max", k(1.))?,
                input("to_min", k(0.))?, input("to_max", k(1.))?, input("steps", k(4.))?]),
            "checker_texture" => Op::Checker([input("vector", vector)?, input("scale", k(5.))?, input("color1", k(0.8))?, input("color2", k(0.2))?], out == "color"),
            "gradient_texture" => Op::Gradient(input("vector", vector)?, choice(node, "gradient_type",
                &["linear", "quadratic", "easing", "diagonal", "radial", "quadratic_sphere", "spherical"], "linear")?),
            "noise_texture" => Op::Noise([input("vector", vector)?, input("w", k(0.))?, input("scale", k(5.))?, input("detail", k(2.))?,
                input("roughness", k(0.5))?, input("lacunarity", k(2.))?, input("offset", k(0.))?, input("gain", k(1.))?, input("distortion", k(0.))?],
                choice(node, "dimensions", &["1D", "2D", "3D", "4D"], "3D")? + 1,
                choice(node, "type", &["multifractal", "fBM", "hybrid_multifractal", "ridged_multifractal", "hetero_terrain"], "fBM")? as i32,
                boolean(node, "use_normalize", true), out == "color"),
            "wave_texture" => Op::Wave([input("vector", vector)?, input("scale", k(5.))?, input("distortion", k(0.))?, input("detail", k(2.))?,
                input("detail_scale", k(1.))?, input("detail_roughness", k(0.5))?, input("phase", k(0.))?],
                [choice(node, "wave_type", &["bands", "rings"], "bands")? as i32,
                choice(node, "bands_direction", &["x", "y", "z", "diagonal"], "x")? as i32,
                choice(node, "rings_direction", &["x", "y", "z", "spherical"], "x")? as i32,
                choice(node, "profile", &["sine", "saw", "tri"], "sine")? as i32]),
            "rgb_ramp" => {
                let fac = input("fac", k(0.5))?;
                let Some(Value::Array(hash)) = node.params.get("color_ramp") else { bail!("color ramp has no lookup table"); };
                let raw = self.snapshot.bytes(*hash).context("missing color ramp lookup table")?;
                ensure!(!raw.is_empty() && raw.len() % 16 == 0, "invalid color ramp lookup table");
                let colors = raw.as_chunks::<16>().0.iter().map(|p| {
                    Vec4::from_array(std::array::from_fn(|i| f32::from_le_bytes(p.as_chunks::<4>().0[i])))
                }).collect();
                Op::Ramp(fac, colors, boolean(node, "interpolate", true), out == "alpha")
            }
            "combine_xyz" => Op::Join([input("x", k(0.))?, input("y", k(0.))?, input("z", k(0.))?]),
            "separate_xyz" => Op::Split(input("vector", k(0.))?, match out { "y" => 1, "z" => 2, _ => 0 }),
            "invert" => Op::Invert(input("fac", k(1.))?, input("color", k(0.))?),
            "clamp" => Op::Clamp([input("value", k(1.))?, input("min", k(0.))?, input("max", k(1.))?], token(node, "clamp_type", "minmax") == "range"),
            "mix_float" => Op::Mix([input("fac", k(0.5))?, input("a", k(0.))?, input("b", k(0.))?], boolean(node, "use_clamp", true)),
            "squeeze" => Op::Squeeze([input("value", k(0.))?, input("width", k(1.))?, input("center", k(0.))?]),
            "mapping" => Op::Mapping(choice(node,"mapping_type",&["point","texture","vector","normal"],"point")?,
                [input("vector",k(0.))?,input("location",k(0.))?,input("rotation",k(0.))?,input("scale",k(1.))?]),
            "displacement" => {
                let normal = input("normal",Input::Normal)?;
                Op::Displacement([input("height",k(0.))?,input("midlevel",k(0.5))?,input("scale",k(1.))?,normal],
                    token(node,"space","object") == "object")
            }
            "vector_displacement" => {
                let space = choice(node,"space",&["tangent","object","world"],"tangent")?;
                Op::VectorDisplacement([input("vector",k(0.))?,input("midlevel",k(0.))?,input("scale",k(1.))?],space)
            }
            "image_texture" => {
                let blend = match node.params.get("projection_blend") { Some(Value::F32(v)) => *v, _ => 0. };
                let projection = match token(node,"projection","flat") {
                    "box" => Projection::Box(blend), "sphere" => Projection::Sphere, "tube" => Projection::Tube, _ => Projection::Flat,
                };
                Op::Image(input("vector",Input::Uv)?,TextureSet::load(node,self.snapshot)?,out == "alpha",projection)
            }
            "attribute" => {
                let name = token(node,"attribute","");
                let missing = match node.params.get("missing") { Some(Value::F3(v)) => Vec3::from_array(*v), _ => Vec3::ZERO };
                let alpha = match node.params.get("missing_alpha") { Some(Value::F32(v)) => *v, _ => 0. };
                if let Some(name) = name.strip_prefix(super::LIGHT_ATTRIBUTE_PREFIX) {
                    Op::LightAttribute(name.into(), out)
                } else {
                    Op::Attribute(name.into(),missing.extend(alpha),out)
                }
            }
            "environment_texture" => {
                if node.params.contains_key("filename") {
                    let vector = input("vector",Input::Position)?;
                    let (texture,premultiply) = Texture::load_environment(node,self.snapshot)?;
                    Op::Environment(vector,texture,
                        token(node,"projection","equirectangular") == "mirror_ball",out == "alpha",premultiply)
                } else {
                    Op::Copy(Input::Constant(if out == "alpha" { Vec4::ONE } else { Vec4::new(1.,0.,1.,1.) }))
                }
            }
            "mix_color" => Op::Node(Kind::MixColor {
                    blend:choice(node,"blend_type",nodes::BLEND_TYPES,"mix")? as i32,
                    clamp_factor:boolean(node,"use_clamp",true), clamp_result:boolean(node,"use_clamp_result",false),
                }, Box::new([input("fac",k(0.5))?,input("a",k(0.))?,input("b",k(0.))?])),
            "mix" => Op::Node(Kind::MixColor {
                    blend:choice(node,"mix_type",nodes::BLEND_TYPES,"mix")? as i32,
                    clamp_factor:true, clamp_result:boolean(node,"use_clamp",false),
                }, Box::new([input("fac",k(0.5))?,input("color1",k(0.))?,input("color2",k(0.))?])),
            "mix_vector" | "mix_vector_non_uniform" => Op::Node(Kind::MixVector {
                    clamp:boolean(node,"use_clamp",true), non_uniform:node.ty == "mix_vector_non_uniform",
                }, Box::new([input("fac",k(0.5))?,input("a",k(0.))?,input("b",k(0.))?])),
            "vector_math" => Op::Node(Kind::VectorMath {
                    op:choice(node,"math_type",nodes::VECTOR_MATH,"add")?, value:out == "value",
                }, Box::new([input("vector1",k(0.))?,input("vector2",k(0.))?,input("vector3",k(0.))?,input("scale",k(1.))?])),
            "boolean_math" => Op::Node(Kind::BoolMath(choice(node,"math_type",BOOL_OPS,"and")?),
                Box::new([input("boolean1",k(0.))?,input("boolean2",k(0.))?])),
            "integer_math" => Op::Node(Kind::IntMath(choice(node,"math_type",INT_OPS,"add")? as i16),
                Box::new([input("value1",k(0.))?,input("value2",k(0.))?,input("value3",k(0.))?])),
            "get_vector_component" => Op::Node(Kind::GetVectorComponent,
                Box::new([input("vector",k(0.))?,input("index",k(0.))?])),
            "scene_time" => {
                let timing = self.snapshot.root_record();
                let frame = timing.frame as f32 + timing.subframe;
                Op::Copy(k(if out == "frame" { frame } else { frame / (timing.fps_num as f32 / timing.fps_den as f32) }))
            }
            "vector_rotate" => Op::Node(Kind::VectorRotate {
                    axis:choice(node,"rotate_type",ROTATE_TYPES,"axis")?, invert:boolean(node,"invert",false),
                }, Box::new([input("vector",k(0.))?,input("center",k(0.))?,input("axis",k(0.))?,
                    input("angle",k(0.))?,input("rotation",k(0.))?])),
            "radial_tiling" => Op::Node(Kind::Radial {
                    out: match out { "segment_coordinates" => 0, "segment_id" => 1, "max_unit_parameter" => 2, _ => 3 },
                    normalize:boolean(node,"use_normalize",false),
                }, Box::new([input("vector",k(0.))?,input("r_gon_sides",k(5.))?,input("r_gon_roundness",k(0.))?])),
            "combine_color" => Op::Node(Kind::CombineColor(color_space(node)?),
                Box::new([input("r",k(0.))?,input("g",k(0.))?,input("b",k(0.))?])),
            "separate_color" => Op::Node(Kind::SeparateColor(color_space(node)?,match out { "g" => 1, "b" => 2, _ => 0 }),
                Box::new([input("color",k(0.8))?])),
            "hsv" => Op::Node(Kind::Hsv,Box::new([input("hue",k(0.5))?,input("saturation",k(1.))?,input("value",k(1.))?,
                input("fac",k(1.))?,input("color",k(0.8))?])),
            "gamma" => Op::Node(Kind::Gamma,Box::new([input("color",k(1.))?,input("gamma",k(1.))?])),
            "brightness_contrast" => Op::Node(Kind::BrightContrast,
                Box::new([input("color",k(1.))?,input("bright",k(0.))?,input("contrast",k(0.))?])),
            "vector_map_range" => Op::Node(Kind::VectorMapRange {
                    interpolation:choice(node,"range_type",&["linear","stepped","smoothstep","smootherstep"],"linear")? as i32,
                    clamp:boolean(node,"use_clamp",true),
                }, Box::new([input("vector",k(0.))?,input("from_min",k(0.))?,input("from_max",k(1.))?,
                    input("to_min",k(0.))?,input("to_max",k(1.))?,input("steps",k(4.))?])),
            "voronoi_texture" => Op::Node(Kind::Voronoi {
                    dim:choice(node,"dimensions",&["1D","2D","3D","4D"],"3D")?+1,
                    feature:choice(node,"feature",&["f1","f2","smooth_f1","distance_to_edge","n_sphere_radius"],"f1")? as i32,
                    metric:choice(node,"metric",&["euclidean","manhattan","chebychev","minkowski"],"euclidean")? as i32,
                    normalize:boolean(node,"use_normalize",false),
                    output:match out { "color" => VoronoiOutput::Color, "position" => VoronoiOutput::Position,
                        "w" => VoronoiOutput::W, "radius" => VoronoiOutput::Radius, _ => VoronoiOutput::Distance },
                }, Box::new([input("vector",vector)?,input("w",k(0.))?,input("scale",k(5.))?,input("detail",k(0.))?,
                    input("roughness",k(0.5))?,input("lacunarity",k(2.))?,input("smoothness",k(1.))?,
                    input("exponent",k(0.5))?,input("randomness",k(1.))?])),
            "brick_texture" => {
                let real = |key,default| match node.params.get(key) { Some(Value::F32(v)) => *v, _ => default };
                let integer = |key,default| match node.params.get(key) { Some(Value::I32(v)) => *v, _ => default };
                let inputs = Box::new([input("vector",vector)?,input("color1",k(0.8))?,input("color2",k(0.2))?,
                    input("mortar",k(0.))?,input("scale",k(5.))?,input("mortar_size",k(0.02))?,input("mortar_smooth",k(0.1))?,
                    input("bias",k(0.))?,input("brick_width",k(0.5))?,input("row_height",k(0.25))?]);
                Op::Node(Kind::Brick { offset:real("offset",0.5), squash:real("squash",1.),
                    offset_frequency:integer("offset_frequency",2), squash_frequency:integer("squash_frequency",2),
                    factor:out == "fac" }, inputs)
            }
            "magic_texture" => {
                let depth = match node.params.get("depth") { Some(Value::I32(v)) => *v, _ => 2 };
                Op::Node(Kind::Magic { depth, factor:out == "fac" },
                    Box::new([input("vector",vector)?,input("scale",k(5.))?,input("distortion",k(1.))?]))
            }
            "white_noise_texture" => Op::Node(Kind::WhiteNoise {
                    dim:choice(node,"dimensions",&["1D","2D","3D","4D"],"3D")?+1, color:out == "color",
                }, Box::new([input("vector",vector)?,input("w",k(0.))?])),
            "blackbody" => Op::Node(Kind::Blackbody,Box::new([input("temperature",k(1500.))?])),
            // EEVEE's light falloff passes the strength through.
            "light_falloff" => Op::Copy(input("strength",k(100.))?),
            "normal" => {
                let direction = match node.params.get("direction") { Some(Value::F3(v)) => Vec3::from_array(*v), _ => Vec3::Z };
                Op::Node(Kind::Normal { direction, dot:out == "dot" },Box::new([input("normal",Input::Normal)?]))
            }
            "vector_transform" => {
                let space = |key,default| choice(node,key,&["world","object","camera","light"],default);
                let kind = token(node,"transform_type","vector");
                Op::Node(Kind::VectorTransform { point:kind == "point", normal:kind == "normal",
                    from:space("convert_from","world")?, to:space("convert_to","object")? },
                    Box::new([input("vector",k(0.))?]))
            }
            "fresnel" => Op::Node(Kind::Context(Ctx::Fresnel),Box::new([input("IOR",k(1.5))?,input("normal",Input::Normal)?])),
            "layer_weight" => Op::Node(Kind::Context(if out == "facing" { Ctx::LayerFacing } else { Ctx::LayerFresnel }),
                Box::new([input("blend",k(0.5))?,input("normal",Input::Normal)?])),
            "light_path" => Op::Node(Kind::Context(match out {
                "is_camera_ray" => Ctx::CameraRay, "ray_length" => Ctx::RayLength, _ => Ctx::OtherRay,
            }),Box::new([])),
            "camera_info" => Op::Node(Kind::Context(match out {
                "view_z_depth" => Ctx::ViewDepth, "view_distance" => Ctx::ViewDistance, _ => Ctx::ViewVector,
            }),Box::new([])),
            "object_info" => Op::Node(Kind::Context(match out {
                "location" => Ctx::Location, "color" => Ctx::Color, "alpha" => Ctx::Alpha,
                "object_index" => Ctx::ObjectIndex, "material_index" => Ctx::MaterialIndex, _ => Ctx::Random,
            }),Box::new([])),
            "bump" => {
                // The EEVEE bump kernel evaluates world-space derivatives.
                let inputs = [input("strength",k(1.))?,input("distance",k(0.001))?,input("filter_width",k(0.1))?,
                    input("height",k(1.))?,input("normal",Input::Normal)?];
                self.pixels = true;
                self.bumps.push((inputs[3],inputs[2]));
                Op::Bump(self.bumps.len()-1,boolean(node,"invert",false),inputs)
            }
            "normal_map" => {
                let space = choice(node,"space",&["tangent","object","world","blender_object","blender_world"],"tangent")?;
                let inputs = [input("strength",k(1.))?,input("color",Input::Constant(Vec4::new(0.5,0.5,1.,1.)))?];
                if space == 0 { self.pixels = true; self.uv = true; }
                Op::NormalMap(space,token(node,"convention","opengl") == "directx",inputs)
            }
            "principled_bsdf" => {
                // EEVEE ignores anisotropy and the coat normal is taken as the shading normal.
                let fields = [input("base_color", k(0.8))?, input("metallic", k(0.))?, input("roughness", k(0.5))?, input("ior", k(1.5))?,
                    input("specular_ior_level", k(0.5))?, input("alpha", k(1.))?, input("specular_tint", k(1.))?,
                    input("emission_color", k(1.))?, input("emission_strength", k(0.))?, input("coat", k(0.))?,
                    input("coat_roughness", k(0.03))?, input("coat_ior", k(1.5))?, input("coat_tint", k(1.))?,
                    input("sheen_weight", k(0.))?, input("sheen_roughness", k(0.5))?, input("sheen_tint", k(1.))?,
                    input("subsurface_weight", k(0.))?, input("transmission", k(0.))?, input("thin_wall", k(0.))?];
                Op::Principled(Box::new(fields),token(node,"distribution","multi_ggx") != "ggx")
            }
            // EEVEE shades toon and sheen as diffuse; subsurface keeps the
            // diffuse response of its screen-space blur.
            "diffuse_bsdf" | "toon_bsdf" | "sheen_bsdf" | "subsurface_scattering" => Op::Diffuse(input("color", k(0.8))?),
            "glossy_bsdf" => Op::Glossy(input("color", k(1.))?, input("roughness", k(0.5))?,
                token(node,"distribution","multi_ggx") == "multi_ggx"),
            "metallic_bsdf" => {
                let fields = [input("color", k(0.6))?, input("edge_tint", k(0.7))?, input("ior", k(2.))?,
                    input("k", k(3.))?, input("roughness", k(0.5))?];
                Op::Metallic(Box::new(fields),token(node,"fresnel_type","f82") == "physical_conductor",
                    token(node,"distribution","multi_ggx") == "multi_ggx")
            }
            "glass_bsdf" | "refraction_bsdf" => {
                let fields = [input("color", k(1.))?, input("roughness", k(0.))?, input("IOR", k(1.45))?];
                Op::Glass(Box::new(fields),node.ty == "glass_bsdf",token(node,"distribution","multi_ggx") == "multi_ggx")
            }
            "translucent_bsdf" => Op::Translucent(input("color", k(0.8))?),
            "eevee_specular" => {
                let fields = [input("base_color", k(0.8))?, input("specular", k(0.03))?, input("roughness", k(0.2))?,
                    input("emissive_color", k(0.))?, input("transparency", k(0.))?, input("clear_coat", k(0.))?,
                    input("clear_coat_roughness", k(0.))?];
                Op::EeveeSpecular(Box::new(fields))
            }
            "light_iter_internal_input" => Op::LightIndex,
            "light_info" => Op::LightInfo(out,input("light_index",k(-1.))?),
            "light_evaluation" => Op::LightEval(
                out, token(node,"mode","diffuse") == "glossy",
                [input("position",Input::Position)?,input("normal",Input::Normal)?,
                    input("roughness",k(0.5))?,input("light_index",k(-1.))?],
            ),
            "shadow_raycast" => {
                let op = Op::LightShadow(input("position",Input::Position)?,input("softness",k(1.))?,
                    input("light_index",k(-1.))?);
                self.pixels = true;
                op
            },
            "light_accumulation" => Op::LightAccumulation(Box::new([
                input("diffuse_light",k(0.))?,input("diffuse_color",k(1.))?,
                input("glossy_light",k(0.))?,input("glossy_color",k(1.))?,
                input("transmission_light",k(0.))?,input("transmission_color",k(1.))?,
                input("weight",k(1.))?,input("light_index",k(-1.))?,
            ])),
            "emission" if volume_emission => Op::Empty,
            "absorption_volume" | "scatter_volume" | "principled_volume" => Op::Empty,
            "emission" | "background_shader" => Op::Emission(input("color", k(1.))?, input("strength", k(1.))?),
            "transparent_bsdf" | "holdout" => Op::Empty,
            "mix_closure" | "add_closure" => {
                let factor = if node.ty == "mix_closure" { Some(input("fac", k(0.5))?) } else { None };
                Op::Closure(self.sources(id, "closure1")?, self.sources(id, "closure2")?, factor)
            }
            _ => bail!("unsupported realtime shader node {} output {out}", node.ty),
        };
        self.uv |= matches!(&op, Op::Coord(Coord::Uv) | Op::Image(Input::Uv, _, _, _));
        Ok(self.push(id,out,op))
    }

    fn push(&mut self, id: u32, out: &'static str, op: Op) -> usize {
        let slot = self.code.len();
        self.code.push(op);
        self.slots.insert((id, out), slot);
        self.active.remove(&(id, out));
        slot
    }

    /// Curve nodes are lowered to a mix whose B input is the baked ramp.
    fn curve(&mut self, id: u32) -> Result<Option<Op>> {
        let node = &self.graph.nodes[&id];
        if !matches!(node.ty,"mix_color" | "mix_float") { return Ok(None); }
        let Some(link) = self.graph.links.iter().find(|link| link.dst == id && link.inlet == "b") else { return Ok(None); };
        let Some(Value::Asset(hash)) = self.graph.nodes[&link.src].params.get("filename") else { return Ok(None); };
        let Some(bytes) = self.snapshot.bytes(*hash).filter(|bytes| bytes.starts_with(b"BACRV001")) else { return Ok(None); };
        let curve = Curve::parse(bytes).context("invalid shader curve")?;
        let k = |v| Input::Constant(number(v));
        let inputs = Box::new([self.input(id,"fac",k(1.))?,self.input(id,"a",k(0.))?]);
        Ok(Some(Op::Node(Kind::Curve(Box::new(curve)),inputs)))
    }
}

fn color_space(node: &Node) -> Result<ColorSpace> {
    Ok(match choice(node,"color_type",&["rgb","hsv","hsl"],"rgb")? { 1 => ColorSpace::Hsv, 2 => ColorSpace::Hsl, _ => ColorSpace::Rgb })
}

const MATH: &[&str] = &["add", "subtract", "multiply", "divide", "sine", "cosine", "tangent", "arcsine", "arccosine", "arctangent",
    "power", "logarithm", "minimum", "maximum", "round", "less_than", "greater_than", "modulo", "absolute", "arctan2", "floor", "ceil", "fraction",
    "sqrt", "inversesqrt", "sign", "exponent", "radians", "degrees", "sinh", "cosh", "tanh", "trunc", "snap", "wrap", "compare", "multiply_add", "pingpong", "smoothmin", "smoothmax", "floored_modulo"];

#[derive(Clone, Copy)]
pub(super) struct Coordinates { inverse: Mat4, forward: Mat4, origin: Vec3, scale: Vec3, object: ObjectInfo, group: u32, world_ray: bool }

/// Per-object values read by the Object Info node.
#[derive(Clone, Copy, Default)]
pub(super) struct ObjectInfo { pub color: Vec4, pub index: f32, pub random: f32 }

/// The camera frame a program shades in: `world` maps view space to world.
/// Vertex evaluation passes world positions and keeps authored normals.
#[derive(Clone, Copy)]
pub(super) struct Frame<'a> {
    pub world: Mat4, pub orthographic: bool, pub material_index: f32, pub vertex: bool,
    pub attributes: Option<&'a super::attributes::Attributes<'a>>,
    pub point_attributes: Option<&'a (dyn Fn(&str) -> Option<Vec4> + Sync)>,
    pub point_clouds: Option<&'a super::pointcloud::Clouds<'a>>,
    pub lighting: Option<super::Lighting<'a>>,
}

impl Coordinates {
    pub fn new(inverse: Mat4, origin: Vec3, half_extent: Vec3) -> Self {
        let scale = Vec3::from_array(half_extent.to_array().map(|v| {
            if v == 0. { 0.5 } else { 0.5 / v.abs().max(0.00001).copysign(v) }
        }));
        let forward = if inverse == Mat4::ZERO { Mat4::ZERO } else { inverse.inverse() };
        Self { inverse,forward,origin,scale,object:ObjectInfo::default(),group:0,world_ray:false }
    }

    pub fn with_object(mut self, object: ObjectInfo) -> Self {
        self.object = object;
        self
    }

    pub fn with_group(mut self, group: u32) -> Self {
        self.group = group;
        self
    }
}

struct Points { position: [Vec3; LANES], normal: [Vec3; LANES], object: [Vec3; LANES], generated: [Vec3; LANES], uv: [Vec2; LANES],
    view: [Vec3; LANES], incoming: [Vec3; LANES], backfacing: [bool; LANES], pixel: [Pixel; LANES] }

#[derive(Clone, Copy, Default)]
pub(super) struct IteratedLight {
    pub diffuse: Vec3,
    pub specular: Vec3,
    diffuse_color: Vec3,
    specular_color: Vec3,
    count: u32,
}

impl IteratedLight {
    pub fn diffuse_color(self) -> Vec3 { self.diffuse_color / self.count.max(1) as f32 }
    pub fn specular_color(self) -> Vec3 { self.specular_color / self.count.max(1) as f32 }
}

#[derive(Default)]
pub(super) struct Scratch {
    values: Vec<[Vec4; LANES]>, closures: Vec<[Material; LANES]>, heights: Vec<[[f32; LANES]; 2]>,
    iterated: [IteratedLight; LANES], current_light: Option<usize>,
    closure_weights: Vec<f32>,
}

fn principled(fields: &[Input;19], multiscatter: bool, read: impl Fn(Input) -> Vec4) -> Principled {
    let [base,metal,rough,ior,spec,alpha,tint,emit,strength,coat,coat_rough,coat_ior,coat_tint,
        sheen,sheen_rough,sheen_tint,sss,transmission,thin_wall] = *fields;
    let n = |input| scalar(read(input));
    let color = |input| read(input).truncate();
    Principled {
        base:color(base),metallic:n(metal),roughness:n(rough),ior:n(ior).max(1e-6),
        specular_level:n(spec),alpha:n(alpha),specular_tint:color(tint),
        emission:color(emit)*n(strength),coat_weight:n(coat),coat_roughness:n(coat_rough),
        coat_ior:n(coat_ior),coat_tint:color(coat_tint),sheen_weight:n(sheen),
        sheen_roughness:n(sheen_rough),sheen_tint:color(sheen_tint),subsurface_weight:n(sss),
        multiscatter,transmission:n(transmission),thin_wall:n(thin_wall)!=0.,
    }
}

impl Program {
    pub fn uses_attributes(&self) -> bool { self.code.iter().any(|op| matches!(op,Op::Attribute(..))) }
    pub(super) fn light_attributes(&self) -> impl Iterator<Item = &str> {
        self.code.iter().filter_map(|op| match op {
            Op::LightAttribute(name, _) => Some(name.as_ref()),
            _ => None,
        })
    }
    pub(super) fn iterates_lights(&self) -> bool { !self.light_slots.is_empty() }

    pub(super) fn uniform_opaque(&self) -> Option<&principled::Opaque> {
        self.uniform.as_ref()?.1.as_deref()
    }

    /// Whether the surface refracts or transmits light from behind.
    pub fn transmits(&self) -> bool {
        self.code.iter().any(|op| match op {
            Op::Glass(..) | Op::Translucent(_) => true,
            Op::Principled(fields,_) => !matches!(fields[17], Input::Constant(v) if scalar(v) <= 0.),
            _ => false,
        })
    }

    pub fn translucent(&self) -> bool {
        self.code.iter().any(|op| match op {
            Op::Empty => true,
            Op::Principled(fields,_) => !matches!(fields[5], Input::Constant(v) if scalar(v) >= 1.),
            Op::EeveeSpecular(fields) => !matches!(fields[4], Input::Constant(v) if scalar(v) <= 0.),
            _ => false,
        })
    }

    fn compile_with(graph: &MaterialGraph, snapshot: &Snapshot,
        root: impl FnOnce(&mut Compiler<'_>) -> Result<usize>,
    ) -> Result<Self> {
        let mut c = Compiler { graph,snapshot,code:Vec::new(),active:FxHashSet::default(),slots:FxHashMap::default(),
            uv:false,pixels:false,bumps:Vec::new() };
        let root = root(&mut c)?;
        let light_slots = c.code.iter().enumerate().filter_map(|(slot,op)|
            matches!(op,Op::LightAccumulation(_)).then_some(slot)).collect();
        let uniform = match c.code.as_slice() {
            [Op::Principled(fields,multi)] if root==0 && fields.iter().all(|f| matches!(f,Input::Constant(_))) => {
                let p = principled(fields,*multi,|input| match input { Input::Constant(value)=>value,_=>unreachable!() });
                Some((p,p.prepare_opaque().map(Box::new)))
            }
            _ => None,
        };
        Ok(Self { code:c.code,root,uv:c.uv,pixels:c.pixels,light_slots,bumps:c.bumps,uniform })
    }

    fn compile_output(graph: &MaterialGraph,snapshot: &Snapshot,inlet: &'static str) -> Result<Self> {
        Self::compile_with(graph,snapshot,|c| c.sources(0,inlet)?.with_context(|| format!("missing realtime material {inlet}")))
    }

    /// The shading normal linked into the surface's BSDF, if any.
    pub(super) fn compile_normal(graph: &MaterialGraph, snapshot: &Snapshot) -> Result<Option<Self>> {
        let mut pending: Vec<u32> = graph.links.iter().filter(|link| link.dst == 0 && link.inlet == "surface")
            .map(|link| link.src).collect();
        let mut seen = FxHashSet::default();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) { continue; }
            if let Some(link) = graph.links.iter().find(|link| link.dst == id && link.inlet == "normal") {
                return Self::compile_with(graph,snapshot,|c| c.node(link.src,link.out)).map(Some);
            }
            pending.extend(graph.links.iter().filter(|link| link.dst == id && matches!(link.inlet,"closure1" | "closure2"))
                .map(|link| link.src));
        }
        Ok(None)
    }

    /// The displacement graph, whose derivative perturbs the shading normal.
    pub(super) fn compile_bump(graph: &MaterialGraph, snapshot: &Snapshot) -> Result<Option<Self>> {
        if !graph.links.iter().any(|link| link.dst == 0 && link.inlet == "displacement") { return Ok(None); }
        Self::compile_output(graph,snapshot,"displacement").map(Some)
    }

    pub fn compile(graph: &MaterialGraph, snapshot: &Snapshot) -> Result<Self> {
        Self::compile_output(graph,snapshot,"surface")
    }

    pub(super) fn world_radiance(&self, scratch: &mut Scratch, direction: Vec3) -> Vec3 {
        let surface = Surface::shader_input(direction.to_array(),direction.to_array());
        let coords = Coordinates { inverse:Mat4::IDENTITY, forward:Mat4::IDENTITY, origin:Vec3::ZERO,
            scale:Vec3::ONE, object:ObjectInfo::default(), group:0, world_ray:true };
        let frame = Frame { world:Mat4::IDENTITY, orthographic:false, material_index:0., vertex:true,
            attributes:None, point_attributes:None, point_clouds:None, lighting:None };
        let uv = [Vec4::ZERO];
        self.evaluate(scratch,&[surface],&uv,&[],frame,coords);
        super::rgb(scratch.closures[self.root][0].emission)
    }

    pub(super) fn compile_aov(graph: &MaterialGraph, snapshot: &Snapshot, name: &str, color: bool) -> Result<Option<Self>> {
        let Some((&id,_)) = graph.nodes.iter().find(|(_,node)| node.ty == "aov_output" && token(node,"name","") == name)
        else { return Ok(None); };
        Self::compile_with(graph,snapshot,|c| {
            let input = c.input(id, if color { "color" } else { "value" }, Input::Constant(Vec4::W))?;
            c.code.push(Op::Copy(input));
            Ok(c.code.len()-1)
        }).map(Some)
    }

    pub(super) fn run_aov(&self, scratch: &mut Scratch, surfaces: &[Surface], uv: &[Vec4], pixels: &[Pixel],
        output: &mut [[f32;4]], frame: Frame, coords: Coordinates, color: bool,
    ) {
        for (tile,(surfaces,output)) in surfaces.chunks(LANES).zip(output.chunks_mut(LANES)).enumerate() {
            let uv = if self.uv { &uv[tile*LANES..][..surfaces.len()] } else { &[] };
            let pixels = if pixels.is_empty() { &[] } else { &pixels[tile*LANES..][..surfaces.len()] };
            self.evaluate(scratch,surfaces,uv,pixels,frame,coords);
            for (pixel,&value) in output.iter_mut().zip(&scratch.values[self.root]) {
                *pixel = if color { value.truncate().extend(1.).to_array() } else { [scalar(value),0.,0.,1.] };
            }
        }
    }

    pub(super) fn has_vertex_displacement(graph: &MaterialGraph) -> bool {
        graph.links.iter().find(|link| link.dst == 0 && link.inlet == "displacement")
            .is_some_and(|link| token(&graph.nodes[&link.src],"displacement_method","bump") != "bump")
    }

    pub fn compile_displacement(graph: &MaterialGraph,snapshot: &Snapshot) -> Result<Option<Self>> {
        if !Self::has_vertex_displacement(graph) { return Ok(None); }
        Self::compile_output(graph,snapshot,"displacement").map(Some)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run(&self, scratch: &mut Scratch, surfaces: &[Surface], uv: &[Vec4], pixels: &[Pixel], output: &mut [Material],
        frame: Frame, coords: Coordinates,
    ) {
        self.run_with_light_passes(scratch,surfaces,uv,pixels,output,frame,coords,&mut []);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_with_light_passes(&self, scratch: &mut Scratch, surfaces: &[Surface], uv: &[Vec4],
        pixels: &[Pixel], output: &mut [Material], frame: Frame, coords: Coordinates, passes: &mut [IteratedLight],
    ) {
        if let Some((uniform,opaque)) = &self.uniform {
            let cosine = |surface: &Surface| {
                let view = if frame.orthographic { Vec3::Z } else { -Vec3::from_array(surface.view) };
                let toward = frame.world.transform_vector3(view.normalize_or_zero()).normalize_or_zero();
                let normal = frame.world.transform_vector3(Vec3::from_array(surface.normal)).normalize_or_zero();
                let cos = normal.dot(toward);
                if frame.vertex { cos } else { cos.abs() }
            };
            if let Some(opaque) = opaque {
                for (surface,out) in surfaces.iter().zip(output) {
                    *out = if surface.normal == [0.;3] { Material::EMPTY } else { opaque.evaluate(cosine(surface)) };
                }
            } else {
                for (surface,out) in surfaces.iter().zip(output) {
                    *out = if surface.normal == [0.;3] { Material::EMPTY } else { uniform.evaluate(cosine(surface)) };
                }
            }
            return;
        }
        for (tile,(surfaces,output)) in surfaces.chunks(LANES).zip(output.chunks_mut(LANES)).enumerate() {
            let uv = if self.uv { &uv[tile*LANES..][..surfaces.len()] } else { &[] };
            let pixels = if pixels.is_empty() { &[] } else { &pixels[tile*LANES..][..surfaces.len()] };
            self.evaluate(scratch,surfaces,uv,pixels,frame,coords);
            output.copy_from_slice(&scratch.closures[self.root][..output.len()]);
            if self.iterates_lights() {
                if !passes.is_empty() {
                    passes[tile*LANES..][..output.len()].copy_from_slice(&scratch.iterated[..output.len()]);
                }
                for (out, light) in output.iter_mut().zip(scratch.iterated) {
                    let rgb = super::rgb(out.emission) + light.diffuse + light.specular;
                    out.emission = rgb.extend(out.emission[3]).to_array();
                }
            }
        }
    }

    /// Replace each surface normal with this normal program's world-space output.
    pub(super) fn shade_normals(&self, scratch: &mut Scratch, surfaces: &mut [Surface], uv: &[Vec4], pixels: &[Pixel],
        frame: Frame, coords: Coordinates,
    ) {
        let view = frame.world.inverse();
        for (tile,surfaces) in surfaces.chunks_mut(LANES).enumerate() {
            let range = tile*LANES..tile*LANES+surfaces.len();
            let uv = if self.uv { &uv[range.clone()] } else { &[] };
            self.evaluate(scratch,surfaces,uv,&pixels[range],frame,coords);
            for (surface,value) in surfaces.iter_mut().zip(scratch.values[self.root]) {
                let normal = view.transform_vector3(value.truncate()).normalize_or_zero();
                if normal != Vec3::ZERO && surface.normal != [0.;3] { surface.normal = normal.to_array(); }
            }
        }
    }

    /// Blender's `displacement_bump`: perturb the normal by the displacement
    /// height differences over a tenth of a pixel.
    pub(super) fn bump_normals(&self, scratch: &mut Scratch, surfaces: &mut [Surface], uv: &[Vec4], pixels: &[Pixel],
        frame: Frame, coords: Coordinates,
    ) {
        const WIDTH: f32 = 0.1;
        let view = frame.world.inverse();
        for (tile,surfaces) in surfaces.chunks_mut(LANES).enumerate() {
            let range = tile*LANES..tile*LANES+surfaces.len();
            let uv: &[Vec4] = if self.uv { &uv[range.clone()] } else { &[] };
            let pixels = &pixels[range];
            let normals: [Vec3; LANES] = std::array::from_fn(|i| surfaces.get(i).map_or(Vec3::ZERO,|surface| {
                let n = Vec3::from_array(surface.normal);
                let v = if frame.orthographic { Vec3::Z } else { -Vec3::from_array(surface.view) };
                frame.world.transform_vector3(if n.dot(v) < 0. { -n } else { n }).normalize_or_zero()
            }));
            let mut heights = [[0.; LANES]; 3];
            for (step,heights) in heights.iter_mut().enumerate() {
                let (moved,moved_uv) = offset(surfaces,uv,pixels,step,WIDTH);
                self.evaluate(scratch,&moved[..surfaces.len()],&moved_uv[..uv.len()],pixels,frame,coords);
                for (lane,height) in heights.iter_mut().enumerate().take(surfaces.len()) {
                    *height = scratch.values[self.root][lane].truncate().dot(normals[lane]);
                }
            }
            for (lane,surface) in surfaces.iter_mut().enumerate() {
                if surface.normal == [0.;3] { continue; }
                let normal = perturb(normals[lane],frame.world.transform_vector3(pixels[lane].dpdx),
                    frame.world.transform_vector3(pixels[lane].dpdy),
                    Vec2::new(heights[1][lane]-heights[0][lane],heights[2][lane]-heights[0][lane]),WIDTH,1.);
                surface.normal = view.transform_vector3(normal).normalize_or_zero().to_array();
            }
        }
    }

    /// Run the program over one tile, sampling bump heights at the derivative
    /// offsets first.
    fn evaluate(&self, scratch: &mut Scratch, surfaces: &[Surface], uv: &[Vec4], pixels: &[Pixel], frame: Frame, coords: Coordinates) {
        if self.iterates_lights() {
            scratch.iterated.fill(IteratedLight::default());
        }
        if !self.bumps.is_empty() && !pixels.is_empty() {
            scratch.heights.resize(self.bumps.len(),[[0.;LANES];2]);
            for (index,&(height,width)) in self.bumps.iter().enumerate() {
                let width = match width { Input::Constant(v) => v.x, _ => 0.1 };
                for axis in 0..2 {
                    let (moved,moved_uv) = offset(surfaces,uv,pixels,axis+1,width);
                    let points = self.run_tile(scratch,&moved[..surfaces.len()],&moved_uv[..uv.len()],pixels,frame,coords,[Vec3::ZERO;2]);
                    for lane in 0..surfaces.len() {
                        scratch.heights[index][axis][lane] = scalar(height.get(&scratch.values,&points,lane));
                    }
                }
            }
        }
        if self.iterates_lights() {
            if let Some(lighting) = frame.lighting {
                for index in 0..lighting.lights.len() {
                    if !lighting.receives(index,coords.group) { continue; }
                    scratch.current_light = Some(index);
                    let points = self.run_tile(scratch,surfaces,uv,pixels,frame,coords,[Vec3::ZERO;2]);
                    self.accumulate_light(scratch,&points,lighting,index,surfaces);
                }
                scratch.current_light = None;
            }
        }
        self.run_tile(scratch,surfaces,uv,pixels,frame,coords,[Vec3::ZERO;2]);
    }

    fn accumulate_light(&self, scratch: &mut Scratch, points: &Points, lighting: super::Lighting<'_>,
        current: usize, surfaces: &[Surface],
    ) {
        let direct = matches!(self.code[self.root],Op::LightAccumulation(_));
        let weights = &mut scratch.closure_weights;
        if !direct { weights.resize(self.code.len(),0.); }
        let light = &lighting.lights[current];
        let properties = &lighting.properties[current];
        if properties.color * properties.point_power == Vec3::ZERO { return; }
        for (lane, surface) in surfaces.iter().enumerate() {
            // Blender's light iterator discards local lights outside the cone or
            // influence radius before running Material Lighting shaders. It does
            // not multiply the evaluation's Factor output by the Mask.
            if properties.vector(light, Vec3::from_array(surface.view)).2 < 1e-6 { continue; }
            let read = |input: Input| input.get(&scratch.values,points,lane);
            if !direct {
                weights.fill(0.);
                weights[self.root] = 1.;
                // Slots are topologically sorted. Add all incoming closure
                // weights before evaluating a possibly shared child.
                for (slot, op) in self.code.iter().enumerate().rev() {
                    if let Op::Closure(a,b,fac) = op {
                        let w = weights[slot];
                        let (wa,wb) = closure_mix(*fac,read);
                        if let Some(a) = a { weights[*a] += w*wa; }
                        if let Some(b) = b { weights[*b] += w*wb; }
                    }
                }
            }
            let sum = &mut scratch.iterated[lane];
            for &slot in &self.light_slots {
                let Op::LightAccumulation(inputs) = &self.code[slot] else { unreachable!() };
                let [dl,dc,gl,gc,tl,tc,weight,index] = **inputs;
                let Some(index) = light_index(index,read(index).x,current,lighting.properties.len()) else { continue; };
                let [d,g,t] = lighting.properties[index].factors;
                let closure_weight = if direct { 1. } else { weights[slot] };
                let weight = scalar(read(weight))*closure_weight;
                let color = |input| read(input).truncate().clamp(Vec3::ZERO, Vec3::ONE);
                let radiance = |input| read(input).truncate().max(Vec3::ZERO);
                let [dc,gc,tc] = [dc,gc,tc].map(|input| color(input)*weight);
                sum.diffuse += radiance(dl)*dc*d;
                sum.specular += radiance(gl)*gc*g + radiance(tl)*tc*t;
                sum.diffuse_color += dc;
                sum.specular_color += gc+tc;
                sum.count += 1;
            }
        }
    }

    pub fn displace(&self,scratch: &mut Scratch,surfaces: &[Surface;3],uv: &[Vec4;3],coords: Coordinates) -> [Vec3;3] {
        let tangent = if self.code.iter().any(|op| matches!(op,Op::VectorDisplacement(_,0))) {
            let [a,b,c] = surfaces.map(|s| Vec3::from_array(s.view));
            let [s,t] = [uv[1]-uv[0],uv[2]-uv[0]];
            let determinant = s.x*t.y-s.y*t.x;
            if determinant.abs() > 1e-20 {
                let e = coords.inverse.transform_vector3(b-a);
                let f = coords.inverse.transform_vector3(c-a);
                [(e*t.y-f*s.y)/determinant,(f*s.x-e*t.x)/determinant]
            } else { [Vec3::ZERO;2] }
        } else { [Vec3::ZERO;2] };
        let frame = Frame { world:Mat4::IDENTITY, orthographic:false, material_index:0., vertex:true,
            attributes:None,point_attributes:None,point_clouds:None,lighting:None };
        self.run_tile(scratch,surfaces,uv,&[],frame,coords,tangent);
        std::array::from_fn(|i| scratch.values[self.root][i].truncate())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_tile(&self,scratch: &mut Scratch,surfaces: &[Surface],uv: &[Vec4],pixels: &[Pixel],frame: Frame,
        coords: Coordinates,tangent: [Vec3;2],
    ) -> Points {
        let world = frame.world;
        let emitter = scratch.current_light.zip(frame.lighting);
        let view = if emitter.is_some() { world.inverse() } else { Mat4::IDENTITY };
        scratch.values.resize(self.code.len(),[Vec4::ZERO;LANES]);
        scratch.closures.resize(self.code.len(),[Material::EMPTY;LANES]);
        let mut points = Points { position: [Vec3::ZERO; LANES], normal: [Vec3::ZERO; LANES], object: [Vec3::ZERO; LANES],
            generated: [Vec3::ZERO; LANES], uv: [Vec2::ZERO; LANES], view: [Vec3::ZERO; LANES], incoming: [Vec3::Z; LANES],
            backfacing: [false; LANES], pixel: [Pixel::default(); LANES] };
        {
            for (i,surface) in surfaces.iter().enumerate() {
                if self.uv { points.uv[i] = uv[i].truncate().truncate(); }
                points.position[i] = world.transform_point3(Vec3::from_array(surface.view));
                let view = Vec3::from_array(surface.view);
                let toward = if frame.orthographic { Vec3::Z } else { (-view).normalize_or_zero() };
                let mut normal = Vec3::from_array(surface.normal);
                if !frame.vertex && normal.dot(toward) < 0. { points.backfacing[i] = true; normal = -normal; }
                points.view[i] = view;
                points.incoming[i] = world.transform_vector3(toward).normalize_or_zero();
                if let Some(&pixel) = pixels.get(i) { points.pixel[i] = pixel; }
                points.normal[i] = world.transform_vector3(normal);
                points.object[i] = coords.inverse.transform_point3(points.position[i]);
                // Blender interpolates orco exactly; snap the reconstruction noise
                // so faces on the texture-space boundary stay on it.
                points.generated[i] = if coords.world_ray {
                    points.position[i]
                } else {
                    let object = frame.point_clouds.and_then(|clouds| clouds.source(surface.material as usize,points.pixel[i].source))
                        .map_or(points.object[i],|(cloud,index)| cloud.local_center(index));
                    let generated = (object - coords.origin)*coords.scale + Vec3::splat(0.5);
                    (generated*262144.).round()/262144.
                };
            }
            for (slot, op) in self.code.iter().enumerate() {
                for lane in 0..surfaces.len() {
                    let read = |input: Input| input.get(&scratch.values, &points, lane);
                    let n = |input| scalar(read(input));
                    let select_light = |input| emitter.and_then(|(current,lighting)| {
                        light_index(input,read(input).x,current,lighting.properties.len()).map(|i| (i,lighting))
                    });
                    let v = match op {
                        Op::Copy(input) => read(*input),
                        Op::LightIndex => number(scratch.current_light.map_or(-1.,|index| index as f32)),
                        Op::LightAttribute(name, out) => {
                            let v = emitter.map_or(Vec4::ZERO, |(i, l)| l.properties[i].attribute(&l.lights[i], name));
                            match *out {
                                "alpha" => number(v.w),
                                "fac" => number(v.truncate().element_sum() / 3.),
                                _ => v.truncate().extend(1.),
                            }
                        }
                        Op::LightInfo(out,index) => select_light(*index).map_or(Vec4::ZERO, |(index,lighting)| {
                            let props = &lighting.properties[index];
                            match *out {
                                "color" => props.color.extend(1.),
                                "power" => number(props.point_power),
                                _ => props.position.extend(1.),
                            }
                        }),
                        Op::LightEval(out, glossy, [position,normal,roughness,index]) => select_light(*index).map_or(Vec4::ZERO, |(index,lighting)| {
                            let position = view.transform_point3(read(*position).truncate());
                            let props = &lighting.properties[index];
                            let light = &lighting.lights[index];
                            let (direction,distance,mask) = props.vector(light,position);
                            match *out {
                                "direction" => world.transform_vector3(direction).extend(0.),
                                "distance" => number(distance),
                                "mask" => number(mask),
                                _ => {
                                    let normal = view.transform_vector3(read(*normal).truncate()).normalize_or_zero();
                                    let toward = if frame.orthographic { Vec3::Z } else { (-position).normalize_or_zero() };
                                    number(props.factor(light,position,normal,toward,*glossy,n(*roughness)))
                                }
                            }
                        }),
                        Op::LightShadow(position,softness,index) => select_light(*index).map_or(Vec4::ONE,|(index,lighting)| {
                            let position = view.transform_point3(read(*position).truncate());
                            let normal = view.transform_vector3(points.normal[lane]);
                            Vec3::splat(lighting.visibility(index,position,normal,n(*softness),points.pixel[lane].shadow_texel)).extend(1.)
                        }),
                        Op::LightAccumulation(_) => {
                            scratch.closures[slot][lane] = Material {
                                diffuse:[0.,0.,0.,1.], ..Material::EMPTY
                            };
                            continue;
                        }
                        Op::Attribute(name,missing,out) => {
                            let source = points.pixel[lane].source;
                            let point = frame.point_clouds.and_then(|clouds| clouds.source(surfaces[lane].material as usize,source));
                            let value = frame.point_attributes.and_then(|attributes| attributes(name))
                                .or_else(|| point.and_then(|(cloud,index)| cloud.attribute(name,index)))
                                .or_else(|| frame.attributes.and_then(|attributes| {
                                    if name.starts_with(".cycles.obj.") || name.starts_with(".cycles.inst.") {
                                        attributes.uniform(name,coords.group)
                                    } else if point.is_none() { attributes.varying(name,source) } else { None }
                                })).unwrap_or(*missing);
                            match *out {
                                "alpha" => number(value.w),
                                "fac" => number(value.truncate().element_sum()/3.),
                                _ => value.truncate().extend(1.),
                            }
                        }
                        Op::PointInfo(out) => {
                            let point = frame.point_clouds.and_then(|clouds|
                                clouds.source(surfaces[lane].material as usize,points.pixel[lane].source));
                            match *out {
                                "position" => point.map_or(Vec3::ZERO,|(cloud,index)| cloud.point(index).0).extend(1.),
                                "radius" => number(point.map_or(0.,|(cloud,index)| cloud.point(index).1)),
                                _ => number(super::pointcloud::random(point.map_or(0,|(_,index)| index))),
                            }
                        }
                        Op::Coord(kind) => match *kind { Coord::Position => points.position[lane], Coord::Normal => points.normal[lane], Coord::Object => points.object[lane],
                            Coord::ObjectNormal => coords.forward.transpose().transform_vector3(points.normal[lane]).normalize_or_zero(),
                            Coord::Transformed(matrix) => matrix.transform_point3(points.position[lane]),
                            Coord::Generated => points.generated[lane], Coord::Uv => points.uv[lane].extend(0.) }.extend(1.),
                        Op::Node(kind, inputs) => {
                            let mut values = [Vec4::ZERO; 10];
                            for (value,&input) in values.iter_mut().zip(inputs.iter()) { *value = read(input); }
                            match kind {
                                Kind::Context(context) => shade_context(*context,&points,lane,&values,frame,coords),
                                &Kind::VectorTransform { point, normal, from, to } => {
                                    let flip = Mat4::from_scale(Vec3::new(1.,1.,-1.));
                                    let light = emitter.map(|(index, lighting)| &lighting.properties[index]);
                                    let into_world = match from {
                                        1 => coords.forward, 2 => world * flip,
                                        3 => light.map_or(Mat4::IDENTITY, |light| light.transform),
                                        _ => Mat4::IDENTITY,
                                    };
                                    let from_world = match to {
                                        1 => coords.inverse, 2 => flip * world.inverse(),
                                        3 => light.map_or(Mat4::IDENTITY, |light| light.transform.inverse()),
                                        _ => Mat4::IDENTITY,
                                    };
                                    let matrix = from_world*into_world;
                                    let value = values[0].truncate();
                                    if point { matrix.transform_point3(value) }
                                    else if normal { matrix.inverse().transpose().transform_vector3(value).normalize_or_zero() }
                                    else { matrix.transform_vector3(value) }.extend(1.)
                                }
                                kind => kind.eval(&values[..inputs.len()]),
                            }
                        }
                        &Op::Bump(index, invert, [strength,distance,width,height,normal]) => {
                            let base = read(normal).truncate().normalize_or_zero();
                            if pixels.is_empty() { base.extend(0.) } else {
                                let pixel = points.pixel[lane];
                                let height = n(height);
                                let flip = if invert != points.backfacing[lane] { -1. } else { 1. };
                                let [dx,dy] = scratch.heights[index];
                                let bumped = perturb(base,world.transform_vector3(pixel.dpdx),world.transform_vector3(pixel.dpdy),
                                    Vec2::new(dx[lane]-height,dy[lane]-height),n(width),n(distance)*flip);
                                base.lerp(bumped,n(strength).max(0.)).normalize_or(base).extend(0.)
                            }
                        }
                        &Op::NormalMap(space, directx, [strength,color]) => {
                            let base = points.normal[lane].normalize_or_zero();
                            let color = read(color).truncate();
                            let strength = n(strength);
                            let mut mapped = if space >= 3 { Vec3::new(2.,-2.,-2.)*color - Vec3::ONE } else { color*2. - Vec3::ONE };
                            if directx { mapped.y = -mapped.y; }
                            if space == 0 {
                                let pixel = points.pixel[lane];
                                let (a,b) = (world.transform_vector3(pixel.dpdx),world.transform_vector3(pixel.dpdy));
                                let determinant = pixel.uv_dx.perp_dot(pixel.uv_dy);
                                let tangent = (a*pixel.uv_dy.y - b*pixel.uv_dx.y)*determinant.signum();
                                let bitangent = (b*pixel.uv_dx.x - a*pixel.uv_dy.x)*determinant.signum();
                                let tangent = (tangent - base*base.dot(tangent)).normalize_or_zero();
                                if determinant == 0. || tangent == Vec3::ZERO { base.extend(0.) } else {
                                    let facing = if points.backfacing[lane] { -1. } else { 1. };
                                    let sign = if base.cross(tangent).dot(bitangent) < 0. { -1. } else { 1. };
                                    let bitangent = sign*base.cross(tangent*facing);
                                    mapped.x *= strength;
                                    mapped.y *= strength;
                                    mapped.z = 1. + (mapped.z-1.)*strength.clamp(0.,1.);
                                    (mapped.x*tangent*facing + mapped.y*bitangent + mapped.z*base).normalize_or(base).extend(0.)
                                }
                            } else {
                                if matches!(space,1 | 3) { mapped = coords.inverse.transpose().transform_vector3(mapped); }
                                base.lerp(mapped.normalize_or_zero(),strength.max(0.)).normalize_or(base).extend(0.)
                            }
                        }
                        Op::Math(op, clamp, [a,b,c]) => { let v = math(*op,n(*a),n(*b),n(*c)).expect("compiled Math operation"); number(if *clamp { v.clamp(0.,1.) } else { v }) },
                        Op::Range(op, clamp, inputs) => number(map_range(*op,*clamp,inputs.map(n))),
                        Op::Checker([p, scale, a, b], color) => {
                            let p = ((read(*p).truncate() * n(*scale) + Vec3::splat(1e-6)) * 0.999999).floor().as_ivec3().abs();
                            let odd = ((p.x ^ p.y ^ p.z) & 1) != 0;
                            if *color { read(if odd { *a } else { *b }) } else { number(u8::from(odd) as f32) }
                        }
                        Op::Gradient(input, mode) => {
                            let p = read(*input).truncate();
                            let d = (0.999999 - p.length()).max(0.);
                            number(match mode { 1 => p.x.max(0.).powi(2), 2 => { let x=p.x.clamp(0.,1.); x*x*(3.-2.*x) },
                                3 => (p.x+p.y)*0.5, 4 => 0.5+p.y.atan2(p.x)/std::f32::consts::TAU, 5 => d*d, 6 => d, _ => p.x }.clamp(0.,1.))
                        }
                        Op::Noise([p,w,scale,detail,rough,lac,offset,gain,dist], dim, ty, normalize, color) => {
                            let p = read(*p).truncate().extend(n(*w)) * n(*scale);
                            let p = if *dim == 1 { [p.w,0.,0.,0.] } else { p.to_array() };
                            let (detail,rough) = (n(*detail).clamp(0.,15.),n(*rough).max(0.));
                            if *color { Vec3::from_array(fractal_distorted_channels::<3>(*dim,p,detail,rough,n(*lac),n(*offset),n(*gain),n(*dist),*ty,*normalize)).extend(1.) }
                            else { number(fractal_distorted_channels::<1>(*dim,p,detail,rough,n(*lac),n(*offset),n(*gain),n(*dist),*ty,*normalize)[0]) }
                        }
                        Op::Wave([p,scale,dist,detail,detail_scale,rough,phase],[ty,bands,rings,profile]) => number(eval_wave(read(*p).truncate().to_array(),
                            n(*scale),n(*dist),n(*detail),n(*detail_scale),n(*rough),n(*phase),*ty,*bands,*rings,*profile)),
                        Op::Ramp(input, colors, interp, alpha) => {
                            let x = n(*input).clamp(0.,1.) * (colors.len()-1) as f32;
                            let i = x as usize;
                            let color = if *interp { colors[i].lerp(colors[(i+1).min(colors.len()-1)],x.fract()) } else { colors[i] };
                            if *alpha { number(color.w) } else { color }
                        }
                        Op::Join([x,y,z]) => Vec4::new(n(*x),n(*y),n(*z),1.),
                        Op::Split(input,axis) => number(read(*input)[*axis]),
                        Op::Mix([fac,a,b],clamp) => { let f=n(*fac); number(n(*a)+(n(*b)-n(*a))*if *clamp { f.clamp(0.,1.) } else { f }) },
                        Op::Squeeze([value,width,center]) =>
                            number(1. / (1. + (-(n(*value)-n(*center))*n(*width)).exp())),
                        Op::Environment(input,texture,mirror,alpha,premultiply) => {
                            let texel = texture.sample_environment(read(*input).truncate(),*mirror);
                            if *alpha { number(texel.w) } else {
                                (texel.truncate() * if *premultiply { texel.w } else { 1. }).extend(1.)
                            }
                        }
                        Op::Mapping(mode,[p,loc,rot,scale]) => {
                            let (p,loc,rot,scale) = (read(*p).truncate(),read(*loc).truncate(),read(*rot).truncate(),read(*scale).truncate());
                            let q = glam::Quat::from_euler(EulerRot::XYZ,rot.x,rot.y,rot.z);
                            let inv = Vec3::from_array(scale.to_array().map(|v| if v == 0. { 0. } else { v.recip() }));
                            match mode { 1 => (q.conjugate()*(p-loc))*inv, 2 => q*(p*scale), 3 => (q*(p*inv)).normalize_or_zero(), _ => q*(p*scale)+loc }.extend(1.)
                        }
                        Op::Image(p,texture,alpha,projection) => {
                            let p = read(*p).truncate();
                            let at = |uv: Vec2| texture.sample(uv,Vec4::ZERO);
                            let texel = match *projection {
                                Projection::Flat => at(Vec2::new(p.x,p.y)),
                                Projection::Sphere => at(map_sphere(p*2.-Vec3::ONE)),
                                Projection::Tube => at(map_tube(p*2.-Vec3::ONE)),
                                Projection::Box(blend) => {
                                    let n = coords.forward.transpose().transform_vector3(points.normal[lane]).normalize_or_zero();
                                    let flip = |u: f32, flipped: bool| if flipped { 1.-u } else { u };
                                    box_blend(n,[at(Vec2::new(flip(p.y,n.x < 0.),p.z)),at(Vec2::new(flip(p.x,n.y > 0.),p.z)),
                                        at(Vec2::new(flip(p.y,n.z > 0.),p.x))],blend)
                                }
                            };
                            if *alpha { number(texel.w) } else { texel }
                        }
                        Op::Invert(fac,color) => { let c=read(*color); c.lerp((Vec3::ONE-c.truncate()).extend(c.w),n(*fac)) },
                        Op::Clamp([v,a,b],range) => { let (a,b)=(n(*a),n(*b)); number(if *range { n(*v).max(a.min(b)).min(a.max(b)) } else { n(*v).max(a).min(b) }) },
                        Op::Displacement([height,mid,scale,normal],object) => {
                            let normal = read(*normal).truncate();
                            let height = (n(*height)-n(*mid))*n(*scale);
                            let dir = if *object {
                                coords.forward.transform_vector3(coords.inverse.transform_vector3(normal).normalize_or_zero())
                            } else { normal.normalize_or_zero() };
                            (dir*height).extend(0.)
                        }
                        Op::VectorDisplacement([v,mid,scale],space) => {
                            let vector = (read(*v).truncate()-Vec3::splat(n(*mid)))*n(*scale);
                            match *space {
                                0 => {
                                    let n = coords.forward.transpose().transform_vector3(points.normal[lane]).normalize_or_zero();
                                    let t = (tangent[0]-n*n.dot(tangent[0])).normalize_or_zero();
                                    let b = n.cross(t);
                                    let handedness = if b.dot(tangent[1]) < 0. { -1. } else { 1. };
                                    coords.forward.transform_vector3(vector.x*t+vector.y*n+(vector.z*handedness)*b)
                                }
                                1 => coords.forward.transform_vector3(vector),
                                _ => vector,
                            }.extend(0.)
                        }
                        _ => {
                            let cosine = points.normal[lane].normalize_or_zero().dot(points.incoming[lane]);
                            let material = match op {
                                Op::Principled(fields,multiscatter) => principled(fields,*multiscatter,read).evaluate(cosine),
                                Op::Diffuse(c) => Material { diffuse:read(*c).truncate().extend(1.).to_array(), ..Material::EMPTY },
                                Op::Glossy(c,r,multi) => principled::glossy(read(*c).truncate(),n(*r),cosine,*multi),
                                Op::Metallic(fields,conductor,multi) => {
                                    let [base,edge,ior,extinction,rough] = **fields;
                                    let color = |input| read(input).truncate();
                                    principled::metallic(color(base),color(edge),conductor.then(|| (color(ior),color(extinction))),
                                        n(rough),cosine,*multi)
                                }
                                Op::Glass(fields,reflect,multi) => {
                                    let [color,rough,ior] = **fields;
                                    principled::glass(read(color).truncate(),n(rough),n(ior),cosine,*reflect,*multi)
                                }
                                Op::Translucent(c) => Material { diffuse:[0.,0.,0.,1.],
                                    translucent:read(*c).truncate().max(Vec3::ZERO).extend(0.).to_array(), ..Material::EMPTY },
                                Op::EeveeSpecular(fields) => {
                                    let [diffuse,spec,rough,emissive,transparency,coat,coat_rough] = **fields;
                                    let color = |input| read(input).truncate();
                                    principled::specular(color(diffuse),color(spec),n(rough),color(emissive),n(transparency),
                                        n(coat),n(coat_rough),cosine,cosine)
                                }
                                Op::Emission(c,s) => Material { diffuse:[0.,0.,0.,1.],
                                    emission:(read(*c).truncate().max(Vec3::ZERO)*n(*s).max(0.)).extend(0.).to_array(),
                                    ..Material::EMPTY },
                                Op::Closure(a,b,f) => {
                                    let (wa,wb) = closure_mix(*f,read);
                                    let get=|child: &Option<usize>| child.map_or(Material::EMPTY,|i| scratch.closures[i][lane]);
                                    get(a).combine(get(b),wa,wb)
                                }
                                Op::Empty => Material::EMPTY,
                                _ => unreachable!(),
                            };
                            scratch.closures[slot][lane] = material;
                            continue;
                        }
                    };
                    scratch.values[slot][lane] = v;
                }
            }
        }
        points
    }
}

fn light_index(input: Input, value: f32, current: usize, count: usize) -> Option<usize> {
    let index = if matches!(input,Input::Constant(_)) && value == -1. {
        current
    } else if value >= 0. {
        value as usize
    } else { return None; };
    (index < count).then_some(index)
}

fn closure_mix(factor: Option<Input>, read: impl Fn(Input) -> Vec4) -> (f32,f32) {
    factor.map_or((1.,1.),|input| {
        let t = scalar(read(input)).clamp(0.,1.);
        (1.-t,t)
    })
}

fn offset(surfaces: &[Surface], uv: &[Vec4], pixels: &[Pixel], step: usize, width: f32) -> ([Surface; LANES], [Vec4; LANES]) {
    let mut moved = [surfaces[0]; LANES];
    let mut moved_uv = [Vec4::ZERO; LANES];
    for (lane,surface) in surfaces.iter().enumerate() {
        let pixel = pixels[lane];
        let (position,delta) = match step { 1 => (pixel.dpdx,pixel.uv_dx), 2 => (pixel.dpdy,pixel.uv_dy), _ => (Vec3::ZERO,Vec2::ZERO) };
        let mut surface = *surface;
        surface.view = (Vec3::from_array(surface.view)+position*width).to_array();
        moved[lane] = surface;
        if let Some(&value) = uv.get(lane) { moved_uv[lane] = value + (delta*width).extend(0.).extend(0.); }
    }
    (moved,moved_uv)
}

/// The surface gradient construction shared by the bump node and displacement.
fn perturb(normal: Vec3, dpdx: Vec3, dpdy: Vec3, delta: Vec2, width: f32, distance: f32) -> Vec3 {
    let rx = dpdy.cross(normal);
    let ry = normal.cross(dpdx);
    let det = dpdx.dot(rx);
    let gradient = delta.x*rx + delta.y*ry;
    let sign = if det > 0. { 1. } else if det < 0. { -1. } else { 0. };
    (width*det.abs()*normal - distance*sign*gradient).normalize_or(normal)
}

fn shade_context(context: Ctx, points: &Points, lane: usize, values: &[Vec4], frame: Frame, coords: Coordinates) -> Vec4 {
    let incoming = points.incoming[lane];
    let front = !points.backfacing[lane];
    let view = points.view[lane];
    let distance = if frame.orthographic { -view.z } else { view.length() };
    match context {
        Ctx::Fresnel => {
            let eta = scalar(values[0]).max(1e-5);
            number(nodes::fresnel(incoming.dot(values[1].truncate().normalize_or_zero()),if front { eta } else { 1./eta }))
        }
        Ctx::LayerFresnel => {
            let eta = (1.-scalar(values[0])).max(1e-5);
            number(nodes::fresnel(incoming.dot(values[1].truncate().normalize_or_zero()),if front { 1./eta } else { eta }))
        }
        Ctx::LayerFacing => {
            let mut blend = scalar(values[0]);
            let mut facing = incoming.dot(values[1].truncate().normalize_or_zero()).abs();
            if blend != 0.5 {
                blend = blend.clamp(0.,0.99999);
                blend = if blend < 0.5 { 2.*blend } else { 0.5/(1.-blend) };
                facing = facing.powf(blend);
            }
            number(1.-facing)
        }
        Ctx::Incoming => incoming.extend(0.),
        Ctx::Backfacing => number(u8::from(!front) as f32),
        Ctx::Tangent => {
            let orco = points.generated[lane];
            let tangent = coords.forward.transform_vector3(Vec3::new(0.5-orco.y,orco.x-0.5,0.));
            let normal = points.normal[lane].normalize_or_zero();
            (tangent - normal*normal.dot(tangent)).normalize_or_zero().extend(0.)
        }
        Ctx::CameraRay => number(1.),
        Ctx::OtherRay => number(0.),
        Ctx::RayLength | Ctx::ViewDistance => number(distance),
        Ctx::ViewVector => if frame.orthographic { Vec3::Z } else { (view*Vec3::new(1.,1.,-1.)).normalize_or_zero() }.extend(0.),
        Ctx::ViewDepth => number(-view.z),
        Ctx::Location => coords.forward.w_axis.truncate().extend(1.),
        Ctx::Color => coords.object.color.truncate().extend(1.),
        Ctx::Alpha => number(coords.object.color.w),
        Ctx::ObjectIndex => number(coords.object.index),
        Ctx::MaterialIndex => number(frame.material_index),
        Ctx::Random => number(coords.object.random),
        Ctx::CameraCoord => (view*Vec3::new(1.,1.,-1.)).extend(1.),
        Ctx::WindowCoord => points.pixel[lane].window.extend(0.).extend(1.),
        Ctx::Reflection => (2.*incoming.dot(points.normal[lane])*points.normal[lane] - incoming).extend(0.),
    }
}

fn map_sphere(v: Vec3) -> Vec2 {
    let len = v.length();
    if len <= 0. { return Vec2::ZERO; }
    let u = if v.x == 0. && v.y == 0. { 0. } else { (1. - v.x.atan2(v.y)/std::f32::consts::PI)/2. };
    Vec2::new(u,1. - (v.z/len).acos()/std::f32::consts::PI)
}

fn map_tube(v: Vec3) -> Vec2 {
    let len = (v.x*v.x + v.y*v.y).sqrt();
    if len <= 0. { return Vec2::ZERO; }
    Vec2::new((1. - (v.x/len).atan2(v.y/len)/std::f32::consts::PI)*0.5,(v.z+1.)*0.5)
}

/// Blender's `tex_box_blend` over the three axis projections.
fn box_blend(normal: Vec3, colors: [Vec4;3], blend: f32) -> Vec4 {
    let n = normal.abs();
    let n = n/(n.x+n.y+n.z).max(f32::MIN_POSITIVE);
    let limit = 0.5 + 0.5*blend;
    let mut weight = Vec3::new(n.x/(n.x+n.y),n.y/(n.y+n.z),n.z/(n.x+n.z));
    weight = ((weight - Vec3::splat(0.5*(1.-blend)))/blend.max(1e-8)).clamp(Vec3::ZERO,Vec3::ONE);
    if n.z < (1.-limit)*(n.y+n.x) {
        weight.z = 0.;
        weight.y = 1.-weight.x;
    } else if n.x < (1.-limit)*(n.y+n.z) {
        weight.x = 0.;
        weight.z = 1.-weight.y;
    } else if n.y < (1.-limit)*(n.x+n.z) {
        weight.y = 0.;
        weight.x = 1.-weight.z;
    } else {
        weight = ((2.-limit)*n + Vec3::splat(limit-1.))/blend.max(1e-8);
    }
    colors[0]*weight.x + colors[1]*weight.y + colors[2]*weight.z
}
