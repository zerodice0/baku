use super::material::{self, Library};
use crate::{blend_bridge::BlendSidecar, dom::{Result, media::ImagePixels}, scene};
use ba_blend::Value;
use ba_scene_graph::Snapshot;
use glam::Vec3;
use rustc_hash::FxHashMap;
use std::f32::consts::PI;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
pub(super) struct Light {
    pub position: [f32; 4],
    pub direction: [f32; 4],
    pub diffuse: [f32; 4],
    pub specular: [f32; 4],
}

const TEMPERATURE: [[f32; 3]; 19] = [
    [1.,0.02749,0.], [1.,0.149664,0.], [1.,0.256644,0.008095], [1.,0.372033,0.06745],
    [1.,0.476725,0.153601], [1.,0.570376,0.259196], [1.,0.653480,0.377155], [1.,0.726878,0.501606],
    [1.,0.791543,0.628050], [1.,0.848462,0.753228], [1.,0.898581,0.874905], [1.,0.942771,0.991642],
    [0.906947,0.890456,1.], [0.828247,0.841838,1.], [0.765791,0.801896,1.], [0.715255,0.768579,1.],
    [0.673683,0.740423,1.], [0.638992,0.715588,1.], [0.609681,0.695588,1.],
];

fn blackbody(kelvin: f32) -> Vec3 {
    let lookup = |i: i32| Vec3::from_array(TEMPERATURE[i.clamp(0,18) as usize]);
    let t = ((kelvin - 1000.) / 500.).clamp(0., 18.);
    let segment = t.floor() as i32;
    let t = t.fract();
    let [a,b,c,d] = [lookup(segment-1),lookup(segment),lookup(segment+1),lookup(segment+2)];
    let rgb = ((((-a+3.*b-3.*c+d)*t+(2.*a-5.*b+4.*c-d))*t+(-a+c))*t+2.*b)*0.5;
    (rgb / rgb.dot(Vec3::new(0.2126,0.7152,0.0722))).max(Vec3::ZERO)
}

pub(super) fn collect(snapshot: &Snapshot, sidecar: &BlendSidecar, max: usize) -> Vec<Light> {
    if max == 0 { return Vec::new(); }
    let source: FxHashMap<_, _> = sidecar.blend().ids("OB").filter_map(|o| {
        let data = o.follow("data").filter(|v| matches!(v.ty(), "Light" | "Lamp"))?;
        Some((sidecar.object_key(o.old()), (o.id_name(), data)))
    }).collect();
    let mut lights = scene::ids(snapshot, snapshot.root_record().lights).filter_map(|id| {
        let light = snapshot.light(id)?;
        let transform = snapshot.entity_transform(light.entity)?;
        let axis = super::normalize([transform[2], transform[6], transform[10]]);
        let point = Vec3::new(transform[3], transform[7], transform[11]);
        let authored = source.get(&light.entity);
        let field = |name, fallback| authored.map_or(fallback, |(_, d)| d.float(name));
        let mode = authored.map_or(0, |(_, d)| d.int("mode"));
        let shape = authored.map_or(0, |(_, d)| d.int("area_shape"));
        let sun = light.kind == 2;
        let area = light.kind == 4;
        // 5.3 saved this value as `energy_new`; its `energy` is the older Cycles value.
        let energy = authored.map_or(light.energy, |(_,data)| {
            data.float(if data.field("energy_new").is_some() { "energy_new" } else { "energy" })
        });
        let mut energy = energy * 2_f32.powf(field("exposure", 0.).clamp(-50., 50.)) / if sun { 4. } else { PI };
        if mode & (1 << 25) != 0 {
            energy *= if sun { 2. * PI * (1. - (light.sun_angle * 0.25).cos()) }
                else if !area { PI * light.radius.powi(2) }
                else if shape == 4 { PI * (light.size_x * 0.5).powi(2) }
                else if shape == 5 { PI * ((light.size_x + light.size_y) * 0.25).powi(2) }
                else { light.size_x * if shape == 1 { light.size_y } else { light.size_x } };
        }
        if energy == 0. { return None; }
        let mut rgb = Vec3::from_array(light.rgb);
        if let Some((_, l)) = authored {
            rgb = Vec3::new(l.float("r"), l.float("g"), l.float("b"));
            if mode & (1 << 24) != 0 { rgb *= blackbody(l.float("temperature")); }
        }
        let diffuse = field("diff_fac", 1.);
        let specular = field("spec_fac", 1.);
        let light = Light {
            position: if sun { axis.extend(0.).to_array() } else { point.extend(1.).to_array() },
            // Sphere lights, including the Spot converted by Blender, have no simple-light cone.
            direction: axis.extend(if area { 1. } else { 0. }).to_array(),
            diffuse: (rgb * energy * diffuse).extend(0.).to_array(),
            specular: (rgb * energy * specular).extend(0.).to_array(),
        };
        let priority = if sun { 5 } else if area { if shape >= 4 { 4 } else { 3 } } else { 2 };
        Some((priority, authored.map_or("", |(name, _)| *name), id, light))
    }).collect::<Vec<_>>();
    lights.sort_unstable_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
    lights.into_iter().take(max).map(|(_, _, _, light)| light).collect()
}

#[derive(Clone, Copy, Default)]
pub(super) struct Dome {
    pub illumination: Vec3,
    pub color: Vec3,
    pub texture: u32,
    pub rotation: f32,
    pub show: bool,
}

impl Dome {
    pub fn active(self) -> bool { self.texture != 0 || self.color != Vec3::ZERO }
}

pub(super) fn world(scene: Value<'_>, materials: &mut Library<'_>) -> Result<Dome> {
    let Some(world) = scene.follow("world") else { return Ok(Dome::default()); };
    let Some(tree) = world.follow("nodetree") else { return Ok(Dome::default()); };
    let Some(out) = material::output(tree, "ShaderNodeOutputWorld") else { return Ok(Dome::default()); };
    let Some((background, _)) = material::input(out, "Surface").and_then(|s| material::link(tree, s)) else { return Ok(Dome::default()); };
    if background.string("idname") != "ShaderNodeBackground" { return Ok(Dome::default()); }
    let strength = material::scalar(tree, background, "Strength", 1.);
    let base = material::color(tree, background, "Color", Vec3::ZERO);
    let source = material::input(background, "Color").and_then(|s| material::link(tree, s));
    if let Some((node, _)) = source
        && node.string("idname") == "ShaderNodeTexEnvironment" && let Some(image) = node.follow("id")
    {
        let texture = materials.image(image, false, false)?;
        let rotation = material::input(node, "Vector").and_then(|s| material::link(tree, s)).and_then(|(n, _)|
            material::input(n, "Rotation").and_then(|s| s.follow("default_value"))).map_or(0., |v| v.floats::<3>("value")[2]);
        let color = Vec3::splat(strength);
        return Ok(Dome { texture, color, illumination:color, rotation, show:false });
    }
    let color = base * strength;
    Ok(Dome { illumination: color, color, show: false, ..Dome::default() })
}

pub(super) fn studio(value: Option<Value<'_>>, materials: &mut Library<'_>) -> Result<Dome> {
    let Some(value) = value else { return Ok(Dome::default()); };
    let local;
    let bytes = match value.string("lookdev_light") {
        "city.exr" => &include_bytes!("../../../eevee/studiolights/world/city.exr")[..],
        "courtyard.exr" => include_bytes!("../../../eevee/studiolights/world/courtyard.exr"),
        "forest.exr" => include_bytes!("../../../eevee/studiolights/world/forest.exr"),
        "interior.exr" => include_bytes!("../../../eevee/studiolights/world/interior.exr"),
        "night.exr" => include_bytes!("../../../eevee/studiolights/world/night.exr"),
        "studio.exr" => include_bytes!("../../../eevee/studiolights/world/studio.exr"),
        "sunrise.exr" => include_bytes!("../../../eevee/studiolights/world/sunrise.exr"),
        "sunset.exr" => include_bytes!("../../../eevee/studiolights/world/sunset.exr"),
        path => {
            let path = std::path::Path::new(path);
            if !path.is_absolute() { return Ok(Dome::default()); }
            local = std::fs::read(crate::blend_bridge::external_path(path)?.as_ref())?;
            &local
        }
    };
    let img = image::load_from_memory(bytes).map_err(anyhow::Error::from)?.into_rgba32f();
    let (w, h) = img.dimensions();
    let mut pixels = img.into_raw();
    let stride = w as usize * 4;
    for y in 0..h as usize / 2 {
        let opposite = (h as usize - 1 - y) * stride;
        let (a, b) = pixels.split_at_mut(opposite);
        a[y * stride..][..stride].swap_with_slice(&mut b[..stride]);
    }
    let texture = materials.add_image(ImagePixels::new(w, h, pixels)?, false, false)?;
    let color = Vec3::splat(value.float("studiolight_intensity") * 0.5);
    Ok(Dome { texture, color, illumination:color, rotation: -value.float("studiolight_rot_z"), show: true })
}
