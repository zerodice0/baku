//! Eevee volume light-probe baking and Blender grid cache persistence.
use super::{Handle, Key, NativeEngine, Result, ShimError, rays::SceneSurfaceHit, render::ProbeEvaluator};
use glam::{Mat4, Vec3};
use rustc_hash::{FxHashMap, FxHashSet};
use std::f32::consts::PI;

mod surfels;

struct Lamp {
    kind: i64,
    center: Vec3,
    axis: Vec3,
    intensity: Vec3,
    cutoff: f32,
    inner: f32,
    radius: f32,
}

fn clamp(radiance: Vec3, limit: f32) -> Vec3 {
    let peak = radiance.max_element();
    if limit > 0.0 && peak > limit { radiance * (limit / peak) } else { radiance }
}

fn basis(v: Vec3) -> [f32; 4] {
    [0.2820948, -0.48860252 * v.y, 0.48860252 * v.z, -0.48860252 * v.x]
}

fn halton(mut index: usize, base: usize) -> f32 {
    let reciprocal = 1.0 / base as f64;
    let mut factor = reciprocal;
    let mut value = 0.0;
    while index != 0 {
        value += (index % base) as f64 * factor;
        factor *= reciprocal;
        index /= base;
    }
    value as f32
}

struct Capture<'a> {
    engine: &'a NativeEngine,
    view: Handle,
    allowed: &'a FxHashSet<Handle>,
    lamps: &'a [Lamp],
}

impl Capture<'_> {
    fn ray(&self, o: Vec3, d: Vec3, distance: f32) -> Result<Option<SceneSurfaceHit>> {
        self.engine.scene_ray_cast_layer_filtered(self.view, o.to_array(), d.to_array(), distance, |h| self.allowed.contains(&h))
    }

    fn direct_light(&self, position: Vec3, normal: Vec3, diffuse: Vec3, epsilon: f32) -> Result<Vec3> {
        let point = position + normal * epsilon;
        let mut result = Vec3::ZERO;
        for lamp in self.lamps {
            let (direction, distance, mut power) = if lamp.kind == 1 {
                (-lamp.axis, f32::MAX, lamp.intensity)
            } else {
                let delta = lamp.center - point;
                let length = delta.length();
                if length <= epsilon { continue; }
                let direction = delta / length;
                let inverse_square = (length * length + lamp.radius * lamp.radius).recip();
                (direction, length - epsilon, lamp.intensity * inverse_square * (0.25 / PI))
            };
            let cosine = normal.dot(direction);
            if cosine <= 0.0 { continue; }
            if lamp.kind == 2 {
                let alignment = -lamp.axis.dot(direction);
                let falloff = ((alignment - lamp.cutoff) / (lamp.inner - lamp.cutoff).max(1e-7)).clamp(0.0, 1.0);
                power *= falloff * falloff * (3.0 - 2.0 * falloff);
            } else if lamp.kind == 4 {
                power *= 4.0 * (-lamp.axis.dot(direction)).max(0.0);
            }
            if power != Vec3::ZERO && self.ray(point, direction, distance)?.is_none() {
                result += diffuse * power * (cosine / PI);
            }
        }
        Ok(result)
    }
}

struct Grid {
    size: [usize; 3],
    irradiance: [Vec<f32>; 4],
    visibility: [Vec<f32>; 4],
    validity: Vec<u8>,
}

impl NativeEngine {
    pub fn object_lightprobe_bake(
        &mut self, _scene: Handle, view: Handle, objects: &[Handle], memory_budget: u64, cancelled: impl Fn() -> bool,
    ) -> Result<()> {
        if objects.is_empty() { return Ok(()); }
        let (snapshot, sidecar) = self.preview_snapshot_and_sidecar();
        let mut evaluator = ProbeEvaluator::new(&snapshot)?;
        let material_sides = sidecar.material_ids().into_iter().filter_map(|(name, id)| {
            let h = self.find(super::Kind::Material, &name).ok()?;
            Some((id, self.value(h).ok()?.int("blend_flag") & (1 << 4) != 0))
        }).collect::<FxHashMap<_, _>>();
        let mut allowed = FxHashSet::default();
        let mut excluded = FxHashSet::default();
        let mut lamps = Vec::new();
        for base in self.value(view)?.list("object_bases") {
            let Some(record) = base.follow("object") else { continue; };
            let object = self.handle(Key::id(record.old()))?;
            let record = self.evaluated_value(object)?;
            if record.int("visibility_flag") & ((1 << 2) | (1 << 11)) != 0 {
                excluded.insert(self.object_entity_key(object.old()));
                continue;
            }
            allowed.insert(object);
            if record.int("type") != 10 { continue; }
            let Some(light) = record.follow("data") else { continue; };
            let kind = light.int("type");
            let matrix = Mat4::from_cols_array(&self.object_world_matrix(object)?);
            let half_angle = 0.5 * light.float("spotsize");
            let intensity = Vec3::new(light.float("r"), light.float("g"), light.float("b"))
                * light.float("energy") * light.float("exposure").exp2();
            lamps.push(Lamp { kind, center: matrix.w_axis.truncate(), axis: -matrix.z_axis.truncate().normalize_or_zero(),
                intensity, cutoff: half_angle.cos(), inner: (half_angle * (1.0 - light.float("spotblend"))).cos(), radius: light.float("radius") });
        }
        self.transaction(|e| {
            for &object in objects {
                if cancelled() { return Err(ShimError::invalid("Light probe bake cancelled")); }
                e.writable(object)?;
                let record = e.evaluated_value(object)?;
                let probe = record.follow("data").filter(|p| p.ty() == "LightProbe" && p.int("type") == 2)
                    .ok_or_else(|| ShimError::value("expected a volume light probe"))?;
                let size = ["grid_resolution_x", "grid_resolution_y", "grid_resolution_z"].map(|k| probe.int(k).max(1) as usize);
                let matrix = Mat4::from_cols_array(&e.object_world_matrix(object)?);
                let scale = Vec3::new(matrix.x_axis.truncate().length(), matrix.y_axis.truncate().length(), matrix.z_axis.truncate().length());
                let span = (scale / Vec3::new(size[0] as f32, size[1] as f32, size[2] as f32)).min_element();
                let settings = surfels::Settings { size, matrix, samples: probe.int("grid_bake_samples").max(1) as usize,
                    flags: probe.int("grid_flag"), direct_limit: probe.float("grid_clamp_direct"), indirect_limit: probe.float("grid_clamp_indirect"),
                    density: probe.int("grid_surfel_density").max(1) as f32, clip: probe.float("clipend"),
                    bias: probe.float("grid_surface_bias") * span, escape: probe.float("grid_escape_bias") * span,
                    epsilon: 1e-5 * scale.max_element().max(1.0),
                };
                let capture = Capture { engine: e, view, allowed: &allowed, lamps: &lamps };
                let grid = surfels::bake(&snapshot, &mut evaluator, &material_sides, &excluded, &capture, &settings, memory_budget, &cancelled)?;
                e.object_lightprobe_cache_free(&[object])?;
                e.edit(|edit| {
                    let cache = edit.add(object.old(), "LightProbeObjectCache", 1)?;
                    let Some(grid) = grid else { return edit.ptr(object.key, "lightprobe_cache", cache.old()); };
                    let frame = edit.add(object.old(), "LightProbeGridCacheFrame", 1)?;
                    edit.int(cache, "cache_type", 1)?;
                    edit.ptr(cache, "grid_static_cache", frame.old())?;
                    let header = edit.file.header();
                    for (dst, n) in edit.field(frame, "size")?.chunks_exact_mut(4).zip(grid.size) {
                        dst.copy_from_slice(&match header.endian {
                            ba_blend::Endian::Little => (n as i32).to_le_bytes(),
                            ba_blend::Endian::Big => (n as i32).to_be_bytes(),
                        });
                    }
                    for ((label, rgb), visibility) in ["L0", "L1_a", "L1_b", "L1_c"].into_iter().zip(grid.irradiance).zip(grid.visibility) {
                        let mut write = |data: Vec<f32>| -> Result<Key> {
                            let key = edit.raw_zeroed(object.old(), data.len() * 4)?;
                            for (dst, value) in edit.bytes_mut(key)?.chunks_exact_mut(4).zip(data) {
                                dst.copy_from_slice(&match header.endian { ba_blend::Endian::Little => value.to_le_bytes(), ba_blend::Endian::Big => value.to_be_bytes() });
                            }
                            Ok(key)
                        };
                        let rgb = write(rgb)?;
                        let visibility = write(visibility)?;
                        edit.ptr(frame, &format!("irradiance.{label}"), rgb.old())?;
                        edit.ptr(frame, &format!("visibility.{label}"), visibility.old())?;
                    }
                    let validity = edit.raw(object.old(), &grid.validity)?;
                    edit.ptr(frame, "connectivity.validity", validity.old())?;
                    edit.ptr(object.key, "lightprobe_cache", cache.old())
                })?;
            }
            Ok(())
        })
    }
}
