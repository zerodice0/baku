//! Screen-space Gaussian billboards for EEVEE and Workbench.
use super::{Camera, Material, Projection, Surface, SurfaceRaster, material, program};
use crate::blend_bridge::{BlendSidecar, pointcloud_instances::{BAPCLD02_FLAG_SPLAT, DecodedAttr, DecodedPointCloud, decode_bapcld02}};
use anyhow::Result;
use ba_scene_graph::{Id, Snapshot};
use glam::{Mat2, Mat3, Mat4, Quat, Vec2, Vec3, Vec4};

#[derive(Clone, Copy)]
struct Range {
    lo: Vec3,
    hi: Vec3,
}
impl Range {
    fn values(values: impl Iterator<Item = Vec3>) -> Self {
        values.fold(Self { lo: Vec3::splat(f32::INFINITY), hi: Vec3::splat(f32::NEG_INFINITY) }, |r, v| {
            Self { lo: r.lo.min(v), hi: r.hi.max(v) }
        })
    }
    fn quantize(self, v: Vec3, steps: f32) -> Vec3 {
        let span = self.hi - self.lo;
        let k = ((v - self.lo) / span * steps).round() / steps;
        let t = k * span + self.lo;
        Vec3::select(span.cmpeq(Vec3::ZERO), self.lo, t)
    }
}

fn columns<const N: usize>(bytes: &[u8]) -> impl Iterator<Item = [f32; N]> + '_ {
    bytes.chunks_exact(N * 4).map(|row| {
        std::array::from_fn(|i| f32::from_le_bytes(row[i * 4..][..4].try_into().unwrap()))
    })
}

fn vector(bytes: &[u8], i: usize) -> Vec3 {
    Vec3::from_array(columns(&bytes[i * 12..][..12]).next().unwrap())
}

struct Cloud<'a> {
    transform: Mat4,
    shader: Option<usize>,
    points: &'a [u8],
    attrs: Vec<DecodedAttr<'a>>,
    scale: Option<&'a [u8]>,
    rotation: Option<&'a [u8]>,
    base: Option<&'a [u8]>,
    sh: Vec<&'a [u8]>,
    position_range: Range,
    scale_range: Option<Range>,
    base_range: Option<Range>,
    sh_range: Range,
}

impl<'a> Cloud<'a> {
    fn new(pc: DecodedPointCloud<'a>, transform: [f32; 12], shader: Option<usize>) -> Self {
        let [a, b, c, x, d, e, f, y, g, h, i, z] = transform;
        let transform = Mat4::from_cols_array(&[a,d,g,0.,b,e,h,0.,c,f,i,0.,x,y,z,1.]);
        let attr = |name: &str, width| pc.attrs.iter()
            .find(|attr| attr.name == name && attr.components == width).map(|attr| attr.values_le);
        let scale = attr("scale", 3);
        let rotation = attr("rotation", 4);
        let base = attr("radiance:base", 4);
        let mut sh = Vec::new();
        for i in 0..15 {
            let name = format!("radiance:sh_{i}");
            let Some(column) = attr(&name, 3) else { break };
            sh.push(column);
        }
        let position_range = Range::values(columns(pc.points_le).map(|[x,y,z,_]| Vec3::new(x,y,z)));
        let scale_range = scale.map(|s| Range::values(columns(s).map(Vec3::from_array)
            .filter(|v| !v.cmpeq(Vec3::ZERO).any()).map(|v| v.abs().ln())));
        let base_range = base.map(|b| Range::values(columns(b).map(|[x,y,z,_]| Vec3::new(x,y,z))));
        let sh_range = Range::values(std::iter::once(Vec3::ZERO)
            .chain(sh.iter().flat_map(|s| columns(s).map(Vec3::from_array))));
        Self { transform, shader, points: pc.points_le, attrs: pc.attrs, scale, rotation, base, sh, position_range,
            scale_range, base_range, sh_range }
    }

    fn attribute(&self, name: &str, point: usize) -> Option<Vec4> {
        let attr = self.attrs.iter().find(|attr| attr.name == name)?;
        let width = attr.components as usize;
        let bytes = &attr.values_le[point * width * 4..][..width * 4];
        let component = |i: usize| f32::from_le_bytes(bytes[i * 4..][..4].try_into().unwrap());
        match width {
            1 => Some(Vec3::splat(component(0)).extend(1.)),
            2 => Some(Vec4::new(component(0), component(1), 0., 1.)),
            3 => Some(Vec3::from_array(columns(bytes).next().unwrap()).extend(1.)),
            4 => Some(Vec4::from_array(columns(bytes).next().unwrap())),
            _ => None,
        }
    }

    fn scale(&self, i: usize) -> Vec3 {
        let Some(bytes) = self.scale else { return Vec3::splat(1e-3); };
        let scale = vector(bytes, i);
        if scale.cmpeq(Vec3::ZERO).any() { return Vec3::ZERO; }
        self.scale_range.unwrap().quantize(scale.abs().ln(), 510.).exp()
    }

    fn rotation(&self, i: usize) -> Quat {
        let source = self.rotation.map_or(Vec4::W, |bytes| {
            let [w,x,y,z] = columns(&bytes[i * 16..][..16]).next().unwrap();
            Vec4::new(x,y,z,w).try_normalize().unwrap_or(Vec4::W)
        });
        let source = if source.w < 0. { -source } else { source };
        let xyz = source.truncate();
        let exp = xyz.normalize_or_zero() * (source.w.clamp(0., 1.).acos() * std::f32::consts::FRAC_2_PI);
        let exp = ((exp * 0.5 + 0.5) * 511.).round() * (2. / 511.) - 1.;
        let d = exp.length_squared();
        let t = (d + 1e-8).sqrt().recip();
        let (sin, cos) = (std::f32::consts::FRAC_PI_2 * t * d).sin_cos();
        Quat::from_vec4((exp * (sin * t)).extend(cos))
    }

    fn radiance(&self, i: usize, local_direction: Vec3) -> (Vec3, f32) {
        let (mut rgb, opacity) = self.base.map_or((Vec3::ZERO, 0.5), |bytes| {
            let [x,y,z,a] = columns(&bytes[i * 16..][..16]).next().unwrap();
            (self.base_range.unwrap().quantize(Vec3::new(x,y,z), 255.), a)
        });
        rgb *= 0.282_094_8;
        if !self.sh.is_empty() {
            let [x,y,z] = local_direction.to_array();
            let (xx, yy, zz) = (x*x, y*y, z*z);
            let basis = [
                -0.488_602_52*y, 0.488_602_52*z, -0.488_602_52*x,
                1.092_548_5*x*y, -1.092_548_5*y*z, 0.315_391_57*(2.*zz-xx-yy),
                -1.092_548_5*x*z, 0.546_274_24*(xx-yy),
                -0.590_043_6*y*(3.*xx-yy), 2.890_611_4*x*y*z,
                -0.457_045_8*y*(4.*zz-xx-yy), 0.373_176_34*z*(2.*zz-3.*xx-3.*yy),
                -0.457_045_8*x*(4.*zz-xx-yy), 1.445_305_7*z*(xx-yy),
                -0.590_043_6*x*(xx-3.*yy),
            ];
            for (&channel, weight) in self.sh.iter().zip(basis) {
                rgb += self.sh_range.quantize(vector(channel, i), 255.) * weight;
            }
        }
        let rgb = (rgb + 0.5).map(|value| super::workbench::half_float(crate::ply::srgb_to_linear(value)));
        (rgb, (opacity.clamp(0., 1.) * 255.).round() / 255.)
    }
}

struct Projected {
    center: Vec3,
    inverse: Mat2,
    extent: Vec2,
    color: Vec3,
    opacity: f32,
    normal: Vec3,
    cloud: usize,
    point: usize,
}

enum Shader {
    Constant(Material),
    Program(program::Program),
}

#[derive(Clone, Copy)]
pub(super) struct Hit {
    pub depth: f32,
    pub color: Vec3,
}

impl Hit {
    const EMPTY: Self = Self { depth: f32::INFINITY, color: Vec3::ZERO };
}

#[derive(PartialEq)]
struct View {
    transform: Mat4,
    projection: Vec2,
    origin: Vec2,
    clip: Vec2,
    perspective: bool,
}

pub(super) struct Pass<'a> {
    clouds: Vec<Cloud<'a>>,
    materials: Vec<Shader>,
    projected: Vec<Projected>,
    hits: Vec<Hit>,
    view: Option<View>,
    scratch: program::Scratch,
}
impl<'a> Pass<'a> {
    pub(super) fn new(snapshot: &'a Snapshot, sidecar: &BlendSidecar, workbench: bool,
        ordinary: &mut Vec<DecodedPointCloud<'a>>,
    ) -> Result<Self> {
        let mut clouds = Vec::new();
        let mut materials = Vec::new();
        let mut slots = rustc_hash::FxHashMap::<Id, Option<usize>>::default();
        let mut blended = None;
        for id in super::scene::ids(snapshot, snapshot.root_record().assets) {
            let Some(data) = snapshot.asset(id).filter(|data| data.starts_with(b"BAPCLD02")) else { continue };
            let Some(flags) = data.get(40..44) else { continue };
            let splat = u32::from_le_bytes(flags.try_into().unwrap()) & BAPCLD02_FLAG_SPLAT != 0;
            if !splat && workbench { continue; }
            let Some(pc) = decode_bapcld02(data) else { continue; };
            if !splat { ordinary.push(pc); continue; }
            let Some(entity) = snapshot.entity(pc.entity).filter(|entity| entity.visibility & 1 != 0) else { continue };
            let shader = if workbench || pc.material == [0; 16] {
                None
            } else {
                let blended = blended.get_or_insert_with(|| {
                    let ids = sidecar.material_ids();
                    sidecar.blend().ids("MA").filter(|ma| ma.int("surface_render_method") == 1)
                        .filter_map(|ma| ids.get(&*ma.id_name()).copied()).collect::<rustc_hash::FxHashSet<_>>()
                });
                // Blender 5.3's forward BLENDED surface path does not draw Gaussian materials.
                if blended.contains(&pc.material) { continue; }
                match slots.entry(pc.material) {
                    std::collections::hash_map::Entry::Occupied(slot) => *slot.get(),
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        let shader = if let Some(graph) = snapshot.material(pc.material) {
                            let shader = match material::surface(&graph) {
                                Ok(material) => Shader::Constant(material),
                                Err(_) => Shader::Program(program::Program::compile(&graph, snapshot)?),
                            };
                            let index = materials.len();
                            materials.push(shader);
                            Some(index)
                        } else { None };
                        *slot.insert(shader)
                    }
                }
            };
            clouds.push(Cloud::new(pc, entity.transform, shader));
        }
        Ok(Self { clouds, materials, projected: Vec::new(), hits: Vec::new(), view: None,
            scratch: program::Scratch::default() })
    }

    pub(super) fn is_empty(&self) -> bool { self.clouds.is_empty() }

    fn project(
        &mut self, raster: &SurfaceRaster, camera: Camera, size: [usize; 2], workbench: bool,
        shade: impl Fn(&Surface, &Material) -> Vec3,
    ) {
        let [width, height] = size;
        let half = Vec2::new(width as f32, height as f32) * 0.5;
        let projection = raster.pixel_scale() / half;
        let focal = projection * 0.5;
        let limit = Vec2::splat(1.3) / projection;
        let perspective = matches!(camera.projection, Projection::Perspective { .. });
        let view = View {
            transform: raster.world_to_view(), projection, perspective,
            origin: raster.project_view_point(Vec3::NEG_Z).truncate(),
            clip: Vec2::new(camera.near, camera.far),
        };
        if self.view.as_ref() == Some(&view) { return; }
        let view = self.view.insert(view).transform;
        self.projected.clear();
        for (cloud_index, cloud) in self.clouds.iter().enumerate() {
            let model_view = view * cloud.transform;
            let linear = Mat3::from_mat4(model_view);
            let inverse = linear.inverse();
            let normal_basis = inverse.transpose();
            for (i, [x,y,z,_]) in columns(cloud.points).enumerate() {
                let local = cloud.position_range.quantize(Vec3::new(x,y,z), 4_194_303.);
                let p = model_view.transform_point3(local);
                let depth = -p.z;
                if depth < camera.near || depth > camera.far { continue; }
                let center = raster.project_view_point(p);
                let incident = if perspective { -p.normalize_or_zero() } else { Vec3::Z };
                let (mut color, opacity) = cloud.radiance(i, -(inverse * incident).normalize_or_zero());
                if opacity < 1. / 255. { continue; }
                let scale = cloud.scale(i);
                if scale == Vec3::ZERO { continue; }
                let q = cloud.rotation(i);
                let transform = linear * Mat3::from_quat(q) * Mat3::from_diagonal(scale);
                let (dr, du) = if perspective {
                    let ratio = (p.truncate() / depth).clamp(-limit, limit);
                    (Vec3::new(1., 0., ratio.x) * (focal.x / depth),
                     Vec3::new(0., 1., ratio.y) * (focal.y / depth))
                } else { (Vec3::X * focal.x, Vec3::Y * focal.y) };
                let transform = transform.transpose();
                let (u, v) = (transform * dr, transform * du);
                let [a,b,c] = [u.length_squared(), u.dot(v), v.length_squared()];
                let mid = (a + c) * 0.5;
                let radius = Vec2::new((a - c) * 0.5, b).length();
                let major = mid + radius;
                let minor = (mid - radius).max(1e-8);
                let diagonal = Vec2::new(b, major - a).try_normalize().unwrap_or(Vec2::X);
                let mut first = diagonal * (3. * major.sqrt()).min(1.);
                let mut second = Vec2::new(diagonal.y, -diagonal.x) * (3. * minor.sqrt()).min(1.);
                if first.y < 0. { first = -first; }
                if second.y < 0. { second = -second; }
                if first.x < 0. { std::mem::swap(&mut first, &mut second); }
                let to_pixels = Vec2::new(half.x, -half.y);
                let axes = Mat2::from_cols(first * to_pixels, second * to_pixels);
                let inverse_axes = axes.inverse();
                let extent = 2. * (axes.x_axis.abs() + axes.y_axis.abs());
                if !inverse_axes.is_finite() || !center.is_finite() || !extent.is_finite()
                    || center.x + extent.x < 0. || center.y + extent.y < 0.
                    || center.x - extent.x >= width as f32 || center.y - extent.y >= height as f32
                { continue; }
                let short = if scale.x <= scale.y && scale.x <= scale.z { Vec3::X }
                    else if scale.y <= scale.z { Vec3::Y } else { Vec3::Z };
                let normal = (normal_basis * (q * short)).normalize_or_zero();
                let normal = if normal.dot(incident) < 0. { -normal } else { normal };
                if workbench {
                    let surface = Surface::shader_input(p.to_array(), normal.to_array());
                    let material = Material::workbench([0.8; 3], 1., 0., 0.4, 1.)
                        .with_workbench_texture(0.8 * color);
                    color = shade(&surface, &material);
                } else if let Some(radiance) = cloud.attribute("radiance", i) {
                    color = radiance.truncate();
                }
                self.projected.push(Projected { center, inverse: inverse_axes, extent, color, opacity,
                    normal, cloud: cloud_index, point: i });
            }
        }
    }

    pub(super) fn rasterize(
        &mut self, pixels: &mut [[f32; 4]], weights: &mut [f32], raster: &SurfaceRaster,
        camera: Camera, size: [usize; 2], offset: Vec2, workbench: Option<&super::workbench::Look>,
        frame: program::Frame, hash_noise: f32, shade: impl Fn(&Surface, &Material) -> Vec3,
    ) -> &[Hit] {
        if self.clouds.is_empty() { return &[]; }
        self.project(raster, camera, size, workbench.is_some(), &shade);
        if self.projected.is_empty() { return &[]; }
        let [width, height] = size;
        let xray = workbench.and_then(|look| look.xray);
        if xray.is_none() {
            self.hits.resize(width * height, Hit::EMPTY);
            self.hits.fill(Hit::EMPTY);
        }
        let perspective = matches!(camera.projection, Projection::Perspective { .. });
        let pixel_scale = raster.pixel_scale();
        for s in &self.projected {
            let center = s.center.truncate() - offset - 0.5;
            let min = (center - s.extent).floor().max(Vec2::ZERO).as_uvec2();
            let max = (center + s.extent).ceil().min(Vec2::new(width as f32, height as f32)).as_uvec2();
            let depth = s.center.z;
            let step = Vec2::splat(if perspective { depth } else { 1. }) / pixel_scale;
            let hash_scale = super::alpha_hash_scale((0.1 * step.max_element()).recip());
            let cloud = &self.clouds[s.cloud];
            let shader = cloud.shader.map(|index| &self.materials[index]);
            let coords = matches!(shader, Some(Shader::Program(_))).then(|| {
                let range = cloud.position_range;
                program::Coordinates::new(cloud.transform.inverse(), (range.lo + range.hi) * 0.5, (range.hi - range.lo) * 0.5)
            });
            for y in min.y..max.y {
                for x in min.x..max.x {
                    let index = (y as usize) * width + (x as usize);
                    if xray.is_none() && depth >= self.hits[index].depth { continue; }
                    let uv = s.inverse * (Vec2::new(x as f32, y as f32) - center);
                    if uv.abs().max_element() > 2. { continue; }
                    let alpha = (-uv.length_squared()).exp() * s.opacity;
                    if let Some(amount) = xray {
                        let alpha = alpha * amount;
                        let dst = Vec4::from_array(pixels[index]);
                        let weight = super::workbench_transparency_weight(depth) * alpha;
                        pixels[index] = (dst.truncate() + s.color * weight)
                            .extend(1. - (1. - dst.w) * (1. - alpha)).to_array();
                        weights[index] += weight;
                        continue;
                    }
                    if workbench.is_some() {
                        if alpha > hash_uv(uv) {
                            self.hits[index] = Hit { depth, color: s.color };
                        }
                        continue;
                    }
                    let (origin, ray) = raster.view_ray(x as usize, y as usize, offset);
                    let view = origin + ray * depth;
                    let mut alpha = (alpha * (256. / 255.)).min(1.);
                    let surface = Surface::shader_input(view.to_array(), s.normal.to_array());
                    let custom = shader.map(|shader| match shader {
                        Shader::Constant(material) => *material,
                        Shader::Program(program) => {
                            let pixel = program::Pixel {
                                dpdx: Vec3::X * step.x, dpdy: Vec3::Y * step.y,
                                window: Vec2::new(x as f32 / width as f32, 1. - y as f32 / height as f32),
                                ..Default::default()
                            };
                            let attributes = |name: &str| {
                                if name == "radiance" { Some(cloud.attribute(name, s.point).unwrap_or(s.color.extend(1.))) }
                                else { cloud.attribute(name, s.point) }
                            };
                            let mut material = Material::EMPTY;
                            program.run(&mut self.scratch, &[surface], &[Vec4::ZERO], &[pixel],
                                std::slice::from_mut(&mut material),
                                program::Frame { point_attributes: Some(&attributes), ..frame }, coords.unwrap());
                            material
                        }
                    });
                    if let Some(material) = custom { alpha *= material.diffuse[3]; }
                    let world = frame.world.transform_point3(view);
                    if alpha <= 0. || 1. - alpha > super::alpha_threshold(world, hash_scale, hash_noise) { continue; }
                    let color = custom.map_or(s.color, |material| shade(&surface, &material) / material.diffuse[3]);
                    self.hits[index] = Hit { depth, color };
                }
            }
        }
        &self.hits
    }
}

// Workbench's opaque workbench splat prepass dithers against a hash of billboard UV.
fn hash_uv(uv: Vec2) -> f32 {
    let seed = 0xdead_beefu32 + 8 + 13;
    let mut a = seed.wrapping_add(uv.x.to_bits());
    let mut b = seed.wrapping_add(uv.y.to_bits());
    let mut c = seed;
    c = (c ^ b).wrapping_sub(b.rotate_left(14));
    a = (a ^ c).wrapping_sub(c.rotate_left(11));
    b = (b ^ a).wrapping_sub(a.rotate_left(25));
    c = (c ^ b).wrapping_sub(b.rotate_left(16));
    a = (a ^ c).wrapping_sub(c.rotate_left(4));
    b = (b ^ a).wrapping_sub(a.rotate_left(14));
    c = (c ^ b).wrapping_sub(b.rotate_left(24));
    c as f32 / u32::MAX as f32
}
