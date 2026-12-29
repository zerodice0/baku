use super::{Light, LightLinks, rgb, shadows::Shadows};
use glam::{Mat4, Vec2, Vec3, Vec4};
use rustc_hash::{FxHashMap, FxHashSet};
use std::f32::consts::{FRAC_PI_2, PI};

#[derive(Clone, Copy)]
pub(super) struct Lighting<'a> {
    pub lights: &'a [Light],
    pub properties: &'a [NodeLight],
    pub links: &'a [LightLinks],
    pub shadows: Option<&'a Shadows<'a>>,
    pub shadow_rays: u32,
    pub sample: u32,
}

impl Lighting<'_> {
    pub fn receives(self, index: usize, group: u32) -> bool {
        self.links.get(index).and_then(|link| link.receivers.as_ref())
            .is_none_or(|receivers| receivers.includes(group))
    }

    pub fn visibility(self, index: usize, position: Vec3, normal: Vec3, softness: f32, pixel: [u8;2]) -> f32 {
        let Some(shadows) = self.shadows else { return 1.; };
        let light = &self.lights[index];
        if light.auxiliary[0] == 0. { return 1.; }
        let props = &self.properties[index];
        let (axis, distance, _) = props.vector(light, position);
        let origin = position + normal * super::shadows::bias(position);
        if axis == Vec3::ZERO { return 1.; }
        let kind = light.position[3] as u32;
        let softness = softness.clamp(0.,1.);
        let radius = props.shadow_radius;
        let center = rgb(light.position) - origin;
        if radius == 0. || softness == 0. {
            let ray = if kind == 2 { axis } else { center.normalize_or_zero() };
            let distance = if kind == 2 { f32::INFINITY } else { center.length() };
            return u8::from(ray == Vec3::ZERO || !shadows.ray_blocked(index,origin,ray,distance)) as f32;
        }
        let (u,v) = basis(axis);
        let sequence = 13*self.sample+1;
        let rotation = shadow_noise(pixel) + Vec2::new(super::radical_inverse(sequence,5),super::radical_inverse(sequence,7));
        let ray_count = self.shadow_rays;
        let mut lit = 0;
        for sample in 0..ray_count {
            let xi = (rotation + Vec2::new(sample as f32/ray_count as f32,
                super::radical_inverse(sample,2))).fract();
            let (sin,cos) = (2.*PI*xi.y).sin_cos();
            let radial = xi.x.sqrt();
            let offset = Vec2::new(cos,sin)*radial;
            let ray = match kind {
                2 => {
                    let cos_radius = radius.cos();
                    let angle = (cos_radius+xi.x*(1.-cos_radius)).clamp(-1.,1.).acos()*softness;
                    axis*angle.cos() + (u*cos+v*sin)*angle.sin()
                }
                4 => {
                    let sample = if props.rectangle { 2.*xi-Vec2::ONE } else { offset };
                    center + (props.half_x*sample.x + props.half_y*sample.y)*softness
                }
                _ => {
                    let radius = if props.sphere { sphere_disk_radius(radius,distance) } else { radius };
                    center + (u*offset.x+v*offset.y)*(radius*softness)
                }
            };
            let length = ray.length();
            let limit = if kind == 2 { f32::INFINITY } else { length };
            if length == 0. || !shadows.ray_blocked(index,origin,ray/length,limit) { lit += 1; }
        }
        lit as f32 / ray_count as f32
    }
}

pub(super) struct NodeLight {
    pub position: Vec3,
    pub transform: Mat4,
    pub color: Vec3,
    attributes: FxHashMap<Box<str>, Vec4>,
    pub point_power: f32,
    pub factors: [f32; 3],
    half_x: Vec3,
    half_y: Vec3,
    spot_axes: [Vec3;2],
    intensity_ratio: f32,
    shape_power: f32,
    cutoff: f32,
    radius: f32,
    shadow_radius: f32,
    rectangle: bool,
    sphere: bool,
}

impl NodeLight {
    pub fn new(light: &ba_scene_graph::Light, entity: ba_scene_graph::Entity,
        data: Option<ba_blend::Value<'_>>, visibility: i64, view: Mat4, light_threshold: f32,
    ) -> Self {
        let t = entity.transform;
        let position = Vec3::new(t[3], t[7], t[11]);
        let color = Vec3::from_array(light.rgb);
        let factors = ["diff_fac", "spec_fac", "transmission_fac"].map(|name|
            data.filter(|id| id.field(name).is_some()).map_or(1., |id| id.float(name)));
        let x = view.transform_vector3(Vec3::new(t[0],t[4],t[8]));
        let y = view.transform_vector3(Vec3::new(t[1],t[5],t[9]));
        let z = view.transform_vector3(Vec3::new(t[2],t[6],t[10]));
        let y = if x.cross(y).dot(z) < 0. { -y } else { y };
        let (x_len,y_len,z_len) = (x.length(),y.length(),z.length());
        let half_x = x.normalize_or_zero() * (x_len * light.size_x * 0.5).max(0.003);
        let half_y = y.normalize_or_zero() * (y_len * light.size_y * 0.5).max(0.003);
        let spot_axes = [x,y].map(|axis| axis.normalize_or_zero() * (z_len/axis.length().max(1e-8)));
        let rectangle = light.kind == 4 && light.flags & 1 == 0;
        let rectangle_area = (half_x.length()*half_y.length()*4.).max(f32::EPSILON);
        let actual_area = rectangle_area * if rectangle { 1. } else { PI * 0.25 };
        let mrp = FRAC_PI_2 / (FRAC_PI_2 + rectangle_area.sqrt());
        let point_scale = match light.kind {
            2 => 1.,
            4 => (mrp + (1. - mrp) / PI) / PI,
            _ => 0.25 / PI,
        };
        let sun_angle = light.sun_angle.clamp(0.,179.9_f32.to_radians())*0.5;
        let radius = if light.kind == 2 { sun_angle.tan().clamp(0.001,20.) } else { light.radius.max(0.001) };
        let shape_scale = match light.kind {
            2 => (1. + radius.recip().powi(2)) / PI,
            4 => 1. / (PI * actual_area),
            _ => 1. / (4. * PI * PI * radius * radius),
        };
        let cutoff = if let Some(id) = data.filter(|id| id.int("mode") & (1 << 20) != 0) {
            let radius = id.float("att_dist");
            if radius > 0. { radius.recip().powi(2) } else { 0. }
        } else {
            let power = data.map_or(light.energy,|id| {
                let energy = if id.field("energy_new").is_some() { id.float("energy_new") } else { id.float("energy") };
                energy*id.float("exposure").exp2()
            });
            let surface = color.max_element() * (power/100.).abs() * factors.into_iter().fold(0.,f32::max);
            if surface > 0. { light_threshold/surface } else { 0. }
        };
        let shadow_radius = if light.kind == 2 { sun_angle } else { light.radius.max(0.) };
        let sphere = matches!(light.kind,1|3) && light.flags & 1 == 0;
        let factors = std::array::from_fn(|i| if visibility & (1 << (4+i)) != 0 { 0. } else { factors[i] });
        let transform = Mat4::from_cols(
            Vec3::new(t[0],t[4],t[8]).extend(0.),
            Vec3::new(t[1],t[5],t[9]).extend(0.),
            Vec3::new(t[2],t[6],t[10]).extend(0.), position.extend(1.),
        );
        Self { position, transform, color, attributes: FxHashMap::default(),
            point_power: light.energy * point_scale / PI, factors,
            half_x, half_y, spot_axes, intensity_ratio: shape_scale * PI / point_scale,
            shape_power: light.energy * shape_scale,
            cutoff, radius, shadow_radius: if light.kind == 4 { 1. } else { shadow_radius }, rectangle, sphere }
    }

    pub(super) fn world_sun(sun: &super::volume::WorldSun, shadow_half_angle: f32) -> Self {
        let (x, y) = basis(sun.direction);
        let transform = Mat4::from_cols(x.extend(0.), y.extend(0.), sun.direction.extend(0.), Vec4::W);
        let radius = sun.half_angle.tan().clamp(0.001, 20.);
        let shape_power = (1. + radius.recip().powi(2)) / PI;
        Self { position: Vec3::ZERO, transform, color: sun.irradiance, point_power: 1. / PI,
            factors: [1.; 3], attributes: FxHashMap::default(), half_x: Vec3::ZERO,
            half_y: Vec3::ZERO, spot_axes: [Vec3::ZERO; 2], intensity_ratio: shape_power * PI,
            shape_power, cutoff: 0., radius, shadow_radius: shadow_half_angle, rectangle: false, sphere: false }
    }

    pub(super) fn bind_attributes(&mut self, file: &ba_blend::Blend<'_>, object: ba_blend::Value<'_>,
        data: ba_blend::Value<'_>, names: &FxHashSet<&str>,
    ) {
        use crate::blend_bridge::coordinates::find_rgba_property;
        for &name in names {
            if let Some(rgba) = find_rgba_property(file, object, name).or_else(|| find_rgba_property(file, data, name)) {
                self.attributes.insert(name.into(), Vec4::from_array(rgba));
            }
        }
    }

    pub(super) fn attribute(&self, light: &Light, name: &str) -> Vec4 {
        let kind = light.position[3] as u32;
        match name {
            "is_point" => Vec4::splat(u8::from(kind == 1) as f32),
            "is_sun" => Vec4::splat(u8::from(kind == 2) as f32),
            "is_spot" => Vec4::splat(u8::from(kind == 3) as f32),
            "is_area" => Vec4::splat(u8::from(kind == 4) as f32),
            "cutoff_distance" => Vec4::splat(if kind == 2 { 1e20 } else { self.cutoff.sqrt().recip() }),
            _ => self.attributes.get(name).copied().unwrap_or(Vec4::ZERO),
        }
    }

    pub fn vector(&self, light: &Light, position: Vec3) -> (Vec3, f32, f32) {
        if light.position[3] == 2. { return (rgb(light.direction), 1., 1.); }
        let delta = rgb(light.position) - position;
        let direction = delta.normalize_or_zero();
        let d2 = delta.length_squared();
        let axis = direction.dot(rgb(light.direction));
        let angular = match light.position[3] as u32 {
            4 => u8::from(axis > 0.) as f32,
            3 if axis > 0. => {
                let local = Vec2::from_array(self.spot_axes.map(|v| v.dot(direction)/axis));
                let ellipse = (1.+local.length_squared()).sqrt().recip();
                let fade = ((ellipse-light.power[3])/light.auxiliary[3].max(1e-8)).clamp(0.,1.);
                fade*fade*(3.-2.*fade)
            }
            3 => 0.,
            _ => 1.,
        };
        (direction, d2.sqrt(), angular * (1. - (d2 * self.cutoff).powi(2)).max(0.).powi(2))
    }

    fn shape(&self, light: &Light, direction: Vec3, distance: f32) -> Shape {
        let (u,v) = if light.position[3] == 4. { (self.half_x,self.half_y) } else {
            let (u,v) = basis(direction);
            let radius = if self.sphere { sphere_disk_radius(self.radius,distance) } else { self.radius };
            (u*radius,v*radius)
        };
        Shape { center:direction*distance, u, v, rectangle:self.rectangle }
    }

    pub fn factor(&self, light: &Light, position: Vec3, n: Vec3, v: Vec3, glossy: bool, roughness: f32) -> f32 {
        let (direction,distance,_) = self.vector(light,position);
        if direction == Vec3::ZERO || n == Vec3::ZERO { return 0.; }
        if self.sphere && distance < self.radius { return self.intensity_ratio; }
        self.shape(light,direction,distance).evaluate(n,v,glossy.then_some(roughness))*self.intensity_ratio
    }

    pub(super) fn reflected(&self, light: &Light, position: Vec3, n: Vec3, v: Vec3,
        diffuse: Vec3, glossy: Vec3, roughness: f32,
    ) -> (Vec3,Vec3) {
        let (direction,distance,attenuation) = self.vector(light,position);
        if attenuation < 1e-6 || direction == Vec3::ZERO { return (Vec3::ZERO,Vec3::ZERO); }
        let power = self.color*(self.shape_power*attenuation);
        let d = diffuse*self.factors[0];
        let g = glossy*self.factors[1];
        if d == Vec3::ZERO && g == Vec3::ZERO { return (Vec3::ZERO,Vec3::ZERO); }
        if self.sphere && distance < self.radius { return (power*d,power*g); }
        let shape = self.shape(light,direction,distance);
        let integrate = |color,roughness| {
            if color == Vec3::ZERO { Vec3::ZERO } else { power*color*shape.evaluate(n,v,roughness) }
        };
        (integrate(d,None),integrate(g,Some(roughness)))
    }

    pub(super) fn refracted(&self, light: &Light, position: Vec3, ltc: &super::ltc_light::Ltc) -> Vec3 {
        let (direction,distance,attenuation) = self.vector(light,position);
        if attenuation < 1e-6 || direction == Vec3::ZERO { return Vec3::ZERO; }
        let power = self.color*(self.shape_power*attenuation*self.factors[2]);
        if self.sphere && distance < self.radius { return power; }
        let Shape { center, u, v, rectangle } = self.shape(light,direction,distance);
        power * super::ltc_light::evaluate_in_frame(center,u,v,ltc,rectangle)
    }

    pub(super) fn gpu_parameters(&self) -> [[f32;4]; 6] {
        [
            self.half_x.extend(self.cutoff).to_array(),
            self.half_y.extend(self.radius).to_array(),
            self.spot_axes[0].extend(0.).to_array(),
            self.spot_axes[1].extend(u8::from(self.rectangle) as f32).to_array(),
            Vec3::from_array(self.factors).extend(u8::from(self.sphere) as f32).to_array(),
            (self.color*self.shape_power).extend(0.).to_array(),
        ]
    }
}

struct Shape {
    center: Vec3,
    u: Vec3,
    v: Vec3,
    rectangle: bool,
}

impl Shape {
    fn evaluate(&self,n: Vec3,v: Vec3,roughness: Option<f32>) -> f32 {
        super::ltc_light::evaluate(self.center,self.u,self.v,n,v,roughness,self.rectangle)
    }
}

fn sphere_disk_radius(radius: f32,distance: f32) -> f32 {
    radius / (1.-(radius/distance).powi(2)).max(1e-8).sqrt()
}

// Blender's make_orthonormal_basis(), including its stable south-pole branch.
pub(super) fn basis(n: Vec3) -> (Vec3,Vec3) {
    let sign = if n.z >= 0. { 1. } else { -1. };
    let a = -1./(sign+n.z);
    let b = n.x*n.y*a;
    (Vec3::new(1.+sign*n.x*n.x*a,sign*b,-sign*n.x),Vec3::new(b,sign+n.y*n.y*a,-n.y))
}

fn shadow_noise([x,y]: [u8;2]) -> Vec2 {
    // `blue_noise` RG from Blender's utility texture, rounded to its RGBA16F values.
    const NOISE: &[u8;64*64*8] = include_bytes!("shadow_noise.lut");
    let at = 8*(usize::from(y)*64+usize::from(x));
    let a = f32::from_le_bytes(NOISE[at..at+4].try_into().unwrap());
    let b = f32::from_le_bytes(NOISE[at+4..at+8].try_into().unwrap());
    Vec2::new(a,b)
}
