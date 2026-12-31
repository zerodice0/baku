use crate::{bmesh::Mesh, preview_raster::{Camera, Projection, Surface, SurfaceRaster, SurfaceSource}, scene};
use anyhow::{Result, ensure};
use ba_scene_graph::{Id, MaterialGraph, Snapshot};
use glam::{Mat4, Vec2, Vec3, Vec4};
use rayon::prelude::*;
use std::{cell::RefCell,f32::consts::{FRAC_PI_4, PI, TAU},sync::Arc,time::Instant};

mod ao;
pub(crate) mod attributes;
mod screen;
mod sky;
pub(crate) use ao::AoOptions;
pub(crate) mod cryptomatte;
mod gpu;
mod lighting_nodes;
mod ltc_light;
use lighting_nodes::{Lighting, NodeLight};
pub(crate) mod probe;
mod program;
mod refraction;
mod shadows;
mod pointcloud;
mod splat;
mod taa;
pub(crate) mod timings;
mod trace;
mod volume;
pub(crate) mod material;
mod motion;
mod nodes;
pub(crate) mod panorama;
mod principled;
pub(crate) mod workbench;
pub(crate) use volume::{ObjectMedia,StudioEnvironment};
pub(crate) use probe::CaptureGeometry;
pub(crate) use trace::TraceOptions;
use material::Material;

// ShaderNodeAttribute stores the authored name in a 64-byte C string.
// This internal shader-graph namespace cannot overlap an authored name.
pub(crate) const LIGHT_ATTRIBUTE_PREFIX: &str =
    "@baku:eevee-material-shader:attribute-source=light-object-or-data:";
const _: () = assert!(LIGHT_ATTRIBUTE_PREFIX.len() >= 64);

pub(crate) fn release_gpu() { gpu::release(); }

pub(crate) fn release_transient_gpu() { gpu::release_transient(); }

pub fn warm_gpu() -> Result<(), String> { gpu::warm().map_err(|error| error.to_string()) }

#[derive(Default)]
pub(crate) struct RasterCache(RefCell<Option<CachedRaster>>);

struct CachedRaster {
    key: RasterKey,
    offsets: Vec<[u32;2]>,
    clipping: Vec<[u32;4]>,
    face_forward: Vec<bool>,
    raster: Arc<SurfaceRaster>,
}

#[derive(PartialEq, Eq)]
struct RasterKey {
    camera: [u32;16],
    size: [usize;2],
    uv: bool,
    fixed: bool,
    track_sources: bool,
}

impl RasterKey {
    fn new(camera: Camera, size: [usize;2], uv: bool, fixed: bool, track_sources: bool) -> Self {
        let [x,y,z] = camera.eye.to_array();
        let [tx,ty,tz] = camera.target.to_array();
        let [ux,uy,uz] = camera.up.to_array();
        let (projection,extent) = match camera.projection {
            Projection::Perspective { vertical_fov } => (0.,vertical_fov),
            Projection::Orthographic { height } => (1.,height),
        };
        let camera = [x,y,z,tx,ty,tz,ux,uy,uz,projection,extent,camera.near,camera.far,
            camera.shift.x,camera.shift.y,camera.pixel_aspect].map(f32::to_bits);
        Self { camera,size,uv,fixed,track_sources }
    }
}

impl RasterCache {
    fn get_or_build(&self, key: RasterKey, offsets: &[Vec2], clipping: &[Vec4], face_forward: &[bool],
        build: impl FnOnce() -> Result<SurfaceRaster>,
    ) -> Result<Arc<SurfaceRaster>> {
        let mut entry = self.0.borrow_mut();
        let plane_bits = || clipping.iter().map(|v| v.to_array().map(f32::to_bits));
        let offset_bits = || offsets.iter().map(|v| v.to_array().map(f32::to_bits));
        if let Some(cached) = entry.as_ref() && cached.key == key && cached.face_forward == face_forward
            && offset_bits().eq(cached.offsets.iter().copied()) && plane_bits().eq(cached.clipping.iter().copied())
        {
            return Ok(Arc::clone(&cached.raster));
        }
        // Do not retain both camera projections while preparing the new one.
        *entry = None;
        let raster = Arc::new(build()?);
        *entry = Some(CachedRaster { key,offsets:offset_bits().collect(),clipping:plane_bits().collect(),
            face_forward:face_forward.to_vec(),raster:Arc::clone(&raster) });
        Ok(raster)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Options<'a> {
    pub size: [usize; 2],
    pub samples: u32,
    pub gpu: bool,
    pub workbench: Option<&'a workbench::Look>,
    pub groups: &'a [u32],
    pub transparent: bool,
    pub hash_stroke_alpha: bool,
    pub background: Vec3,
    pub studio_environment: Option<StudioEnvironment<'a>>,
    pub scene_lights: bool,
    pub shadow_rays: u32,
    pub vertex_colors: &'a [[Vec4;3]],
    pub normals: &'a [[Vec3;3]],
    pub face_sources: &'a [attributes::FaceSource],
    pub object_media: &'a ObjectMedia,
    pub capture: &'a std::sync::OnceLock<CaptureGeometry>,
    pub raster_cache: Option<&'a RasterCache>,
    pub clipping: &'a [Vec4],
    pub textures: &'a workbench::TextureBindings,
    pub trace: Option<TraceOptions>,
    pub passes: &'a [crate::dom::render::RealtimePassSpec<'a>],
    pub motion: Option<(&'a [Arc<Snapshot>;2], [Camera;2])>,
    pub shutter: Option<(f32,u32,u32)>,
    pub mist: [f32; 3],
    pub denoise_weight_roughness: bool,
    pub ao: AoOptions,
    pub volume_range: [f32; 2],
    pub volume_samples: u32,
    pub volume_distribution: f32,
    pub volume_tile_size: usize,
    pub volume_self_shadow: bool,
    pub light_threshold: f32,
    pub workbench_aa: bool,
    /// The scene's film filter width in pixels.
    pub filter_radius: f32,
    /// Linear exposure scale, used by EEVEE's luma-weighted film.
    pub exposure: f32,
    /// Physical focal length and focus distance in scene units; None when DoF is disabled.
    pub aperture: Option<(f32, f32)>,
}

pub(crate) struct Film {
    pub pixels: Vec<[f32; 4]>,
    pub depth: Vec<f32>,
    pub milliseconds: f64,
    pub samples: u32,
    pub used_gpu: bool,
    pub passes: crate::dom::render::RealtimePasses,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Light {
    position: [f32; 4], // XYZ, kind
    direction: [f32; 4], // XYZ towards the emitter, radius or studio wrap
    power: [f32; 4], // RGB, spot cosine
    auxiliary: [f32; 4], // studio specular RGB or spot blend in W
}
unsafe impl bytemuck::Zeroable for Light {}
unsafe impl bytemuck::Pod for Light {}

const STUDIO: [Light; 4] = [
    Light { position: [0.; 4], direction: [-0.352546, 0.170931, -0.920051, 0.526620], power: [0.033103, 0.033103, 0.033103, 0.], auxiliary: [0.266761, 0.266761, 0.266761, 0.] },
    Light { position: [0.; 4], direction: [-0.408163, 0.346939, 0.844415, 0.], power: [0.521083, 0.538226, 0.538226, 0.], auxiliary: [0.599030, 0.599030, 0.599030, 0.] },
    Light { position: [0.; 4], direction: [0.521739, 0.826087, 0.212999, 0.478261], power: [0.038403, 0.034357, 0.049530, 0.], auxiliary: [0.106102, 0.125981, 0.158523, 0.] },
    Light { position: [0.; 4], direction: [0.624519, -0.562067, -0.542269, 0.2], power: [0.090838, 0.082080, 0.072255, 0.], auxiliary: [0.106535, 0.084771, 0.066080, 0.] },
];

#[repr(C)]
#[derive(Clone, Copy)]
struct Settings {
    background: [f32; 4],
    probe: [f32; 4],
    mode: u32, // 0 = EEVEE; 1 = studio; 2 = flat
    specular: u32,
    light_count: u32,
    orthographic: u32,
    shadow_words: u32,
    matcap_width: u32,
    matcap_height: u32,
    matcap_flipped: u32,
    per_pixel_material: u32,
    uniform_angles: u32,
    padding: [u32; 2],
}
unsafe impl bytemuck::Zeroable for Settings {}
unsafe impl bytemuck::Pod for Settings {}

fn rgb(v: [f32; 4]) -> Vec3 { Vec3::new(v[0], v[1], v[2]) }

/// Film light passes divide accumulated radiance by accumulated closure color.
fn divide_light_pass(light: &mut [f32; 4], color: &[f32; 4]) {
    let mut sum = 0.;
    let mut count = 0;
    for (value, &albedo) in light[..3].iter_mut().zip(&color[..3]) {
        if albedo != 0. {
            *value /= albedo;
            sum += *value;
            count += 1;
        }
    }
    let grey = if count == 0 { 0. } else { sum / count as f32 };
    for (value, &albedo) in light[..3].iter_mut().zip(&color[..3]) {
        if albedo == 0. { *value = grey; }
    }
}

fn wrapped(n_dot_l: f32, wrap: f32) -> f32 {
    let square = (1. + wrap) * (1. + wrap);
    let reciprocal = f32::from_bits(0x7eef370b - square.to_bits());
    ((n_dot_l + wrap) * reciprocal).clamp(0., 1.)
}

fn studio(m: &Material, n: Vec3, v: Vec3, specular: bool, lights: &[Light], ambient: Vec3) -> Vec3 {
    let mut diffuse = ambient;
    let mut spec = ambient;
    let mut f0 = Vec3::ZERO;
    let r = n * (2. * n.dot(v)) - v;
    let rough = m.specular[3];
    if specular {
        f0 = rgb(m.specular).lerp(Vec3::ONE, (-8.35 * n.dot(v).clamp(0., 1.)).exp2() * (1. - rough));
    }
    for light in lights {
        let l = rgb(light.direction);
        let nl = n.dot(l);
        let wrap = light.direction[3];
        diffuse += rgb(light.power) * wrapped(nl, wrap);
        if specular {
            let h = (l + v).normalize_or_zero();
            let shine = (10. * (1. - rough) * (1. - wrap) + 1.).exp2();
            let blinn = n.dot(h).clamp(0., 1.).powf(shine) * nl.clamp(0., 1.) * (shine * 0.125 + 1.);
            let env = wrapped(l.dot(r), wrap + (1. - wrap) * rough);
            spec += rgb(light.auxiliary) * (blinn * (1. - wrap * wrap) + env * wrap * wrap);
        }
    }
    let base = if specular { rgb(m.diffuse) } else { rgb(m.emission) };
    diffuse * base * (1. - f0.dot(Vec3::splat(0.33333))) + spec * f0
}

fn incident(light: &Light, point: Vec3) -> (Vec3, f32) {
    let kind = light.position[3] as u32;
    if kind == 2 { return (rgb(light.direction), 1.); }
    let delta = rgb(light.position) - point;
    let d2 = delta.length_squared();
    if d2 <= f32::MIN_POSITIVE { return (Vec3::ZERO, 0.); }
    let distance = d2.sqrt();
    let l = delta / distance;
    let radius = light.direction[3];
    let f = d2 + radius * radius;
    let falloff = 2. / (f + distance * f.sqrt());
    let axis = rgb(light.direction).dot(l);
    let angular = match kind {
        3 if light.auxiliary[3] <= 0. => if axis >= light.power[3] { 1. } else { 0. },
        3 => {
            let x = ((axis - light.power[3]) / light.auxiliary[3]).clamp(0., 1.);
            x * x * (3. - 2. * x)
        }
        4 => axis.max(0.),
        _ => 1.,
    };
    (l, falloff * angular)
}

fn direct_light(m: &Material, n: Vec3, v: Vec3, p: Vec3, lights: &[Light], shapes: &[NodeLight],
    shadow: &[u32], mut add: impl FnMut(usize, Vec3, Vec3),
) {
    let diffuse = rgb(m.diffuse);
    let glossy = rgb(m.specular);
    if diffuse == Vec3::ZERO && glossy == Vec3::ZERO { return; }
    for (index,(light,shape)) in lights.iter().zip(shapes).enumerate() {
        if shadow.get(index / 32).is_some_and(|word| word & (1 << (index % 32)) != 0) { continue; }
        let (d,g) = shape.reflected(light,p,n,v,diffuse,glossy,m.specular[3]);
        add(index,d,g);
    }
}

/// The world probe direction EEVEE uses for refraction without screen tracing
/// (`bxdf_ggx_lightprobe_transmission`), and its perceived roughness.
fn transmission_direction(n: Vec3, v: Vec3, ior: f32, roughness: f32, thickness: f32, slab: bool) -> (Vec3,f32) {
    use refraction::dominant_direction as dominant;
    // A thin wall (zero IOR) passes the view ray straight through.
    if ior == 0. {
        let m = roughness*roughness;
        let smooth = 1.-m;
        return ((-n).lerp(-v,smooth*(smooth.sqrt()+m)).normalize_or_zero(),roughness);
    }
    let perceived = refraction_roughness(roughness,ior);
    let (_,exit,incoming) = refraction::far_interface(n,v,ior,roughness,thickness,slab);
    (dominant(exit,incoming,if thickness == 0. { 1./ior } else { ior },perceived),perceived)
}

fn refraction_roughness(roughness: f32, ior: f32) -> f32 {
    if ior == 0. { return roughness; }
    roughness*(if ior > 1. { 1.-1./ior } else { (1.-ior).clamp(0.,1.)*0.64 }).sqrt()
}

fn surface_light(m: &Material, n: Vec3, v: Vec3, p: Vec3, lights: &[Light], shapes: &[NodeLight], probe: Vec3, shadow: &[u32]) -> Vec3 {
    let mut value = rgb(m.emission)+probe*(rgb(m.diffuse)+rgb(m.specular));
    direct_light(m,n,v,p,lights,shapes,shadow,|_,diffuse,specular| value += diffuse+specular);
    value
}

fn shade_angular(s: &Surface, m: &Material, lights: &[Light], shapes: &[NodeLight], settings: Settings,
    shadow: &[u32], matcap: Option<&workbench::Matcap>, angular: Option<&principled::Opaque>,
) -> [f32; 4] {
    let mut n = Vec3::from_array(s.normal);
    if n == Vec3::ZERO { return settings.background; }
    let p = Vec3::from_array(s.view);
    let v = if settings.orthographic != 0 { Vec3::Z } else { (-p).normalize_or_zero() };
    // Workbench has already oriented opaque studio normals by face winding.
    if settings.mode == 0 && n.dot(v) < 0. { n = -n; }
    if let Some(angular) = angular {
        let material = angular.evaluate(n.normalize_or_zero().dot(v));
        return surface_light(&material,n,v,p,lights,shapes,rgb(settings.probe),shadow).extend(1.).to_array();
    }
    let value = match settings.mode {
        2 => rgb(m.emission),
        1 => studio(m, if m.diffuse[3] == 1. { workbench::gbuffer_normal(n) } else { n },
            v, settings.specular != 0, lights, rgb(settings.probe)),
        3 => matcap.expect("matcap lighting").sample(n, v, settings.matcap_flipped != 0, settings.specular != 0, rgb(m.emission)),
        _ => surface_light(m, n, v, p, lights, shapes, rgb(settings.probe), shadow),
    };
    let opacity = m.diffuse[3];
    let bg = Vec4::from_array(settings.background);
    (value.extend(1.) * opacity + bg * (1. - opacity)).to_array()
}

fn world(snapshot: &Snapshot) -> Result<(volume::Sky, volume::Medium)> {
    let world = snapshot.world();
    let Some(bytes) = snapshot.bytes(world.shader) else { return Ok((volume::Sky::default(), volume::Medium::default())); };
    let Some(strings) = bytes.get(32..64).and_then(|b| b.try_into().ok()).and_then(|id| snapshot.bytes(id)) else {
        anyhow::bail!("world shader has no string slab");
    };
    volume::world(snapshot,&MaterialGraph::decode(bytes,strings)?,world.strength)
}

struct LinkSet {
    groups: rustc_hash::FxHashMap<u32,bool>,
    include_only: bool,
}

impl LinkSet {
    fn read(collection: ba_blend::Value<'_>, groups: &rustc_hash::FxHashMap<Id,u32>,
        sidecar: &crate::blend_bridge::BlendSidecar,
    ) -> Self {
        let mut map = rustc_hash::FxHashMap::default();
        let mut add = |entry: ba_blend::Value<'_>, include| {
            let Some(object) = entry.follow("ob") else { return; };
            if let Some(&group) = groups.get(&sidecar.object_key(object.old())) {
                map.insert(group,include);
            }
        };
        for child in collection.list("children") {
            let Some(first) = child.follow("collection") else { continue; };
            let include = child.int("light_linking.link_state") == 0;
            let mut pending = vec![first];
            let mut visited = rustc_hash::FxHashSet::default();
            while let Some(nested) = pending.pop() {
                if !visited.insert(nested.old()) { continue; }
                pending.extend(nested.list("children").filter_map(|child| child.follow("collection")));
                for entry in nested.list("gobject") { add(entry,include); }
            }
        }
        for entry in collection.list("gobject") { add(entry,entry.int("light_linking.link_state") == 0); }
        Self { include_only:map.values().any(|&include| include),groups:map }
    }

    fn includes(&self, group: u32) -> bool { self.groups.get(&group).copied().unwrap_or(!self.include_only) }
}

#[derive(Default)]
struct LightLinks {
    receivers: Option<Arc<LinkSet>>,
    blockers: Option<Arc<LinkSet>>,
}

fn scene_lights(snapshot: &Snapshot, view: Mat4, sidecar: &crate::blend_bridge::BlendSidecar,
    include_volume: bool, light_threshold: f32, light_attributes: &rustc_hash::FxHashSet<&str>,
) -> (Vec<Light>,Vec<LightLinks>,Vec<volume::VolumeLight>,Vec<NodeLight>)
{
    let source: rustc_hash::FxHashMap<_,_> = sidecar.blend().ids("OB").filter_map(|ob| {
        let data = ob.follow("data").filter(|data| matches!(data.ty(),"Lamp"|"Light"))?;
        Some((sidecar.object_key(ob.old()),(data,ob.follow("light_linking"),ob.int("visibility_flag"),ob)))
    }).collect();
    let group_ids = source.values().any(|(_,links,_,_)| links.is_some()).then(|| {
        scene::entities(snapshot).enumerate().map(|(i,entity)| (entity.id,i as u32+1)).collect()
    });
    let mut collections = rustc_hash::FxHashMap::default();
    let mut read_links = |links: Option<ba_blend::Value<'_>>,key| {
        let collection = links?.follow(key)?;
        let groups = group_ids.as_ref()?;
        Some(Arc::clone(collections.entry(collection.old())
            .or_insert_with(|| Arc::new(LinkSet::read(collection,groups,sidecar)))))
    };
    let mut volume_lights = Vec::new();
    let mut node_lights = Vec::new();
    let (lights,mut links): (Vec<_>,Vec<_>) = scene::ids(snapshot,snapshot.root_record().lights).filter_map(|id| {
        let light = snapshot.light(id)?;
        let entity = snapshot.entity(light.entity)?;
        let t = entity.transform;
        let location = view.transform_point3(Vec3::new(t[3], t[7], t[11]));
        let axis = view.transform_vector3(Vec3::new(t[2], t[6], t[10])).normalize_or_zero();
        let cos = (light.spot_angle * 0.5).cos();
        let radius = if light.kind == 4 {
            (light.size_x * light.size_y * if light.flags & 1 != 0 { FRAC_PI_4 } else { 1. } / PI).sqrt()
        } else { light.radius };
        let scale = match light.kind { 2 => 1., 4 => 1. / PI, _ => 0.25 / PI };
        let authored = source.get(&light.entity);
        let shaded = authored.is_none_or(|(data,_,_,_)| data.int("mode") & 1 != 0);
        let shadow_radius = if light.kind == 2 { (light.sun_angle * 0.5).tan().clamp(0., 20.) } else { radius };
        let (data,visibility) = authored.map_or((None,0),|(data,_,vis,_)| (Some(*data),*vis));
        let mut properties = NodeLight::new(&light,entity,data,visibility,view,light_threshold);
        if let Some(&(data,_,_,ob)) = authored {
            properties.bind_attributes(sidecar.blend(), ob, data, light_attributes);
        }
        node_lights.push(properties);
        let linked = authored.and_then(|(_,links,_,_)| *links);
        let color = Vec3::from_array(light.rgb);
        let surface = Light {
            position: location.extend(light.kind as f32).to_array(),
            direction: axis.extend(radius.max(0.)).to_array(),
            power: (color * (light.energy * scale)).extend(cos).to_array(),
            auxiliary: [if shaded { 1. } else { 0. }, shadow_radius, 0., (1. - cos) * light.blend],
        };
        if include_volume {
            let threshold = light_threshold;
            let factor = authored.map_or(1.,|(data,_,visibility,_)| {
                if visibility&(1<<7)!=0 { 0. }
                else if data.field("volume_fac").is_some() { data.float("volume_fac") } else { 1. }
            });
            let axes = [Vec3::new(t[0],t[4],t[8]),Vec3::new(t[1],t[5],t[9])];
            let scaled = Vec2::new(axes[0].length(),axes[1].length());
            let mut half_size = Vec2::new(light.size_x,light.size_y)*scaled*0.5;
            let enabled = light.kind!=4 || half_size.x*half_size.y>=1e-5;
            half_size = half_size.max(Vec2::splat(0.003));
            let shape_radius = if light.kind==4 { half_size.length()*0.5 } else { light.radius };
            let area_correction = if light.kind==4 {
                let fit = std::f32::consts::FRAC_PI_2/(std::f32::consts::FRAC_PI_2+2.*(half_size.x*half_size.y).sqrt());
                fit+(1.-fit)/PI
            } else { 1. };
            let override_radius = authored.filter(|(data,_,_,_)| data.int("mode")&(1<<20)!=0)
                .map(|(data,_,_,_)| data.float("att_dist"));
            let power = color*(light.energy*scale*area_correction*factor);
            let squared_radius = override_radius.map_or_else(|| {
                if threshold>0. { factor*color.max_element()*light.energy.abs()/(100.*threshold) } else { f32::INFINITY }
            },|r| r*r);
            volume_lights.push(volume::VolumeLight {
                light:surface,power:if enabled { power } else { Vec3::ZERO },
                inverse_radius_squared:if squared_radius>0. { squared_radius.recip() } else { 0. },
                shape_radius:shape_radius.max(0.001),half_size,
                axis:axes.map(|axis| view.transform_vector3(axis.normalize_or_zero())),
                spot_scale:Vec3::new(t[2],t[6],t[10]).length()/scaled.max(Vec2::splat(1e-8)),
                ellipse:light.flags&1!=0,
            });
        }
        Some((surface,LightLinks { receivers:read_links(linked,"receiver_collection"),blockers:read_links(linked,"blocker_collection") }))
    }).unzip();
    if links.iter().all(|link| link.receivers.is_none() && link.blockers.is_none()) { links.clear(); }
    (lights,links,volume_lights,node_lights)
}

fn generated_bounds(snapshot: &Snapshot, geometry: Id) -> Option<(Vec3,Vec3)> {
    let geometry = snapshot.mesh_view(geometry)?;
    let (mut min,mut max) = (Vec3::splat(f32::INFINITY),Vec3::splat(f32::NEG_INFINITY));
    for p in (0..geometry.positions.len()).filter_map(|i| geometry.position(i)).map(Vec3::from_array) {
        min = min.min(p);
        max = max.max(p);
    }
    min.is_finite().then_some(((min+max)*0.5,(max-min)*0.5))
}

pub(crate) fn manual_texture_space(sidecar: &crate::blend_bridge::BlendSidecar) -> impl Iterator<Item=(Id,(Vec3,Vec3))> + '_ {
    sidecar.blend().ids("OB").filter_map(move |object| {
        let mesh = object.follow("data").filter(|mesh| mesh.ty() == "Mesh")?;
        // Files keep the SDNA names Blender's versioning renames from.
        let saved = |old: &'static str, new: &'static str| if mesh.field(old).is_some() { old } else { new };
        let flag = saved("texflag","texspace_flag");
        if mesh.field(flag).is_none() || mesh.int(flag) & 1 != 0 { return None; }
        Some((sidecar.object_key(object.old()),(Vec3::from_array(mesh.floats(saved("loc","texspace_location"))),
            Vec3::from_array(mesh.floats(saved("size","texspace_size"))))))
    })
}

fn shader_coordinates(snapshot: &Snapshot, sidecar: &crate::blend_bridge::BlendSidecar, groups: &[u32], dynamic: &[Option<usize>],
    points: Option<&pointcloud::Clouds<'_>>,
)
    -> std::collections::HashMap<u32,program::Coordinates>
{
    let requested: rustc_hash::FxHashSet<_> = groups.iter().zip(dynamic).filter_map(|(&group,slot)| slot.map(|_| group)).collect();
    if requested.is_empty() { return std::collections::HashMap::new(); }
    let manual: rustc_hash::FxHashMap<_,_> = manual_texture_space(sidecar).collect();
    let point_bounds: rustc_hash::FxHashMap<_,_> = points.into_iter().flat_map(pointcloud::Clouds::bounds).collect();
    let objects: rustc_hash::FxHashMap<_,_> = sidecar.blend().ids("OB").map(|object| {
        // `BLI_hash_string`, mixed as the draw manager seeds `Object Info > Random`.
        let name = object.id_name().bytes().skip(2).fold(0u32,|hash,c| hash.wrapping_mul(37).wrapping_add(u32::from(c)));
        let random = crate::blend_bridge::eval::node_noise::hash_to_float2(name,0);
        (sidecar.object_key(object.old()),program::ObjectInfo { color:Vec4::from_array(object.floats("color")),
            index:object.int("index") as f32, random })
    }).collect();
    scene::entities(snapshot).enumerate().filter_map(|(index, entity)| {
        let group = index as u32 + 1;
        if !requested.contains(&group) { return None; }
        let t = entity.transform;
        let matrix = Mat4::from_cols(Vec4::new(t[0],t[4],t[8],0.), Vec4::new(t[1],t[5],t[9],0.),
            Vec4::new(t[2],t[6],t[10],0.), Vec4::new(t[3],t[7],t[11],1.));
        let inverse = if matrix.determinant().abs() > 1e-30 { matrix.inverse() } else { Mat4::ZERO };
        let (origin,half_extent) = manual.get(&entity.id).copied()
            .or_else(|| point_bounds.get(&group).copied())
            .or_else(|| generated_bounds(snapshot,entity.geometry))?;
        let info = objects.get(&entity.id).copied().unwrap_or_default();
        Some((group,program::Coordinates::new(inverse,origin,half_extent).with_object(info).with_group(group)))
    }).collect()
}

pub(crate) fn uses_vertex_displacement(snapshot: &Snapshot,id: Id) -> bool {
    snapshot.material(id).is_some_and(|graph| program::Program::has_vertex_displacement(&graph))
}

pub(crate) fn displace_realtime_mesh(mesh: &mut Mesh, normals: &mut [[Vec3;3]], material_ids: &[Id],
    groups: &[u32], snapshot: &Snapshot, sidecar: &crate::blend_bridge::BlendSidecar,
) -> Result<bool> {
    let mut by_material = rustc_hash::FxHashMap::default();
    let mut programs = Vec::new();
    let assignments = material_ids.iter().map(|&id| {
        if let Some(&value) = by_material.get(&id) { return Ok(value); }
        let index = if let Some(graph) = snapshot.material(id)
            && let Some(program) = program::Program::compile_displacement(&graph,snapshot)?
        {
            let index = programs.len();
            programs.push(program);
            Some(index)
        } else { None };
        by_material.insert(id,index);
        Ok(index)
    }).collect::<Result<Vec<_>>>()?;
    if programs.is_empty() { return Ok(false); }
    let coords = shader_coordinates(snapshot,sidecar,groups,&assignments,None);
    let mut scratch = program::Scratch::default();
    let mut vertices = rustc_hash::FxHashMap::default();
    for (face,normals) in mesh.faces.iter_mut().zip(normals) {
        let slot = face.material as usize;
        let Some(program) = assignments[slot].map(|index| &programs[index]) else { continue; };
        let coords = coords[&groups[slot]];
        let geometric = face.area(&mesh.positions).normalize_or_zero();
        let inputs = std::array::from_fn(|i| {
            let corner = &face.corners[i];
            let n = if face.smooth && normals[i] != Vec3::ZERO { normals[i] } else { geometric };
            Surface::shader_input(mesh.positions[corner.vertex].to_array(),n.to_array())
        });
        let uv = std::array::from_fn(|i| face.corners[i].uv.extend(0.).extend(0.));
        let offsets = program.displace(&mut scratch,&inputs,&uv,coords);
        ensure!(offsets.iter().all(|v| v.is_finite()),"nonfinite realtime vertex displacement");
        if offsets == [Vec3::ZERO;3] { continue; }
        for (corner,offset) in face.corners.iter_mut().zip(offsets) {
            if offset == Vec3::ZERO { continue; }
            let key = (corner.vertex,offset.to_array().map(f32::to_bits));
            corner.vertex = *vertices.entry(key).or_insert_with(|| {
                let vertex = mesh.positions.len();
                mesh.positions.push(mesh.positions[corner.vertex]+offset);
                vertex
            });
        }
        // Blender shades displaced geometry with its authored normals; the
        // bump pass accounts for the displaced slope.
        if !face.smooth || normals.contains(&Vec3::ZERO) {
            face.smooth = true;
            *normals = [geometric;3];
        }
    }
    Ok(true)
}

/// Screen derivatives of every shaded pixel: the position step to the next
/// pixel on the surface's tangent plane, and the UV difference within its quad.
fn screen_pixels(raster: &SurfaceRaster, offset: Vec2, samples: &[Surface], uv: &[Vec4], [width,height]: [usize;2],
    derivatives: bool, sources: &[SurfaceSource],
)
    -> Vec<program::Pixel>
{
    let pixel = |(i,surface): (usize,&Surface)| {
        let (x,y) = (i%width,i/width);
        let mut out = program::Pixel { window:Vec2::new((x as f32+0.5+offset.x)/width as f32,
            1.-(y as f32+0.5+offset.y)/height as f32),
            shadow_texel:[(x%64) as u8,((height-1-y)%64) as u8],
            source:sources.get(i).copied().unwrap_or_default(),..Default::default() };
        if !derivatives { return out; }
        let normal = Vec3::from_array(surface.normal);
        if normal == Vec3::ZERO { return out; }
        let position = Vec3::from_array(surface.view);
        let step = |x: usize,y: usize| {
            let (origin,ray) = raster.view_ray(x,y,offset);
            let facing = ray.dot(normal);
            if facing.abs() < 1e-6 { Vec3::ZERO } else { origin + ray*((position-origin).dot(normal)/facing) - position }
        };
        out.dpdx = step(x+1,y);
        // Screen up is the previous row.
        out.dpdy = -step(x,y+1);
        if uv.is_empty() { return out; }
        // Quads are aligned from the bottom row, as the GPU rasterizes them.
        let difference = |first: usize, second: usize| {
            let same = |j: usize| samples[j].material == surface.material && samples[j].normal != [0.;3];
            (same(first) && same(second)).then(|| (uv[second]-uv[first]).truncate().truncate())
        };
        let left = x & !1;
        if left+1 < width { out.uv_dx = difference(y*width+left,y*width+left+1).unwrap_or_default(); }
        let bottom = height-1-((height-1-y) & !1);
        if bottom > 0 { out.uv_dy = difference(bottom*width+x,(bottom-1)*width+x).unwrap_or_default(); }
        out
    };
    if samples.len() >= 128*1024 { samples.par_iter().enumerate().map(pixel).collect() }
    else { samples.iter().enumerate().map(pixel).collect() }
}

fn workbench_transparency_weight(depth: f32) -> f32 {
    let a = depth / 5.;
    let b = (depth / 200.).powi(2);
    (10. / (1e-5 + a * a + b * b * b)).clamp(0.01, 300.)
}

fn alpha_hash_scale(scale: f32) -> Vec3 {
    let log = scale.log2();
    Vec3::new(log.floor().exp2(), log.ceil().exp2(), log - log.floor())
}

// Blender 5.3's PCG-based hashed alpha test. Quantization in world space
// keeps nearby samples stable without the distant bands from the sine hash.
fn alpha_threshold(position: Vec3, scale: Vec3, noise: f32) -> f32 {
    fn pcg(v: u32) -> u32 {
        let state = v.wrapping_mul(747796405).wrapping_add(2891336453);
        let word = ((state >> ((state >> 28)+4)) ^ state).wrapping_mul(277803737);
        (word >> 22) ^ word
    }
    let hash = |s: f32| {
        let [x,y,z] = (position*s).floor().to_array().map(f32::to_bits);
        pcg(pcg(pcg(x).wrapping_add(y)).wrapping_add(z)) as f32 * (1. / u32::MAX as f32)
    };
    let lo = hash(scale.x);
    let hi = hash(scale.y);
    let x = lo + (hi-lo)*scale.z;
    let a = scale.z.min(1.-scale.z);
    let threshold = if x < a {
        x*x / (2.*a*(1.-a))
    } else if x < 1.-a || a == 0. {
        (x-0.5*a) / (1.-a)
    } else {
        1. - (1.-x).powi(2)/(2.*a*(1.-a))
    };
    (threshold+noise).fract().clamp(1e-6,1.)
}

fn radical_inverse(mut index: u32, base: u32) -> f32 {
    let inv = 1. / base as f32;
    let mut factor = inv;
    let mut out = 0.;
    while index != 0 {
        out += (index % base) as f32 * factor;
        index /= base;
        factor *= inv;
    }
    out
}

struct ShaderSlots {
    table: ba_scene_graph::H,
    assets: ba_scene_graph::H,
    ids: Box<[Id]>,
    materials: Vec<Material>,
    programs: Vec<Arc<program::Program>>,
    dynamic: Vec<Option<usize>>,
    bumps: Vec<Option<Arc<program::Program>>>,
    normals: Vec<Option<Arc<program::Program>>>,
}

struct Shader {
    material: Material,
    surface: Option<Arc<program::Program>>,
    bump: Option<Arc<program::Program>>,
    normal: Option<Arc<program::Program>>,
}
#[derive(Default)]
struct ShaderCache {
    last: Option<Arc<ShaderSlots>>,
    entries: rustc_hash::FxHashMap<ba_scene_graph::H,Shader>,
}

thread_local! {
    static SHADERS: RefCell<ShaderCache> = RefCell::new(ShaderCache::default());
}

fn shaders(snapshot: &Snapshot, ids: &[Id]) -> Result<Arc<ShaderSlots>> {
    let root = snapshot.root_record();
    SHADERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(last) = &cache.last
            && last.table == root.materials && last.assets == root.assets && last.ids.as_ref() == ids
        {
            return Ok(Arc::clone(last));
        }
        let mut previous = if cache.last.as_ref().is_some_and(|last| last.assets == root.assets) {
            std::mem::take(&mut cache.entries)
        } else { cache.entries.clear(); rustc_hash::FxHashMap::default() };
        let mut entries = rustc_hash::FxHashMap::default();
        let mut slots = ShaderSlots { table:root.materials,assets:root.assets,ids:ids.into(),
            materials:Vec::with_capacity(ids.len()),programs:Vec::new(),dynamic:Vec::with_capacity(ids.len()),
            bumps:Vec::with_capacity(ids.len()),normals:Vec::with_capacity(ids.len()) };
        let mut index = rustc_hash::FxHashMap::<_,usize>::default();
        for (slot,&id) in ids.iter().enumerate() {
            let hash = snapshot.material_hash(id);
            if let Some(&same) = index.get(&hash) {
                slots.materials.push(slots.materials[same]);
                slots.dynamic.push(slots.dynamic[same]);
                slots.bumps.push(slots.bumps[same].clone());
                slots.normals.push(slots.normals[same].clone());
                continue;
            }
            let shader = if let Some(shader) = hash.and_then(|hash| previous.remove(&hash)) { shader }
                else if let Some(graph) = snapshot.material(id) {
                    let (material,surface) = match material::surface(&graph) {
                        Ok(material) => (material,None),
                        _ => (Material::default_surface(),Some(Arc::new(program::Program::compile(&graph,snapshot)?))),
                    };
                    Shader { material,surface,bump:program::Program::compile_bump(&graph,snapshot)?.map(Arc::new),
                        normal:program::Program::compile_normal(&graph,snapshot)?.map(Arc::new) }
                } else { Shader { material:Material::default_surface(),surface:None,bump:None,normal:None } };
            let dynamic = shader.surface.as_ref().map(|program| {
                let index = slots.programs.len();
                slots.programs.push(Arc::clone(program));
                index
            });
            slots.materials.push(shader.material);
            slots.dynamic.push(dynamic);
            slots.bumps.push(shader.bump.clone());
            slots.normals.push(shader.normal.clone());
            if let Some(hash) = hash { entries.insert(hash,shader); }
            index.insert(hash,slot);
        }
        let slots = Arc::new(slots);
        cache.entries = entries;
        cache.last = Some(Arc::clone(&slots));
        Ok(slots)
    })
}

pub(crate) fn render(
    mesh: &Mesh, snapshot: &Snapshot, material_ids: &[Id], workbench_materials: &[Material],
    camera: Camera, options: Options<'_>, sidecar: &crate::blend_bridge::BlendSidecar, cancel: impl FnMut() -> bool,
) -> Result<Film> {
    render_sampled(mesh,snapshot,material_ids,workbench_materials,camera,options,sidecar,cancel,None)
}

pub(crate) fn render_sampled(
    mesh: &Mesh, snapshot: &Snapshot, material_ids: &[Id], workbench_materials: &[Material],
    camera: Camera, options: Options<'_>, sidecar: &crate::blend_bridge::BlendSidecar, mut cancel: impl FnMut() -> bool,
    mut panorama: Option<&mut panorama::FaceSampler<'_>>,
) -> Result<Film> {
    let started = Instant::now();
    let timings = timings::Timings::new(timings::enabled());
    use timings::Phase;
    let shader_setup = timings.phase(Phase::Shader);
    let [width, height] = options.size;
    let count = width.checked_mul(height).ok_or_else(|| anyhow::anyhow!("frame dimensions overflow"))?;
    let workbench = options.workbench.is_some();
    let mut ordinary = Vec::new();
    let mut splats = splat::Pass::new(snapshot,sidecar,workbench,&mut ordinary)?;
    let clouds = pointcloud::Clouds::new(snapshot,sidecar,material_ids.len(),ordinary);
    let point_clouds = (!clouds.is_empty()).then_some(&clouds);
    let bindings = point_clouds.map(|clouds| {
        let mut ids = material_ids.to_vec();
        let mut groups = options.groups.to_vec();
        for (id,group) in clouds.slots() { ids.push(id); groups.push(group); }
        (ids,groups)
    });
    let material_ids = bindings.as_ref().map_or(material_ids,|(ids,_)| ids);
    let options = Options { groups:bindings.as_ref().map_or(options.groups,|(_,groups)| groups), ..options };
    let slots = (!workbench).then(|| shaders(snapshot,material_ids)).transpose()?;
    let materials = slots.as_ref().map_or(workbench_materials,|slots| slots.materials.as_slice());
    let dynamic = slots.as_ref().map_or(&[][..],|slots| slots.dynamic.as_slice());
    let programs = slots.as_ref().map_or(&[][..],|slots| slots.programs.as_slice());
    let mut aovs = rustc_hash::FxHashMap::default();
    for (index,&(kind,name)) in options.passes.iter().enumerate().filter(|_| !workbench) {
        if !matches!(kind,"aov_color"|"aov_value") { continue; }
        let color = kind == "aov_color";
        let mut shared = rustc_hash::FxHashMap::default();
        let mut bound = Vec::with_capacity(material_ids.len());
        for &id in material_ids {
            let program = match shared.entry(id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => entry.insert(match snapshot.material(id) {
                    Some(graph) => program::Program::compile_aov(&graph,snapshot,name,color)?.map(Arc::new),
                    None => None,
                }),
            };
            bound.push(program.clone());
        }
        aovs.insert(index,(color,bound));
    }
    // Per material slot: the displacement bump, then the BSDF's linked normal.
    let (bumps,shading) = slots.as_ref().map_or((&[][..],&[][..]),|slots| (slots.bumps.as_slice(),slots.normals.as_slice()));
    let shades_normals = bumps.iter().chain(shading).any(Option::is_some);
    let normal_programs = bumps.iter().chain(shading).flatten();
    let requested_coords = (!aovs.is_empty() || shades_normals).then(|| {
        (0..material_ids.len()).map(|slot| {
            dynamic[slot].or_else(|| (aovs.values().any(|(_,bound)| bound[slot].is_some())
                || bumps.get(slot).is_some_and(Option::is_some) || shading.get(slot).is_some_and(Option::is_some)).then_some(0))
        }).collect::<Vec<_>>()
    });
    let coords = shader_coordinates(snapshot,sidecar,options.groups,requested_coords.as_deref().unwrap_or(dynamic),point_clouds);
    let uses_texture = options.textures.enabled();
    let uses_color = !options.vertex_colors.is_empty();
    let probe_setup = timings.phase(Phase::Probe);
    let use_scene_probes = !workbench && options.studio_environment.is_none();
    let irradiance = if use_scene_probes { probe::irradiance(snapshot,sidecar) } else { Vec::new() };
    let reflections = if use_scene_probes { probe::reflections(snapshot,sidecar) } else { Vec::new() };
    let capture = (!reflections.is_empty()).then(|| options.capture.get_or_init(|| CaptureGeometry::new(mesh)));
    drop(probe_setup);
    let wants_ao = !workbench && options.passes.iter().any(|&(kind,_)| kind == "ao");
    let mut ao_hiz = screen::HiZ::default();
    let output_uv = options.passes.iter().any(|&(kind,_)| kind == "uv") && !uses_color && !uses_texture;
    let uses_uv = uses_texture || output_uv || programs.iter().any(|program| program.uv)
        || aovs.values().any(|(_,bound)| bound.iter().flatten().any(|program| program.uv))
        || normal_programs.clone().any(|program| program.uv);
    let aov_programs = aovs.values().flat_map(|(_,bound)| bound.iter().flatten());
    let active_programs = || programs.iter().map(Arc::as_ref).chain(normal_programs.clone().map(Arc::as_ref))
        .chain(aov_programs.clone().map(Arc::as_ref));
    let attributes = active_programs().any(program::Program::uses_attributes)
        .then(|| attributes::Attributes::new(snapshot,options.face_sources));
    let track_mesh_sources = attributes.is_some() && !options.face_sources.is_empty();
    let track_sources = track_mesh_sources || (point_clouds.is_some()
        && (!programs.is_empty() || !aovs.is_empty() || shades_normals || options.motion.is_some()));
    let needs_derivatives = shades_normals || active_programs().any(|program| program.pixels);
    let needs_pixels = needs_derivatives || track_sources;
    let mut varyings = if uses_uv || uses_color { vec![Vec4::ZERO;count] } else { Vec::new() };
    let mut sources = if track_sources { vec![SurfaceSource::default();count] } else { Vec::new() };
    drop(shader_setup);
    let project = timings.phase(Phase::Project);
    let (first_sample,total_samples) = options.shutter.map_or((0,options.samples),|(_,first,total)| (first,total));
    let film_filter = if workbench { Vec::new() } else { taa::eevee(options.samples,options.filter_radius,first_sample,total_samples) };
    let taa = if options.workbench_aa { taa::samples(options.samples) } else { &[] };
    let target_samples = if workbench { taa.len().max(1) as u32 } else { options.samples.max(1) };
    let is_panorama = panorama.is_some();
    let sample_offset = |i: u32| {
        if is_panorama { return -panorama::face_offset(first_sample+i); }
        taa.get(i as usize).or(film_filter.get(i as usize)).map_or_else(|| if i == 0 { Vec2::ZERO } else {
            Vec2::new(radical_inverse(i, 2),radical_inverse(i, 3))-Vec2::splat(0.5)
        },|sample| sample.offset)
    };
    // Never cull with CPU coverage when the compute rasterizer may run.
    // Testing a small set of offsets amortizes the CPU preparation, while
    // long integrations keep the ordinary jitter-independent triangle list.
    let mut offsets = [Vec2::ZERO;SurfaceRaster::COVERAGE_SAMPLES];
    let sample_offsets = if !is_panorama && target_samples as usize <= offsets.len()
        && (!options.gpu || target_samples == 1 || count < 128*1024 || options.aperture.is_some())
    {
        let active = &mut offsets[..target_samples as usize];
        for (i,offset) in active.iter_mut().enumerate() { *offset = sample_offset(i as u32); }
        &*active
    } else { &[] };
    let face_forward: Vec<bool> = if options.workbench.is_some_and(|look| look.matcap.is_none()) {
        materials.iter().map(|m| m.diffuse[3] == 1.).collect()
    } else { Vec::new() };
    let build_raster = |camera, offsets| SurfaceRaster::prepare(mesh,camera,width,height,uses_uv,
        options.vertex_colors,options.normals,options.clipping,!workbench,track_mesh_sources,&face_forward,offsets);
    let local;
    let shared;
    let base = if let Some(cache) = options.raster_cache.filter(|_| !sample_offsets.is_empty()) {
        let key = RasterKey::new(camera,options.size,uses_uv,!workbench,track_mesh_sources);
        shared = cache.get_or_build(key,sample_offsets,options.clipping,&face_forward,|| build_raster(camera,sample_offsets))?;
        &*shared
    } else {
        local = build_raster(camera,sample_offsets)?;
        &local
    };
    drop(project);
    let motion = options.motion.map(|(neighbors,cameras)| motion::Motion::new(snapshot,neighbors,cameras,options.size)).transpose()?;
    let point_motion = point_clouds.zip(options.motion).map(|(points,(neighbors,_))| pointcloud::Motion::new(points,neighbors));
    let sample_texture = |material,uv| options.textures.sample(material,uv);
    let map = uses_texture.then_some(&sample_texture as &(dyn Fn(u32,Vec4) -> Option<Vec4> + Sync));
    let (mut studio, mut probe) = options.workbench.and_then(|look| look.studio).unwrap_or((STUDIO, Vec3::ZERO));
    let world_lights;
    let mut light_links = Vec::new();
    let mut node_lights = Vec::new();
    let mut medium = volume::Medium::default();
    let mut volume_lights = Vec::new();
    let mut sky = volume::Sky::default();
    let matcap = options.workbench.and_then(|look| look.matcap.as_deref());
    let probe_setup = timings.phase(Phase::Probe);
    let (lights, mode, specular) = if let Some(look) = options.workbench {
        look.rotate(&mut studio, base.world_to_view());
        let mode = if matcap.is_some() { 3 } else if look.flat { 2 } else { 1 };
        (&studio[..], mode, look.specular)
    } else {
        let world_settings = if let Some(studio) = &options.studio_environment {
            (sky,probe) = volume::Sky::studio(studio,base.world_to_view())?;
            None
        } else {
            (sky,medium) = world(snapshot)?;
            if sky.dynamic() && !medium.absorbs_world() {
                crate::blend_bridge::source_scene(sidecar.blend()).and_then(|scene| scene.follow("world"))
            } else { None }
        };
        let extracted = world_settings.and_then(|world| {
            let threshold = world.field("sun_threshold").map_or(10., |v| v.float(""));
            Some((sky.extract_procedural_sun(threshold)?, world))
        });
        if options.studio_environment.is_none() && !medium.absorbs_world() { probe = sky.ambient(); }
        let mut surface_lights = if options.scene_lights {
            let light_attributes = active_programs().flat_map(program::Program::light_attributes).collect();
            let (lights,links,emitters,properties) = scene_lights(
                snapshot,base.world_to_view(),sidecar,medium.active() || options.object_media.active(),
                options.light_threshold,&light_attributes,
            );
            light_links = links;
            volume_lights = emitters;
            node_lights = properties;
            lights
        } else { Vec::new() };
        if let Some((sun, world)) = extracted {
            let direction = base.world_to_view().transform_vector3(sun.direction);
            let shadow_half_angle = world.field("sun_angle").map_or(0.009_180_433, |v| v.float("")) * 0.5;
            let casts_shadow = world.int("flag") & (1 << 4) != 0;
            let light = Light { position: [0., 0., 0., 2.], direction: direction.extend(0.).to_array(),
                power: sun.irradiance.extend(0.).to_array(),
                auxiliary: [u8::from(casts_shadow) as f32, shadow_half_angle.tan(), 0., 0.] };
            surface_lights.push(light);
            node_lights.push(NodeLight::world_sun(&sun, shadow_half_angle));
            if options.object_media.active() {
                volume_lights.push(volume::VolumeLight { light, power: sun.irradiance,
                    inverse_radius_squared: 0., shape_radius: 0., axis: [Vec3::ZERO; 2],
                    half_size: Vec2::ZERO, spot_scale: Vec2::ONE, ellipse: false });
            }
        }
        world_lights = surface_lights;
        (&world_lights[..],0,true)
    };
    drop(probe_setup);
    let has_volume = medium.active() || options.object_media.active();
    let env_lighting = !workbench && sky.dynamic() && !medium.absorbs_world();
    // Refraction and translucency read the environment behind the surface.
    let transmits = programs.iter().any(|program| program.transmits());
    let probe_lighting = env_lighting || !irradiance.is_empty() || capture.is_some() || options.trace.is_some() || transmits;
    // EEVEE's default thickness is the object's smallest dimension, and
    // each material picks the sphere or slab model of it.
    let (thickness,slabs) = if transmits {
        let thickness: Vec<f32> = std::iter::once(0.).chain(scene::entities(snapshot).map(|entity| {
            let Some((_,half)) = generated_bounds(snapshot,entity.geometry) else { return 0.; };
            let t = entity.transform;
            let scale = Vec3::new(Vec3::new(t[0],t[4],t[8]).length(),Vec3::new(t[1],t[5],t[9]).length(),Vec3::new(t[2],t[6],t[10]).length());
            (half*2.*scale).min_element()
        })).collect();
        let slab_names: rustc_hash::FxHashSet<_> = sidecar.blend().ids("MA")
            .filter(|ma| ma.field("thickness_mode").is_some() && ma.int("thickness_mode") == 1)
            .map(|ma| ma.id_name().to_owned()).collect();
        let slab_ids: rustc_hash::FxHashSet<_> = sidecar.material_ids().into_iter()
            .filter(|(name,_)| slab_names.contains(name.as_str())).map(|(_,id)| id).collect();
        (thickness,material_ids.iter().map(|id| slab_ids.contains(id)).collect())
    } else { (Vec::new(),Vec::<bool>::new()) };
    let refraction_layer: Vec<_> = if transmits && options.trace.is_some() {
        let ids = sidecar.material_ids();
        let refractors: rustc_hash::FxHashSet<_> = sidecar.blend().ids("MA")
            .filter(|ma| ma.int("blend_flag") & (1 << 1) != 0 && ma.int("surface_render_method") != 1)
            .filter_map(|ma| ids.get(&*ma.id_name()).copied()).collect();
        material_ids.iter().map(|id| refractors.contains(id)).collect()
    } else { Vec::new() };
    let mut behind = refraction_layer.contains(&true).then(|| {
        (Vec::<Surface>::new(), vec![Vec4::ZERO;varyings.len()], vec![[0.;4];count], screen::HiZ::default(), Vec::<u32>::new())
    });
    let mut trace = trace::Trace::default();
    let mut fallback = options.trace.map_or_else(Vec::new,|_| vec![Vec3::ZERO;count]);
    let per_pixel_material = !programs.is_empty() || uses_color || uses_texture || probe_lighting;
    let sky_opacity = if let Some(studio) = &options.studio_environment { studio.background_opacity.clamp(0.,1.) }
        else { if options.transparent { 0. } else { 1. } };
    let sky_visible = sky_opacity > 0. && sky.dynamic();
    let background = if sky_opacity == 0. || sky_visible { Vec4::ZERO }
        else { (if workbench { options.background } else { sky.radiance(Vec3::Z) }).extend(1.) };
    let mesh_peel = materials.iter().any(|material| material.diffuse[3] < 1.)
        || programs.iter().any(|program| program.translucent());
    let peel = !splats.is_empty() || mesh_peel;
    let dithered: Vec<_> = if peel && !workbench && !options.hash_stroke_alpha {
        let ids = sidecar.material_ids();
        let blended: rustc_hash::FxHashSet<_> = sidecar.blend().ids("MA")
            .filter(|ma| ma.int("surface_render_method") == 1)
            .filter_map(|ma| ids.get(&*ma.id_name()).copied()).collect();
        material_ids.iter().map(|id| !blended.contains(id)).collect()
    } else { Vec::new() };
    let xray = options.workbench.and_then(|look| look.xray).unwrap_or(1.);
    let workbench_shadow = options.workbench.and_then(|look| look.shadow.as_ref());
    let shadow_lights;
    let shadow_direction = workbench_shadow.map(|shadow| base.world_to_view().transform_vector3(shadow.direction));
    let shadow_sources = if let Some(direction) = shadow_direction {
        shadow_lights = [Light { position:[0.,0.,0.,2.], direction:direction.extend(0.).to_array(),
            power:[0.;4], auxiliary:[1.,0.,0.,0.] }];
        &shadow_lights[..]
    } else if workbench { &[] } else { lights };
    let inverse_view = base.world_to_view().inverse();
    let stroke_hash_scale = options.hash_stroke_alpha.then(|| alpha_hash_scale(base.pixel_scale().min_element() / 0.1));
    let shadow_setup = timings.phase(Phase::ShadowsSetup);
    let opaque_point_shadows: rustc_hash::FxHashSet<_> = if point_clouds.is_some() && mesh_peel {
        let ids = sidecar.material_ids();
        sidecar.blend().ids("MA").filter(|ma| ma.int("blend_flag") & (1 << 6) == 0)
            .filter_map(|ma| ids.get(&*ma.id_name()).copied()).collect()
    } else { Default::default() };
    let point_shadow = |position: Vec3,normal: Vec3,slot: usize,index: usize| {
        if opaque_point_shadows.contains(&material_ids[slot]) { return true; }
        let mut material = materials[slot];
        if let Some(program) = dynamic[slot].map(|i| &programs[i]).filter(|program| program.translucent()) {
            let view = base.world_to_view();
            let surface = Surface::raster_input(view.transform_point3(position),view.transform_vector3(normal),slot as u32,0.);
            let pixel = program::Pixel { source:SurfaceSource { face:index as u32,weights:Vec3::ZERO },..Default::default() };
            let frame = program::Frame { world:inverse_view, orthographic:matches!(camera.projection,Projection::Orthographic { .. }),
                material_index:0.,vertex:false,attributes:attributes.as_ref(),point_attributes:None,point_clouds,lighting:None };
            pointcloud::SHADOW_SCRATCH.with_borrow_mut(|scratch| {
                program.run(scratch,&[surface],&[Vec4::ZERO],&[pixel],std::slice::from_mut(&mut material),
                    frame,coords[&options.groups[slot]]);
            });
        }
        pointcloud::shadow_coverage(material.diffuse[3],position,index)
    };
    let shadows = shadows::Shadows::new(mesh,options.capture,inverse_view,materials,shadow_sources,options.groups,&light_links,
        (!workbench).then_some(snapshot),point_clouds.map(|points| (points,&point_shadow as &pointcloud::ShadowCoverage<'_>)))?;
    drop(shadow_setup);
    let volume_lighting = volume::Lighting { lights:&volume_lights,shadows:shadows.as_ref(),ambient:probe,
        world_extinction:medium.extinction(),self_shadow:options.volume_self_shadow };
    let volume_depth = if has_volume && (!mesh_peel || !splats.is_empty()) {
        let mut range = options.volume_range;
        if !medium.active() && let Some([near,far]) = options.object_media.depth_range(base.world_to_view()) {
            range = [range[0].max(near),range[1].min(far)];
        }
        volume::DepthGrid::new(range,options.volume_samples,options.volume_distribution,
            matches!(camera.projection,Projection::Perspective { .. }))
    } else { None };
    let mut mask = Vec::new();
    let words = shadows.as_ref().map_or(0, shadows::Shadows::words);
    let settings = Settings {
        background: if peel { [0.;4] } else { background.to_array() }, probe:probe.extend(0.).to_array(),
        mode, specular: u32::from(specular), light_count: lights.len() as u32,
        orthographic: u32::from(matches!(camera.projection, Projection::Orthographic { .. })),
        shadow_words: words as u32,
        matcap_width: matcap.map_or(0, |m| m.size[0]), matcap_height: matcap.map_or(0, |m| m.size[1]),
        matcap_flipped: u32::from(options.workbench.is_some_and(|look| look.flipped)),
        per_pixel_material: u32::from(per_pixel_material), uniform_angles:0, padding:[0;2],
    };
    let device_setup = timings.phase(Phase::Device);
    let uniform_film = !programs.is_empty() && !probe_lighting && !peel
        && !uses_color && !uses_texture && options.passes.is_empty()
        && programs.iter().all(|p| p.uniform_opaque().is_some());
    let uniform_device = if options.gpu && uniform_film {
        let shader_settings = Settings { uniform_angles:1, per_pixel_material:0, ..settings };
        gpu::FilmBackend::uniform(slots.as_ref().expect("EEVEE shader slots"),lights,&node_lights,shader_settings)?
    } else { None };
    let gpu_uniform = uniform_device.is_some();
    // The compute shader has no back lighting term.
    let device = if gpu_uniform { uniform_device }
        else { (options.gpu && !transmits).then(|| gpu::FilmBackend::new(materials,lights,&node_lights,settings,matcap)).transpose()? };
    let cpu_uniform = uniform_film && device.is_none();
    let mut evaluated = if per_pixel_material && !(gpu_uniform || cpu_uniform) { vec![Material::EMPTY;count] } else { Vec::new() };
    let mut samples = Vec::new();
    let mut depth = Vec::new();
    let smaa_workbench = options.workbench_aa && target_samples < 5;
    let mut workbench_dof = options.workbench.and_then(|look| look.dof.as_ref())
        .map(|dof| (dof, workbench::dof::Scratch::default()));
    let (data_step,data_tap) = if film_filter.is_empty() { (0,(0,0)) } else { taa::data_tap(&film_filter) };
    let mut motion_blur = motion.as_ref().zip(options.shutter)
        .map(|(motion,(depth_scale,_,_))| (motion,depth_scale,motion::Blur::default()));
    let film_gpu = splats.is_empty() && panorama.is_none() && motion_blur.is_none() && !has_volume && !sky_visible && !peel && workbench_shadow.is_none()
        && workbench_dof.is_none() && options.workbench.is_none_or(|look| !look.needs_groups());
    // A filter of finite reach cannot pull any foreground from outside this
    // rectangle. At a clipped edge the omitted samples are all background.
    let bounds = (splats.is_empty() && point_clouds.is_none() && panorama.is_none() && count >= 128*1024 && !has_volume && !sky_visible && !peel && behind.is_none()
        && motion_blur.is_none() && options.aperture.is_none() && workbench_dof.is_none()
        && (!taa.is_empty() || !film_filter.is_empty())).then(|| {
        let (min,max) = base.bounds();
        let geometry = taa::Region { min,max }.padded(
            usize::from(options.workbench.is_some_and(|look| look.needs_groups())),[width,height]);
        let margin = taa.iter().chain(&film_filter).flat_map(|sample| &sample.taps)
            .map(|(x,y,_)| x.unsigned_abs().max(y.unsigned_abs())).max().unwrap_or(0);
        (geometry,geometry.padded(margin,[width,height]))
    }).filter(|(_,r)| {
        let [w,h] = r.size();
        w!=0 && h!=0 && w*h<count*3/4
    });
    let crop = (film_gpu && device.is_some() && !needs_pixels && !uses_uv && !uses_color && !probe_lighting
        && options.passes.is_empty() && (!per_pixel_material || gpu_uniform))
        .then_some(bounds).flatten().map(|(_,region)| region);
    let mut gpu_frame = if let Some(device) = device.as_ref().filter(|_| film_gpu) {
        let (samples,mode,scale) = if !workbench { (film_filter.as_slice(),1,1.) }
            // Mode 3 leaves the normalized accumulation in log space for SMAA.
            else if !taa.is_empty() { (taa,2 + u32::from(smaa_workbench),taa.iter().map(|sample| sample.weight).sum::<f32>().recip()) }
            else { (taa,0,(target_samples as f32).recip()) };
        let shadow_geometry = shadows.as_ref().filter(|_| !shades_normals && !probe_lighting && !transmits
            && options.passes.is_empty() && !workbench).and_then(shadows::Shadows::gpu_source);
        device.frame(crop.map_or([width,height],taa::Region::size),options.exposure,mode,scale,
            samples.iter().map(|sample| sample.taps.len()).max().unwrap_or(1),shadow_geometry)?
    } else { None };
    let device_shadows = gpu_frame.as_ref().is_some_and(gpu::Frame::shadows_on_device);
    let crop = crop.filter(|_| gpu_frame.is_some());
    if let Some(frame) = &mut gpu_frame
        && point_clouds.is_none()
        && count >= 128*1024 && target_samples > 1 && options.aperture.is_none()
        && !needs_pixels && !uses_uv && !uses_color && !probe_lighting
        && options.passes.is_empty() && (!per_pixel_material || gpu_uniform)
        && (shadows.is_none() || device_shadows)
    {
        frame.prepare_raster(base,crop.unwrap_or_else(|| taa::Region::whole([width,height])),settings.orthographic==0)?;
    }
    drop(device_setup);
    let bounded = bounds.filter(|_| device.is_none());
    let region = bounded.map_or(taa::Region::whole([width,height]),|(_,region)| region);
    let streamed = panorama.is_some();
    let mut film = if streamed || gpu_frame.is_some() { Vec::new() } else { vec![[0.; 4]; count] };
    let mut film_weights = if streamed || workbench || gpu_frame.is_some() { Vec::new() } else { vec![0.;count] };
    let mut temp = if gpu_frame.is_some() || splats.is_empty() && workbench && taa.is_empty() && !has_volume && !sky_visible && !peel && workbench_dof.is_none() {
        Vec::new()
    } else { vec![if bounded.is_some() { settings.background } else { [0.;4] };count] };
    let mut layer = if peel { vec![[0.;4];count] } else { Vec::new() };
    let mut before = if peel { vec![f32::INFINITY;count] } else { Vec::new() };
    let mut weights = if peel && workbench { vec![0.;count] } else { Vec::new() };
    let mut optical = if peel && has_volume { vec![(Vec3::ONE,0.);count] } else { Vec::new() };
    let mut deeper = Vec::new();
    let mut deeper_mask = Vec::new();
    let mut serial_shader_scratch = program::Scratch::default();
    let mut serial_probe_scratch = program::Scratch::default();
    let lighting = (!node_lights.is_empty()).then_some(Lighting {
        lights, properties:&node_lights, links:&light_links, shadows:shadows.as_ref(),
        shadow_rays:options.shadow_rays,sample:0,
    });
    let frame = program::Frame { world:inverse_view, orthographic:matches!(camera.projection, Projection::Orthographic { .. }),
        material_index:0., vertex:false, attributes:attributes.as_ref(), point_attributes:None, point_clouds, lighting };
    let captured_light = |scratch: &mut program::Scratch, geometry: &CaptureGeometry, reflector: &probe::Reflection, ray: &probe::CaptureRay| {
        let environment = if env_lighting { sky.indirect_radiance(ray.direction) } else { probe };
        let visible = |index: u32| reflector.contains(options.groups[mesh.faces[index as usize].material as usize]);
        let mesh_hit = geometry.first_hit(ray,visible);
        let limit = mesh_hit.as_ref().map_or(ray.far,|hit| {
            (Vec3::from_array(hit.point.map(|p| p as f32))-ray.origin).dot(ray.direction)
        });
        let point_hit = point_clouds.and_then(|points| {
            let pass = if reflector.is_planar() { pointcloud::RayPass::Planar } else { pointcloud::RayPass::Cubemap };
            points.ray(ray.origin,ray.direction,ray.near,limit,Some(ray.origin),camera.up,pass,
                |_,group| reflector.contains(group),
                |p,_,_,_| ray.clip.is_none_or(|plane| plane.dot(p.extend(1.)) >= 0.))
        });
        let (slot,p,n,uv,source) = if let Some(hit) = point_hit {
            (hit.slot,ray.origin+ray.direction*hit.t,hit.normal,Vec2::ZERO,SurfaceSource { face:hit.point as u32,weights:Vec3::ZERO })
        } else if let Some(hit) = mesh_hit {
            let index = hit.triangle as usize;
            let p = Vec3::from_array(hit.point.map(|p| p as f32));
            let face = &mesh.faces[index];
            let [a,b,c] = [0,1,2].map(|i| mesh.positions[face.corners[i].vertex]);
            let (e,f,g) = (b-a,c-a,p-a);
            let (ee,ff,ef,ge,gf) = (e.dot(e),f.dot(f),e.dot(f),g.dot(e),g.dot(f));
            let denom = ee*ff-ef*ef;
            let (u,v) = if denom.abs() > 1e-20 { ((ff*ge-ef*gf)/denom,(ee*gf-ef*ge)/denom) } else { (0.,0.) };
            let w = 1.-u-v;
            let geometric = Vec3::from_array(hit.normal.map(|p| p as f32));
            let n = options.normals.get(index).filter(|n| face.smooth && !n.contains(&Vec3::ZERO))
                .map_or(geometric,|n| (n[0]*w+n[1]*u+n[2]*v).normalize_or_zero());
            let uv = face.corners[0].uv*w+face.corners[1].uv*u+face.corners[2].uv*v;
            (face.material as usize,p,n,uv,SurfaceSource { face:index as u32,weights:Vec3::new(w,u,v) })
        } else { return environment; };
        let n = if n.dot(ray.direction) > 0. { -n } else { n };
        let position = base.world_to_view().transform_point3(p);
        let normal = base.world_to_view().transform_vector3(n);
        let incident = base.world_to_view().transform_vector3(-ray.direction);
        let mut material = materials[slot];
        if let Some(program) = dynamic[slot].map(|index| &programs[index]) {
            let pixel = program::Pixel { source,..Default::default() };
            let camera_offset = base.world_to_view().transform_point3(ray.origin);
            let capture_frame = program::Frame { world:inverse_view*Mat4::from_translation(camera_offset),
                orthographic:false,..frame };
            let surface = Surface::raster_input(position-camera_offset,normal,slot as u32,0.);
            program.run(scratch,&[surface],&[uv.extend(0.).extend(0.)],std::slice::from_ref(&pixel),
                std::slice::from_mut(&mut material),capture_frame,coords[&options.groups[slot]]);
        }
        let mut radiance = rgb(material.emission)+probe*(rgb(material.diffuse)+rgb(material.specular));
        direct_light(&material,normal,incident,position,lights,&node_lights,&[],|index,diffuse,specular| {
            let light = &lights[index];
            let direction = self::incident(light,position).0;
            let supported = light_links.get(index).and_then(|link| link.receivers.as_ref())
                .is_none_or(|receivers| receivers.includes(options.groups[slot]));
            if supported && shadows.as_ref().is_none_or(|shadows| !shadows.capture_blocked(index,light,position,direction)) {
                radiance += diffuse+specular;
            }
        });
        environment.lerp(radiance,material.diffuse[3])
    };
    // Displacement bump first: the BSDF normal graph reads the bumped normal.
    let shade_normals = |samples: &mut [Surface], uv: &[Vec4], pixels: &[program::Pixel]| {
        if !shades_normals { return; }
        const TILE: usize = 256;
        let shade = |scratch: &mut program::Scratch, (tile,samples): (usize,&mut [Surface])| {
            let mut start = 0;
            while start < samples.len() {
                let material = samples[start].material;
                let end = start + samples[start..].iter().take_while(|s| s.material == material).count();
                let slot = material as usize;
                for (program,displacement) in [(&bumps[slot],true),(&shading[slot],false)] {
                    let Some(program) = program else { continue; };
                    let uv: &[Vec4] = if program.uv { &uv[tile*TILE+start..tile*TILE+end] } else { &[] };
                    let (samples,pixels) = (&mut samples[start..end],&pixels[tile*TILE+start..tile*TILE+end]);
                    let coords = coords[&options.groups[slot]];
                    if displacement { program.bump_normals(scratch,samples,uv,pixels,frame,coords); }
                    else { program.shade_normals(scratch,samples,uv,pixels,frame,coords); }
                }
                start = end;
            }
        };
        if samples.len() >= 128*1024 {
            samples.par_chunks_mut(TILE).enumerate().for_each_init(program::Scratch::default,shade);
        } else {
            let mut scratch = program::Scratch::default();
            samples.chunks_mut(TILE).enumerate().for_each(|tile| shade(&mut scratch,tile));
        }
    };
    let velocity = |motion: &motion::Motion,i: usize,surface: &Surface,offset: Vec2, pixels: &[program::Pixel]| {
        let hit = surface.reverse_depth().is_finite();
        let (x,y) = (i%width,i/width);
        let (p,group,world) = if hit {
            let view = Vec3::from_array(surface.view);
            (base.project_view_point(view).truncate(),options.groups[surface.material as usize],inverse_view.transform_point3(view))
        } else {
            (Vec2::new(x as f32+0.5,y as f32+0.5)+offset,0,
                inverse_view.transform_vector3(base.view_ray(x,y,offset).1))
        };
        if hit && let (Some(points),Some(point_motion),Some(pixel)) = (point_clouds,point_motion.as_ref(),pixels.get(i))
            && let Some((cloud,index)) = points.source(surface.material as usize,pixel.source)
        {
            return motion.sample_points(point_motion.positions(cloud,index,world),p,options.size);
        }
        motion.sample(group,world,p,!hit,options.size)
    };
    let mut passes = crate::dom::render::RealtimePasses::new();
    let pass_index = |kind| options.passes.iter().position(|&(candidate,_)| candidate == kind);
    // A light pass needs its paired color even when only light is exported.
    let light_pairs = [("diffuse_direct","diffuse_color"),("glossy_direct","glossy_color")]
        .map(|(light,color)| (pass_index(light),pass_index(color),color));
    let internal_colors = light_pairs.iter().enumerate().filter_map(|(i,&(light,color,kind))|
        (light.is_some() && color.is_none()).then_some((options.passes.len()+i,(kind,""))));
    let mut crypto = (!workbench).then(|| cryptomatte::Cryptomatte::new(options.passes,count,material_ids,options.groups,snapshot,sidecar)).flatten();
    let pass_buffer = |target: &str| options.passes.iter().position(|&(kind,_)| kind == target)
        .map(|index| (index,vec![[0.;4];count]));
    // (request index, average, current sample)
    let mut transparent_pass = pass_buffer("transparent").map(|(index,plane)| (index,vec![[0.;4];count],plane));
    let mut volume_pass = pass_buffer("volume_direct");
    let mut iterated_pass = (!node_lights.is_empty() && programs.iter().any(|p| p.iterates_lights()) && options.passes.iter().any(|(kind,_)|
        matches!(*kind,"diffuse_direct"|"glossy_direct"|"diffuse_color"|"glossy_color"|"emission")))
        .then(|| vec![program::IteratedLight::default();count]);
    // Data passes come from the sample nearest the pixel center; the others are filtered.
    let data_pass = |kind: &str| matches!(kind,"normal"|"position"|"uv"|"vector");
    let mut draw = |samples: &[Surface], uv: &[Vec4], pixels: &[program::Pixel], dst: &mut [[f32;4]], mask: &[u32],
        screen: Option<trace::Projection<'_>>, pass_step: Option<u32>, back: Option<refraction::BackLayer<'_>>,
        gpu_frame: Option<&mut gpu::Frame>, sample: u32,
    | -> Result<()> {
        let frame = program::Frame { lighting:frame.lighting.map(|lighting| Lighting { sample,..lighting }),..frame };
        let material = timings.phase(Phase::Material);
        if uses_color || uses_texture {
            let evaluate = |((sample,value),dst): ((&Surface,&Vec4),&mut Material)| {
                let surface = materials[sample.material as usize];
                *dst = if value.w <= 0.5 { surface }
                    else if uses_texture { surface.with_workbench_texture(value.truncate()) }
                    else { Material::workbench(value.truncate().to_array(), 1., 0., 0.4, xray) };
            };
            if count >= 128 * 1024 {
                samples.par_iter().zip(uv.par_iter()).zip(evaluated.par_iter_mut()).for_each(evaluate);
            } else { samples.iter().zip(uv).zip(&mut evaluated).for_each(evaluate); }
        } else if !programs.is_empty() && !(gpu_uniform || cpu_uniform) {
            const TILE: usize = 256;
            let evaluate = |scratch: &mut program::Scratch, tile: usize, samples: &[Surface], evaluated: &mut [Material],
                mut light_passes: Option<&mut [program::IteratedLight]>| {
                let mut start = 0;
                while start < samples.len() {
                    let material = samples[start].material;
                    let end = start + samples[start..].iter().take_while(|s| s.material == material).count();
                    let slot = material as usize;
                    if let Some(index) = dynamic[slot] {
                        let program = &programs[index];
                        let texture = if program.uv { &uv[tile*TILE+start..tile*TILE+end] } else { &[] };
                        let pixels = if program.pixels || track_sources { &pixels[tile*TILE+start..tile*TILE+end] } else { &[] };
                        let mut empty = [];
                        program.run_with_light_passes(scratch, &samples[start..end], texture, pixels, &mut evaluated[start..end],
                            frame, coords[&options.groups[slot]],light_passes.as_deref_mut()
                                .map_or(&mut empty[..],|passes| &mut passes[start..end]));
                    } else {
                        evaluated[start..end].fill(materials[slot]);
                    }
                    start = end;
                }
            };
            let mut light_passes = iterated_pass.as_mut().filter(|_| pass_step.is_some());
            if let Some(passes) = light_passes.as_deref_mut() {
                passes.fill(program::IteratedLight::default());
            }
            if count >= 128 * 1024 {
                let tiles = samples.par_chunks(TILE).zip(evaluated.par_chunks_mut(TILE));
                if let Some(passes) = light_passes {
                    tiles.zip(passes.par_chunks_mut(TILE)).enumerate().for_each_init(program::Scratch::default,
                        |scratch,(tile,((samples,evaluated),passes))| evaluate(scratch,tile,samples,evaluated,Some(passes)));
                } else {
                    tiles.enumerate().for_each_init(program::Scratch::default,
                        |scratch,(tile,(samples,evaluated))| evaluate(scratch,tile,samples,evaluated,None));
                }
            } else {
                evaluate(&mut serial_shader_scratch,0,samples,&mut evaluated,light_passes.map(Vec::as_mut_slice));
            }
        }
        drop(material);
        if let Some(step) = pass_step {
            let ao = screen.filter(|_| wants_ao).map(|screen| {
                let size = [width,height];
                ao_hiz.sync(samples,size,screen::Depth::new(screen));
                ao::Occlusion::new(options.ao,screen,size,step)
            });
            for (index,(kind,_)) in options.passes.iter().copied().enumerate().chain(internal_colors.clone()) {
                if data_pass(kind) && step != data_step { continue; }
                let values: Vec<[f32;4]> = if let Some((color,bound)) = aovs.get(&index) {
                    let mut values = vec![[0.;4];samples.len()];
                    let mut start = 0;
                    while start < samples.len() {
                        let slot = samples[start].material as usize;
                        let end = start + samples[start..].iter().take_while(|surface| surface.material as usize == slot).count();
                        if let Some(program) = &bound[slot] {
                            let texture = if program.uv { &uv[start..end] } else { &[] };
                            let pixels = if program.pixels || track_sources { &pixels[start..end] } else { &[] };
                            program.run_aov(&mut serial_shader_scratch,&samples[start..end],texture,pixels,&mut values[start..end],
                                frame,coords[&options.groups[slot]],*color);
                        }
                        start = end;
                    }
                    values
                } else if !matches!(kind,"normal"|"position"|"uv"|"mist"|"diffuse_color"|"glossy_color"|"emission"|
                    "diffuse_direct"|"glossy_direct"|"environment"|"shadow"|"ao"|"vector"|
                    "denoising_depth"|"denoising_normal"|"denoising_roughness"|"denoising_diffuse_albedo"|"denoising_specular_albedo")
                    || (kind == "uv" && !output_uv) || workbench
                { continue; } else { samples.iter().enumerate().map(|(i,surface)| {
                    let hit = surface.reverse_depth().is_finite();
                    if kind == "vector" {
                        // EEVEE leaves the vector pass empty while motion blur is on.
                        let Some(motion) = motion.as_ref().filter(|_| options.shutter.is_none()) else { return [0.;4]; };
                        return velocity(motion,i,surface,Vec2::ZERO,pixels);
                    }
                    if kind == "mist" {
                        let [start,range,exponent] = options.mist;
                        let distance = if !hit { camera.far } else if settings.orthographic != 0 {
                            surface.axial_depth()
                        } else { Vec3::from_array(surface.view).length() };
                        return [((distance-start)/range.max(f32::MIN_POSITIVE)).clamp(0.,1.).powf(exponent),0.,0.,1.];
                    }
                    if kind == "denoising_depth" { return [if hit { surface.axial_depth() } else { 1e10 },0.,0.,1.]; }
                    if kind == "environment" && !hit {
                        let (_,ray) = base.view_ray(i%width,i/width,Vec2::ZERO);
                        return sky.radiance(inverse_view.transform_vector3(ray)).extend(1.).to_array();
                    }
                    if !hit { return if kind == "shadow" { [1.;4] } else { [0.;4] }; }
                    let m = if programs.is_empty() && !uses_color && !uses_texture {
                        &materials[surface.material as usize]
                    } else { &evaluated[i] };
                    let iterated = iterated_pass.as_ref()
                        .filter(|_| dynamic[surface.material as usize].is_some_and(|index| programs[index].iterates_lights()))
                        .map_or_else(program::IteratedLight::default,|passes| passes[i]);
                    let value = match kind {
                        "normal" => inverse_view.transform_vector3(Vec3::from_array(surface.normal)).normalize_or_zero(),
                        "denoising_normal" => Vec3::from_array(surface.normal)*Vec3::new(1.,1.,-1.),
                        "position" => inverse_view.transform_point3(Vec3::from_array(surface.view)),
                        "uv" => Vec3::new(uv[i].x,uv[i].y,1.),
                        "diffuse_color" => rgb(m.diffuse)+rgb(m.translucent)+iterated.diffuse_color(),
                        "glossy_color" => rgb(m.specular)+rgb(m.transmission)+iterated.specular_color(),
                        "denoising_diffuse_albedo"|"denoising_specular_albedo" => {
                            let weight = |roughness: f32| {
                                if !options.denoise_weight_roughness { return 0.; }
                                let r = (roughness.powi(2)/0.15).clamp(0.,1.);
                                r*r*(3.-2.*r)
                            };
                            let reflection = weight(m.specular[3]);
                            let refraction = weight(refraction_roughness(m.translucent[3],m.transmission[3]));
                            if kind == "denoising_diffuse_albedo" {
                                rgb(m.diffuse)+rgb(m.translucent)+rgb(m.specular)*reflection+rgb(m.transmission)*refraction
                            } else { rgb(m.specular)*(1.-reflection)+rgb(m.transmission)*(1.-refraction) }
                        }
                        "denoising_roughness" => {
                            let diffuse = (rgb(m.diffuse)+rgb(m.translucent)).element_sum();
                            let specular = rgb(m.specular).element_sum();
                            let transmit = rgb(m.transmission).element_sum();
                            let roughness = (diffuse+specular*m.specular[3]
                                +transmit*refraction_roughness(m.translucent[3],m.transmission[3]))
                                /(diffuse+specular+transmit).max(f32::MIN_POSITIVE);
                            Vec3::new(roughness,0.,0.)
                        }
                        "diffuse_direct"|"glossy_direct"|"shadow"|"ao" => {
                            let p = Vec3::from_array(surface.view);
                            let v = if settings.orthographic != 0 { Vec3::Z } else { (-p).normalize_or_zero() };
                            let n = Vec3::from_array(surface.normal);
                            let n = if n.dot(v) < 0. { -n } else { n };
                            let flags = &mask[i*words..(i+1)*words];
                            if kind == "shadow" {
                                let mut lit = Vec3::ZERO;
                                let mut unshadowed = Vec3::ZERO;
                                direct_light(m,n,v,p,lights,&node_lights,&[],|index,d,s| {
                                    let light = d+s;
                                    if light_links.get(index).and_then(|link| link.receivers.as_ref())
                                        .is_some_and(|link| !link.includes(options.groups[surface.material as usize])) { return; }
                                    unshadowed += light;
                                    if flags.get(index/32).is_none_or(|word| word & (1 << (index%32)) == 0) { lit += light; }
                                });
                                Vec3::splat((lit/unshadowed.max(Vec3::splat(f32::MIN_POSITIVE))).element_sum()/3.)
                            } else if let ("ao",Some(ao)) = (kind,ao.as_ref()) {
                                Vec3::splat(ao.sample(i,surface,&ao_hiz))
                            } else {
                                let specular = kind == "glossy_direct";
                                let color = if specular { rgb(m.specular) } else { rgb(m.diffuse) };
                                let mut radiance = if specular { iterated.specular } else { iterated.diffuse };
                                if color != Vec3::ZERO {
                                    radiance += probe * color;
                                    direct_light(m,n,v,p,lights,&node_lights,flags,|index,d,s| {
                                        if light_links.get(index).and_then(|link| link.receivers.as_ref()).is_none_or(|link|
                                            link.includes(options.groups[surface.material as usize])) {
                                            radiance += if specular { s } else { d };
                                        }
                                    });
                                }
                                radiance
                            }
                        }
                        "environment" => Vec3::ZERO,
                        _ => rgb(m.emission)-iterated.diffuse-iterated.specular,
                    };
                    value.extend(1.).to_array()
                }).collect() };
                if data_pass(kind) {
                    passes.push((index,taa::Sample::shift(&values,data_tap,width,|v| v)));
                    continue;
                }
                let at = passes.iter().position(|(key,_)| *key == index).unwrap_or_else(|| {
                    passes.push((index,vec![[0.;4];values.len()]));
                    passes.len()-1
                });
                let sum = &mut passes[at].1;
                match film_filter.get(step as usize) {
                    Some(filter) => filter.add_pass(sum,&values,width,height),
                    None => for (sum,value) in sum.as_flattened_mut().iter_mut().zip(values.as_flattened()) { *sum += value; },
                }
            }
        }
        if probe_lighting {
            let _phase = timings.phase(Phase::Probe);
            let update = |scratch: &mut program::Scratch,index: usize,(surface,material,base): (&Surface,&mut Material,Option<&mut Vec3>)| {
                if programs.is_empty() { *material = materials[surface.material as usize]; }
                let mut normal = Vec3::from_array(surface.normal);
                if normal == Vec3::ZERO {
                    if let Some(base) = base { *base = probe; }
                    return;
                }
                let p = Vec3::from_array(surface.view);
                if normal.dot(if settings.orthographic != 0 { Vec3::Z } else { -p }) < 0. { normal = -normal; }
                let eye = if settings.orthographic != 0 { Vec3::Z } else { (-p).normalize_or_zero() };
                let reflected = 2.*eye.dot(normal)*normal-eye;
                let roughness = material.specular[3].clamp(0.,1.);
                let m = roughness*roughness;
                let smooth = 1.-m;
                let dominant = normal.lerp(reflected,smooth*(smooth.sqrt()+m)).normalize_or_zero();
                let direction = inverse_view.transform_vector3(dominant);
                let p = inverse_view.transform_point3(p);
                let n = inverse_view.transform_vector3(normal);
                let diffuse = irradiance.iter().find_map(|grid| grid.sample(p,n)).unwrap_or(probe);
                let evaluate_direction = |scratch: &mut program::Scratch,direction| {
                    let environment = if env_lighting { sky.indirect_radiance(direction) } else { probe };
                    if let Some(geometry) = capture
                        && let Some((reflector,ray)) = reflections.iter().find_map(|reflector| {
                            reflector.ray(p,n,direction).map(|ray| (reflector,ray))
                        })
                    { environment.lerp(captured_light(scratch,geometry,reflector,&ray),ray.influence) } else { environment }
                };
                let blurred = |scratch: &mut program::Scratch,direction: Vec3,roughness: f32| {
                    let mut radiance = evaluate_direction(scratch,direction);
                    if roughness > 0.05 && (env_lighting || capture.is_some()) {
                        let (x,y) = direction.any_orthonormal_pair();
                        let radius = roughness*roughness;
                        for tangent in [x,-x,y,-y] {
                            radiance += evaluate_direction(scratch,(direction+tangent*radius).normalize_or_zero());
                        }
                        radiance *= 0.2;
                    }
                    radiance
                };
                let specular = blurred(scratch,direction,roughness);
                if let Some(base) = base { *base = specular; }
                let mut correction = (diffuse-probe)*rgb(material.diffuse)+(specular-probe)*rgb(material.specular);
                let mut refraction = rgb(material.transmission);
                let mut translucency = rgb(material.translucent);
                if translucency != Vec3::ZERO || refraction != Vec3::ZERO {
                    let slot = surface.material as usize;
                    let distance = thickness.get(options.groups[slot] as usize).copied().unwrap_or(0.);
                    let slab = slabs.get(slot).copied().unwrap_or(false);
                    let sphere = distance != 0. && !slab;
                    let point = Vec3::from_array(surface.view);
                    let ior = material.transmission[3];
                    let roughness = material.translucent[3];
                    let refractive_distance = if ior == 0. { 0. } else { distance };
                    // An enclosed medium crosses two interfaces. Thin glass
                    // already accounts for both in its combined closure.
                    if distance != 0. { translucency *= translucency; }
                    if refractive_distance != 0. { refraction *= refraction; }
                    if refraction != Vec3::ZERO {
                        let (direction,perceived) = transmission_direction(normal,eye,ior,roughness,refractive_distance,slab);
                        let incoming = blurred(scratch,inverse_view.transform_vector3(direction),perceived);
                        let screen_radiance = match (&back,screen,options.trace,pass_step) {
                            (Some(back),Some(screen),Some(trace),Some(step))
                                if refraction_layer.get(slot) == Some(&true) =>
                                back.trace(index,screen,trace,step,point,normal,eye,roughness,ior,refractive_distance,slab),
                            _ => None,
                        };
                        correction += refraction*screen_radiance.map_or(incoming,|(radiance,weight)| incoming.lerp(radiance,weight));
                    }
                    if translucency != Vec3::ZERO {
                        let indirect = if sphere {
                            irradiance.iter().find_map(|grid| {
                                let a = grid.sample(p,n)?;
                                let b = grid.sample(p,-n)?;
                                Some((a+b)*0.5)
                            }).unwrap_or(probe)
                        } else { irradiance.iter().find_map(|grid| grid.sample(p,-n)).unwrap_or(probe) };
                        correction += indirect*translucency;
                    }
                    let ltc = (refraction != Vec3::ZERO).then(|| {
                        let (_,interface,view) = refraction::far_interface(normal,eye,ior,roughness,refractive_distance,slab);
                        let eta = if refractive_distance == 0. { ior.recip() } else { ior };
                        ltc_light::Ltc::transmission(interface,view,ior,eta,roughness)
                    });
                    for (light_index,(light,shape)) in lights.iter().zip(&node_lights).enumerate() {
                        let glossy = ltc.as_ref().map_or(Vec3::ZERO, |ltc| shape.refracted(light,point,ltc)) * refraction;
                        let mut color = glossy;
                        if translucency != Vec3::ZERO {
                            let (direction,attenuation) = incident(light,point);
                            let diffuse = if sphere { 0.25/PI } else { (-normal.dot(direction)).max(0.)/PI };
                            color += translucency*diffuse*rgb(light.power)*attenuation;
                        }
                        if color == Vec3::ZERO { continue; }
                        if shadows.as_ref().is_some_and(|shadows| {
                            shadows.transmission_blocked(slot,point,normal,light,light_index,distance,pass_step.unwrap_or(0))
                        }) { continue; }
                        correction += color;
                    }
                }
                material.emission = (rgb(material.emission)+correction).extend(material.emission[3]).to_array();
            };
            if screen.is_some() && options.trace.is_some() {
                if count >= 128*1024 {
                    samples.par_iter().zip(&mut evaluated).zip(&mut fallback).enumerate()
                        .for_each_init(program::Scratch::default,|scratch,(i,((s,m),f))| update(scratch,i,(s,m,Some(f))));
                } else {
                    for (i,((s,m),f)) in samples.iter().zip(&mut evaluated).zip(&mut fallback).enumerate() {
                        update(&mut serial_probe_scratch,i,(s,m,Some(f)));
                    }
                }
            } else if count >= 128*1024 {
                samples.par_iter().zip(&mut evaluated).enumerate()
                    .for_each_init(program::Scratch::default,|scratch,(i,(s,m))| update(scratch,i,(s,m,None)));
            } else {
                for (i,(s,m)) in samples.iter().zip(&mut evaluated).enumerate() { update(&mut serial_probe_scratch,i,(s,m,None)); }
            }
        }
        if let (Some(screen),Some(trace_options)) = (screen,options.trace) {
            trace.apply([width,height],samples,&mut evaluated,&fallback,screen,trace_options,first_sample + sample,|index,mats| {
                rgb(shade_angular(&samples[index],&mats[index],lights,&node_lights,settings,&mask[index*words..(index+1)*words],matcap,None))
            });
        }
        if let (Some(frame),Some(step)) = (gpu_frame,pass_step) {
            let filter = if workbench { taa.get(step as usize) } else { film_filter.get(step as usize) };
            frame.add(samples,mask,&evaluated,step,filter,&timings);
            return Ok(());
        }
        if let Some(device) = &device { return device.accumulate(samples,dst,mask,&evaluated); }
        let _phase = timings.phase(Phase::Material);
        let calculate = |idx: usize,s: &Surface| {
            let slot = s.material as usize;
            let m = if evaluated.is_empty() { &materials[slot] } else { &evaluated[idx] };
            let angular = if cpu_uniform { dynamic[slot].and_then(|p| programs[p].uniform_opaque()) } else { None };
            shade_angular(s,m,lights,&node_lights,settings,&mask[idx*words..(idx+1)*words],matcap,angular)
        };
        if let Some((bounds,_)) = bounded {
            let first = bounds.min[1]*width;
            dst[first..bounds.max[1]*width].par_chunks_mut(width).enumerate().for_each(|(y,row)| {
                let start = first+y*width+bounds.min[0];
                let line = &mut row[bounds.min[0]..bounds.max[0]];
                let len = line.len();
                for (x,(d,s)) in line.iter_mut().zip(&samples[start..start+len]).enumerate() {
                    *d = calculate(start+x,s);
                }
            });
            return Ok(());
        }
        let shade = |(idx,(surface,dst)): (usize,(&Surface,&mut [f32;4]))| {
            for (x,y) in dst.iter_mut().zip(calculate(idx,surface)) { *x += y; }
        };
        if count >= 128 * 1024 { samples.par_iter().zip(dst.par_iter_mut()).enumerate().for_each(shade); }
        else { samples.iter().zip(dst.iter_mut()).enumerate().for_each(shade); }
        Ok(())
    };
    for i in 0..target_samples {
        ensure!(!cancel(), "The render was cancelled");
        let jitter = taa.get(i as usize);
        let filter = film_filter.get(i as usize);
        let offset = sample_offset(i);
        // The primary data sample remains available on the CPU for exact
        // depth and coverage. Other samples can stay on the device.
        if i!=data_step && let Some(frame) = &mut gpu_frame
            && frame.raster_sample(base,offset,i,jitter.or(filter),&timings)
        { continue; }
        let mut sampled_camera = camera;
        if i != 0 {
            if let Some((aperture, focus)) = options.aperture
                && let Projection::Perspective { vertical_fov } = camera.projection
                && focus > 0.
            {
                let angle = radical_inverse(i, 7) * TAU;
                let delta = Vec2::new(angle.cos(), angle.sin()) * (aperture * radical_inverse(i, 5).sqrt());
                let forward = (camera.target - camera.eye).normalize();
                let right = forward.cross(camera.up).normalize();
                let up = right.cross(forward);
                let shift = right * delta.x + up * delta.y;
                sampled_camera.eye += shift;
                sampled_camera.target += shift;
                let extent = focus * (vertical_fov * 0.5).tan();
                sampled_camera.shift -= 0.5 * Vec2::new(delta.x * height as f32 / (width as f32 * camera.pixel_aspect), delta.y) / extent;
            }
        }
        let shifted = if sampled_camera.eye != camera.eye {
            let offsets = sample_offsets.get(i as usize).map_or(&[][..],std::slice::from_ref);
            Some(build_raster(sampled_camera,offsets)?)
        } else { None };
        let raster = shifted.as_ref().unwrap_or(base);
        let raster_index = if shifted.is_some() { 0 } else { i };
        let delta = base.world_to_view().transform_vector3(sampled_camera.eye-camera.eye);
        let screen = (wants_ao || options.trace.is_some()).then_some(trace::Projection {
            raster,jitter:offset,shift:delta,clip:[camera.near,camera.far],orthographic:settings.orthographic != 0,
        });
        let volume_sample = first_sample+i+1;
        let volume_jitter = (radical_inverse(volume_sample,5)+4./5.).fract();
        let froxels = volume_depth.as_ref().and_then(|depth| {
            let _phase = timings.phase(Phase::Probe);
            let tile = options.volume_tile_size as f32;
            let centered = |base: u32,shift: f32| (radical_inverse(volume_sample,base)+shift+0.5).fract()-0.5;
            let xy_jitter = Vec2::new(-centered(2,0.5),centered(3,2./3.))*tile;
            volume::Froxels::new(options.object_media,medium,depth,&volume_lighting,inverse_view,[width,height],
                options.volume_tile_size,volume_jitter,|xy| {
                    let xy = xy+xy_jitter;
                    let [x,y] = xy.to_array().map(|v| v.max(0.) as usize);
                    let offset = offset+xy-Vec2::new(x as f32+0.5,y as f32+0.5);
                    let (origin,ray) = raster.view_ray(x,y,offset);
                    (origin+delta,ray)
                })
        });
        let view_ray = |index| {
            let (origin,ray) = raster.view_ray(index%width,index/width,offset);
            (origin+delta,ray)
        };
        let segment = |index,range: [f32;2]| {
            if let Some(grid) = &froxels {
                return grid.segment(index%width,index/width,range);
            }
            let (origin,ray) = view_ray(index);
            options.object_media.integrate(medium,origin,ray,inverse_view,range,&volume_lighting,options.volume_samples,volume_jitter)
        };
        let sample = |output: &mut Vec<Surface>, varying: &mut [Vec4], limits: &[f32], sources: &mut [SurfaceSource], excluded: &[bool]| {
            if track_mesh_sources {
                raster.sample_filtered(offset,raster_index,output,varying,limits,map,excluded,sources);
            } else {
                sources.fill(SurfaceSource::default());
                raster.sample_filtered(offset,raster_index,output,varying,limits,map,excluded,&mut []);
            }
            if let Some(points) = point_clouds {
                points.paint(raster,sampled_camera,[width,height],offset,options.clipping,output,varying,limits,excluded,sources);
            }
            if delta != Vec3::ZERO {
                for hit in output {
                    if hit.normal != [0.;3] { hit.view = (Vec3::from_array(hit.view)+delta).to_array(); }
                }
            }
        };
        {
            let _phase = timings.phase(Phase::Raster);
            if let Some(crop) = crop { raster.sample_region(offset,raster_index,crop.min,crop.max,&mut samples); }
            else { sample(&mut samples,&mut varyings,&[],&mut sources,&[]); }
        }
        let pixels = if needs_pixels { screen_pixels(raster,offset,&samples,&varyings,[width,height],needs_derivatives,&sources) } else { Vec::new() };
        if let (Some(crypto),Some(filter)) = (&mut crypto,filter) { crypto.add(&samples,filter,width); }
        if let Some(shadows) = shadows.as_ref().filter(|_| !device_shadows) {
            let _phase = timings.phase(Phase::Shadows);
            shadows.sample(&samples,shadow_sources,i,settings.orthographic != 0,&mut mask)?;
        }
        // Shadows above use the geometric normals; lighting uses the shading ones.
        shade_normals(&mut samples,&varyings,&pixels);
        let back = if let (Some((surfaces,uv,colors,hiz,shadow)),Some(screen)) = (&mut behind,screen)
            && samples.iter().any(|hit| hit.normal != [0.;3] && refraction_layer[hit.material as usize])
        {
            sample(surfaces,uv,&[],&mut sources,&refraction_layer);
            hiz.sync(surfaces,[width,height],screen::Depth::new(screen));
            let pixels = if needs_pixels { screen_pixels(raster,offset,surfaces,uv,[width,height],needs_derivatives,&sources) } else { Vec::new() };
            if let Some(shadows) = &shadows {
                shadows.sample(surfaces,shadow_sources,i,settings.orthographic != 0,shadow)?;
            }
            shade_normals(surfaces,uv,&pixels);
            colors.fill([0.;4]);
            draw(surfaces,uv,&pixels,colors,shadow,None,None,None,None,i)?;
            Some(refraction::BackLayer { hiz,colors,size:[width,height] })
        } else { None };
        let apply_workbench = |pixels: &mut [[f32;4]]| {
            if let Some(look) = options.workbench {
                let effect = bounded.map_or(region,|(geometry,_)| geometry);
                if let (Some(shadow),Some(dir)) = (workbench_shadow,shadow_direction) {
                    for y in effect.min[1]..effect.max[1] {
                        let range = y*width+effect.min[0]..y*width+effect.max[0];
                        shadow.apply(&samples[range.clone()],mask.get(range.clone()).unwrap_or(&[]),&mut pixels[range],
                            dir,settings.orthographic != 0);
                    }
                }
                look.effects(&samples,pixels,options.groups,[width,height],base.pixel_scale(),settings.orthographic == 0,
                    i,target_samples,effect);
            }
        };
        if temp.is_empty() {
            draw(&samples,&varyings,&pixels,&mut film,&mask,screen,Some(i),back,gpu_frame.as_mut(),i)?;
            if gpu_frame.is_none() { apply_workbench(&mut film); }
        } else {
            if bounded.is_none() { temp.fill([0.;4]); }
            if peel {
                layer.fill([0.;4]);
                weights.fill(0.);
                optical.fill((Vec3::ONE,options.volume_range[0]));
                draw(&samples,&varyings,&pixels,&mut layer,&mask,screen,Some(i),back,None,i)?;
                let hash_noise = radical_inverse(first_sample+i+1,7);
                let splat_hits = splats.rasterize(&mut temp,&mut weights,raster,sampled_camera,[width,height],offset,
                    options.workbench,program::Frame { world: inverse_view,
                        lighting: frame.lighting.map(|lighting| Lighting { sample: i, ..lighting }), ..frame },
                    hash_noise,|surface,material| rgb(shade_angular(surface,material,lights,&node_lights,settings,&[],matcap,None)));
                if !streamed && i == data_step && (!splat_hits.is_empty() || dithered.contains(&true)) {
                    depth.resize(count, f32::INFINITY);
                }
                let mut fold = |hits: &[Surface], layer: &[[f32;4]], out: &mut [[f32;4]], limits: &mut [f32], weights: &mut [f32]| {
                    let mut remaining = false;
                    for (p,hit) in hits.iter().enumerate() {
                        let lease = hit.reverse_depth();
                        limits[p] = f32::NEG_INFINITY;
                        if out[p][3] < 1.
                            && let Some(splat) = splat_hits.get(p).filter(|splat| splat.depth < hit.axial_depth())
                        {
                            if i == data_step && let Some(z) = depth.get_mut(p) && z.is_infinite() {
                                *z = splat.depth;
                            }
                            let dst = Vec4::from_array(out[p]);
                            let color = if let Some((through,previous)) = optical.get_mut(p) {
                                let end = splat.depth.min(options.volume_range[1]);
                                let medium = segment(p,[*previous,end]);
                                let incoming = *through * medium.light;
                                if let Some((_,plane)) = &mut volume_pass {
                                    plane[p] = (Vec4::from_array(plane[p]) + incoming.extend(0.)).to_array();
                                }
                                let color = dst.truncate() + incoming + *through * medium.transmission * splat.color;
                                *through = Vec3::ZERO;
                                *previous = end;
                                color
                            } else if workbench && weights[p] > 0. {
                                let color = dst.truncate() * (dst.w / weights[p].clamp(1e-4,5e4)) + splat.color * (1. - dst.w);
                                weights[p] = 0.;
                                color
                            } else {
                                dst.truncate() + splat.color * (1. - dst.w)
                            };
                            out[p] = color.extend(1.).to_array();
                            continue;
                        }
                        if !lease.is_finite() { continue; }
                        let mut pixel = Vec4::from_array(layer[p]);
                        if pixel.w < 1. {
                            let scale = stroke_hash_scale.or_else(|| {
                                if !dithered.get(hit.material as usize).copied().unwrap_or(false) { return None; }
                                let pos = Vec3::from_array(hit.view);
                                let normal = Vec3::from_array(hit.normal);
                                let (x,y) = (p % width,p / width);
                                let footprint = |x,y| {
                                    let (origin, ray) = raster.view_ray(x,y,offset);
                                    let origin = origin + delta;
                                    let facing = ray.dot(normal);
                                    if facing == 0. { return 0.; }
                                    let adjacent = origin + ray * ((pos - origin).dot(normal) / facing);
                                    (adjacent-pos).length()
                                };
                                let derivative = footprint(x+1,y).max(footprint(x,y+1));
                                Some(alpha_hash_scale(if derivative > 0. { (0.1*derivative).recip() } else { 1. }))
                            });
                            if let Some(scale) = scale {
                                let position = inverse_view.transform_point3(Vec3::from_array(hit.view));
                                if pixel.w <= 0. || 1.-pixel.w > alpha_threshold(position,scale,hash_noise) {
                                    limits[p] = lease;
                                    remaining = true;
                                    continue;
                                }
                                pixel = (pixel.truncate()/pixel.w).extend(1.);
                            }
                        }
                        let alpha = pixel.w;
                        if i == data_step && let Some(z) = depth.get_mut(p) && z.is_infinite() && alpha > 0. {
                            *z = hit.axial_depth();
                        }
                        let dst = Vec4::from_array(out[p]);
                        let trans = 1. - dst.w;
                        if alpha < 1. && let Some((_,_,plane)) = &mut transparent_pass {
                            let front = Vec4::from_array(plane[p]);
                            plane[p] = (front+pixel*(1.-front.w)).to_array();
                        }
                        if let Some((through,previous)) = optical.get_mut(p) {
                            let end = hit.axial_depth().min(options.volume_range[1]);
                            let medium = segment(p,[*previous,end]);
                            let incoming = *through*medium.light;
                            if let Some((_,plane)) = &mut volume_pass {
                                plane[p] = (Vec4::from_array(plane[p])+incoming.extend(0.)).to_array();
                            }
                            let radiance = dst.truncate()+incoming;
                            *through *= medium.transmission;
                            let radiance = radiance+*through*pixel.truncate();
                            *through *= 1.-alpha;
                            *previous = end;
                            out[p] = radiance.extend(1.-through.element_sum()/3.).to_array();
                        } else if workbench && alpha < 1. {
                            let weight = workbench_transparency_weight(hit.axial_depth());
                            weights[p] += weight*alpha;
                            out[p] = (dst.truncate()+pixel.truncate()*weight).extend(1.-trans*(1.-alpha)).to_array();
                        } else if workbench {
                            let rgb = dst.truncate()*(dst.w/weights[p].clamp(1e-4,5e4));
                            out[p] = (rgb.extend(dst.w)+pixel*trans).to_array();
                            weights[p] = 0.;
                        } else { out[p] = (dst + pixel * trans).to_array(); }
                        if alpha < 1. && out[p][3] < 1. {
                            limits[p] = lease;
                            remaining = true;
                        }
                    }
                    remaining
                };
                let mut remaining = fold(&samples,&layer,&mut temp,&mut before,&mut weights);
                while remaining {
                    ensure!(!cancel(),"The render was cancelled");
                    sample(&mut deeper,&mut varyings,&before,&mut sources,&[]);
                    if deeper.iter().all(|hit| !hit.reverse_depth().is_finite()) {
                        // Transparent mesh layers may end before the nearest
                        // covered Gaussian; fold that final depth event too.
                        if !splat_hits.is_empty() {
                            fold(&deeper,&layer,&mut temp,&mut before,&mut weights);
                        }
                        break;
                    }
                    if let Some(shadows) = &shadows {
                        shadows.sample(&deeper,shadow_sources,i,settings.orthographic != 0,&mut deeper_mask)?;
                    }
                    layer.fill([0.;4]);
                    let pixels = if needs_pixels { screen_pixels(raster,offset,&deeper,&varyings,[width,height],needs_derivatives,&sources) } else { Vec::new() };
                    shade_normals(&mut deeper,&varyings,&pixels);
                    draw(&deeper,&varyings,&pixels,&mut layer,&deeper_mask,None,None,None,None,i)?;
                    remaining = fold(&deeper,&layer,&mut temp,&mut before,&mut weights);
                }
                if let Some((_,sum,current)) = &mut transparent_pass {
                    for (sum,value) in sum.as_flattened_mut().iter_mut().zip(current.as_flattened()) { *sum += value; }
                    current.fill([0.;4]);
                }
                if workbench {
                    for (pixel,weight) in temp.iter_mut().zip(weights.iter().copied()) {
                        if weight > 0. {
                            let alpha = pixel[3];
                            for value in &mut pixel[..3] { *value *= alpha/weight.clamp(1e-4,5e4); }
                        }
                    }
                }
            } else { draw(&samples,&varyings,&pixels,&mut temp,&mask,screen,Some(i),back,None,i)?; }
            if has_volume || sky_visible || (peel && background.w != 0.) {
                let integrate = |index: usize, pixel: &mut [f32;4], volume: Option<&mut [f32;4]>| {
                    if pixel[3] >= 1. && (!has_volume || peel) { return; }
                    let bg = if sky_visible {
                        let (_,ray) = view_ray(index);
                        sky.radiance(inverse_view.transform_vector3(ray)).extend(1.)*sky_opacity
                    } else if peel { background } else { Vec4::ZERO };
                    let result = if let Some(&(through,previous)) = optical.get(index) {
                        let far = segment(index,[previous,options.volume_range[1]]);
                        let visibility = through*far.transmission;
                        let incoming = through*far.light;
                        if let Some(volume) = volume { *volume = (Vec4::from_array(*volume)+incoming.extend(0.)).to_array(); }
                        let light = Vec4::from_array(*pixel).truncate()+incoming+visibility*bg.truncate();
                        light.extend(1.-(1.-bg.w)*visibility.element_sum()/3.)
                    } else {
                        let behind = Vec4::from_array(*pixel)+bg*(1.-pixel[3]);
                        if has_volume {
                            let depth = samples[index].axial_depth();
                            let [start,end] = options.volume_range;
                            let medium = froxels.as_ref().map_or_else(|| segment(index,[start,end.min(depth)]),
                                |grid| grid.resolve(index%width,index/width,depth));
                            if let Some(volume) = volume { *volume = (Vec4::from_array(*volume)+medium.light.extend(0.)).to_array(); }
                            medium.over(behind)
                        } else { behind }
                    };
                    *pixel = result.to_array();
                };
                if let Some((_,plane)) = &mut volume_pass {
                    if count >= 128*1024 {
                        temp.par_iter_mut().zip(plane).enumerate().for_each(|(index,(pixel,volume))| integrate(index,pixel,Some(volume)));
                    } else {
                        temp.iter_mut().zip(plane).enumerate().for_each(|(index,(pixel,volume))| integrate(index,pixel,Some(volume)));
                    }
                } else if count >= 128*1024 {
                    temp.par_iter_mut().enumerate().for_each(|(index,pixel)| integrate(index,pixel,None));
                } else {
                    temp.iter_mut().enumerate().for_each(|(index,pixel)| integrate(index,pixel,None));
                }
            }
            apply_workbench(&mut temp);
            if let Some((dof, scratch)) = &mut workbench_dof {
                dof.apply(scratch, [width, height], &samples, &mut temp, i, target_samples);
            }
            if let Some((motion,scale,blur)) = &mut motion_blur {
                blur.apply(&mut temp,&samples,[width,height],*scale,camera.far,first_sample+i,
                    |index,surface| velocity(motion,index,surface,offset,&pixels));
            }
            let _phase = timings.phase(Phase::Filter);
            if let Some(sink) = panorama.as_deref_mut() {
                sink.add(first_sample+i, -offset, &temp, &samples);
            } else if let Some(filter) = filter {
                filter.add_film(&mut film,&mut film_weights,&temp,width,height,options.exposure,region);
            } else if let Some(jitter) = jitter {
                jitter.add(&mut film,&mut temp,width,height,region);
            } else {
                for (dst,src) in film.as_flattened_mut().iter_mut().zip(temp.as_flattened()) { *dst += *src; }
            }
        }
        if i == data_step && !streamed {
            if depth.is_empty() {
                depth = taa::Sample::shift(&samples,data_tap,crop.map_or(width,|region| region.size()[0]),|s| s.axial_depth());
            } else if data_tap != (0,0) {
                depth = taa::Sample::shift(&depth,data_tap,width,std::convert::identity);
            }
        }
    }
    if let Some(frame) = gpu_frame {
        film = frame.finish(&timings)?;
        if let Some(crop) = crop {
            let clear = taa::constant_background(settings.background,if workbench { taa } else { &film_filter },workbench,options.exposure);
            film = crop.expand(width,height,&film,if smaa_workbench { taa::log_color(clear) } else { clear });
            depth = crop.expand(width,height,&depth,f32::INFINITY);
        }
    } else if !film_filter.is_empty() && !streamed {
        for y in region.min[1]..region.max[1] {
            let row = y*width+region.min[0]..y*width+region.max[0];
            for (pixel,weight) in film[row.clone()].iter_mut().zip(&film_weights[row]) {
                let scale = weight.recip();
                for value in pixel { *value *= scale; }
            }
        }
    } else if taa.is_empty() {
        let scale = (target_samples as f32).recip();
        for value in film.as_flattened_mut() { *value *= scale; }
    } else {
        let weight = taa.iter().map(|sample| sample.weight).sum::<f32>().recip();
        for y in region.min[1]..region.max[1] {
            let row = &mut film[y*width+region.min[0]..y*width+region.max[0]];
            for value in row.as_flattened_mut() { *value *= weight; }
            if !smaa_workbench { taa::resolve_workbench(row); }
        }
    }
    if bounded.is_some() {
        let flat = taa::constant_background(settings.background,if workbench { taa } else { &film_filter },workbench,options.exposure);
        let flat = if smaa_workbench { taa::log_color(flat) } else { flat };
        film[..region.min[1]*width].fill(flat);
        for row in film[region.min[1]*width..region.max[1]*width].chunks_mut(width) {
            row[..region.min[0]].fill(flat);
            row[region.max[0]..].fill(flat);
        }
        film[region.max[1]*width..].fill(flat);
    }
    if smaa_workbench {
        if let Some(aa) = ba_imaging::smaa::resolve_workbench([width,height], &film) {
            film = aa;
        }
        taa::resolve_workbench(&mut film);
    }
    let scale = if film_filter.is_empty() { (target_samples as f32).recip() }
        else { film_filter.iter().map(|sample| sample.weight).sum::<f32>().recip() };
    for (index,plane) in &mut passes {
        if options.passes.get(*index).is_none_or(|pass| !data_pass(pass.0)) {
            for value in plane.as_flattened_mut() { *value *= scale; }
        }
    }
    for (kind,&(light,color,_)) in light_pairs.iter().enumerate() {
        let Some(light) = light else { continue; };
        let color = color.unwrap_or(options.passes.len()+kind);
        let Some(light) = passes.iter().position(|(i,_)| *i == light) else { continue; };
        let Some(color) = passes.iter().position(|(i,_)| *i == color) else { continue; };
        let (light,color) = if light < color {
            let (before,after) = passes.split_at_mut(color);
            (&mut before[light].1,&after[0].1)
        } else {
            let (before,after) = passes.split_at_mut(light);
            (&mut after[0].1,&before[color].1)
        };
        for (light,color) in light.iter_mut().zip(color) { divide_light_pass(light,color); }
    }
    passes.retain(|(index,_)| *index < options.passes.len());
    // These two accumulate unfiltered, inside the per-sample composite.
    for (index,mut plane) in transparent_pass.map(|(index,sum,_)| (index,sum)).into_iter().chain(volume_pass) {
        for value in plane.as_flattened_mut() { *value *= (target_samples as f32).recip(); }
        passes.push((index,plane));
    }
    if let Some(crypto) = crypto { crypto.finish(&mut passes); }
    timings.emit(device.is_some(),crop.map_or(count,|r| { let [w,h]=r.size(); w*h }),target_samples);
    Ok(Film { pixels:film,depth,milliseconds:started.elapsed().as_secs_f64()*1000.,samples:target_samples,used_gpu:device.is_some(),passes })
}
