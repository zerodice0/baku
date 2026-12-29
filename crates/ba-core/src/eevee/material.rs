use anyhow::{Result, bail, ensure};
use ba_scene_graph::shader::{MaterialGraph, Value};
use glam::{Vec3, Vec4};
use std::collections::BTreeSet;

/// Premultiplied diffuse and specular weights, packed identically for the CPU
/// evaluator and the compute shader.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Material {
    pub diffuse: [f32; 4], // RGB, opacity
    pub specular: [f32; 4], // RGB, perceptual roughness
    pub emission: [f32; 4],
    pub transmission: [f32; 4], // Refraction RGB, IOR (zero for a thin wall)
    pub translucent: [f32; 4], // RGB, refraction roughness
}
unsafe impl bytemuck::Zeroable for Material {}
unsafe impl bytemuck::Pod for Material {}

impl Material {
    pub const EMPTY: Self = Self { diffuse: [0.; 4], specular: [0.; 4], emission: [0.; 4], transmission: [0.; 4], translucent: [0.; 4] };

    pub fn workbench(mut color: [f32; 3], opacity: f32, metallic: f32, roughness: f32, xray: f32) -> Self {
        let unorm = |v: f32| (v.clamp(0., 1.) * 255.).round() / 255.;
        let opacity = unorm(opacity) * xray;
        let mut metallic = unorm(metallic);
        let mut roughness = unorm(roughness.max(0.).sqrt());
        // The forward transparency pass reads the original material. Only
        // opaque composition packs the pair into the G-buffer alpha channel.
        if opacity == 1. {
            metallic = (metallic * 7.).trunc() / 7.;
            roughness = (roughness * 31.).trunc() / 31.;
            color = color.map(super::workbench::half_float);
        }
        let c = Vec3::from_array(color);
        Self {
            diffuse: (c * (1. - metallic)).extend(opacity).to_array(),
            specular: Vec3::splat(0.05).lerp(c, metallic).extend(roughness).to_array(),
            emission: c.extend(metallic).to_array(),
            ..Self::EMPTY
        }
    }

    pub(super) fn with_workbench_texture(self, color: Vec3) -> Self {
        let metallic = self.emission[3];
        let color = if self.diffuse[3] == 1. {
            Vec3::from_array(color.to_array().map(super::workbench::half_float))
        } else { color };
        Self {
            diffuse:(color * (1. - metallic)).extend(self.diffuse[3]).to_array(),
            specular:Vec3::splat(0.05).lerp(color,metallic).extend(self.specular[3]).to_array(),
            emission:color.extend(metallic).to_array(),
            ..Self::EMPTY
        }
    }

    pub fn default_surface() -> Self {
        Self { diffuse: [0.8, 0.8, 0.8, 1.], specular: [0.04, 0.04, 0.04, 0.5], ..Self::EMPTY }
    }

    pub(super) fn combine(self, other: Self, a: f32, b: f32) -> Self {
        // The film applies coverage once, after the closures have been shaded.
        let (a, b) = (a * self.diffuse[3], b * other.diffuse[3]);
        let opacity = (a + b).min(1.);
        let denominator = opacity.max(f32::MIN_POSITIVE);
        let (a, b) = (a / denominator, b / denominator);
        let sum = |u: [f32; 4], v: [f32; 4]| (Vec4::from_array(u) * a + Vec4::from_array(v) * b).to_array();
        let mut specular = sum(self.specular, other.specular);
        specular[3] /= (a + b).max(f32::MIN_POSITIVE);
        let mut diffuse = sum(self.diffuse, other.diffuse);
        diffuse[3] = opacity;
        // The refraction IOR and roughness average by the refracted energy.
        let energy = |m: Self, weight: f32| m.transmission[..3].iter().sum::<f32>() * weight;
        let (x, y) = (energy(self, a), energy(other, b));
        let average = |u: f32, v: f32| (u * x + v * y) / (x + y).max(f32::MIN_POSITIVE);
        let mut transmission = sum(self.transmission, other.transmission);
        transmission[3] = average(self.transmission[3], other.transmission[3]);
        let mut translucent = sum(self.translucent, other.translucent);
        translucent[3] = average(self.translucent[3], other.translucent[3]);
        Self { diffuse, specular, emission: sum(self.emission, other.emission), transmission, translucent }
    }
}

fn link<'a>(graph: &'a MaterialGraph, id: u32, inlet: &str) -> Option<&'a ba_scene_graph::shader::Link> {
    graph.links.iter().find(|l| l.dst == id && l.inlet == inlet)
}

fn constant<'a>(graph: &'a MaterialGraph, id: u32, input: &str) -> Result<Option<&'a Value>> {
    if let Some(source) = link(graph, id, input) {
        let node = &graph.nodes[&source.src];
        return match node.ty {
            "value" => Ok(node.params.get("value")),
            "color" => Ok(node.params.get("value")),
            _ => bail!("unsupported EEVEE node {} connected to {input}", node.ty),
        };
    }
    Ok(graph.nodes.get(&id).and_then(|node| node.params.get(input)))
}

fn scalar(graph: &MaterialGraph, id: u32, input: &str, fallback: f32) -> Result<f32> {
    Ok(match constant(graph, id, input)? {
        Some(Value::F32(value)) => *value,
        Some(Value::F3(value)) => Vec3::from_array(*value).dot(Vec3::new(0.2126, 0.7152, 0.0722)),
        _ => fallback,
    })
}

fn color(graph: &MaterialGraph, id: u32, input: &str, fallback: Vec3) -> Result<Vec3> {
    Ok(match constant(graph, id, input)? {
        Some(Value::F32(value)) => Vec3::splat(*value),
        Some(Value::F3(value)) => Vec3::from_array(*value),
        _ => fallback,
    })
}

pub(super) fn surface(graph: &MaterialGraph) -> Result<Material> {
    let Some(root) = link(graph, 0, "surface") else { return Ok(Material::EMPTY); };
    closure(graph, root.src, &mut BTreeSet::new())
}

fn closure(graph: &MaterialGraph, id: u32, active: &mut BTreeSet<u32>) -> Result<Material> {
    ensure!(active.insert(id), "cyclic EEVEE closure graph");
    let node = &graph.nodes[&id];
    let scalar = |field, default| scalar(graph, id, field, default);
    let color = |field, default| color(graph, id, field, default);
    let material = match node.ty {
        "diffuse_bsdf" => Material { diffuse: color("color", Vec3::splat(0.8))?.extend(1.).to_array(), ..Material::EMPTY },
        "emission" => Material { diffuse: [0., 0., 0., 1.], emission: (color("color", Vec3::ONE)? * scalar("strength", 1.)?).extend(0.).to_array(), ..Material::EMPTY },
        "transparent_bsdf" | "holdout" => Material::EMPTY,
        "mix_closure" | "add_closure" => {
            let (a, b) = if node.ty == "mix_closure" {
                let fac = scalar("fac", 0.5)?.clamp(0., 1.);
                (1. - fac, fac)
            } else { (1., 1.) };
            let mut input = |name, weight| {
                if weight == 0. { return Ok(Material::EMPTY); }
                link(graph, id, name).map_or(Ok(Material::EMPTY), |l| closure(graph, l.src, active))
            };
            let left = input("closure1", a)?;
            left.combine(input("closure2", b)?, a, b)
        }
        _ => bail!("unsupported EEVEE closure {}", node.ty),
    };
    active.remove(&id);
    Ok(material)
}
