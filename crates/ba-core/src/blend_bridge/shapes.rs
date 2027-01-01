//! Standalone shape-key evaluation at a saved frame.

use anyhow::{Context, Result, ensure};
use ba_anim::{action, binding, shape};
use ba_blend::{Blend, mesh::Mesh};

/// Cached shape-key metadata and precomputed delta streams for one mesh
/// across an authored revision, avoiding per-frame `.blend` key-block decoding
/// and delta recomputation.
pub(super) struct PreparedShapes {
    pub key_old: u64,
    pub keys: ba_blend::shape::ShapeKeys,
    pub shapes: shape::Shapes,
    pub vertex_count: usize,
}

impl PreparedShapes {
    pub(super) fn build(blend: &Blend<'_>, mesh: &Mesh) -> Result<Option<Self>> {
        let Some(keys) = mesh_keys(blend, mesh)? else { return Ok(None) };
        let key_old = keys.old;
        let shapes = shape::prepare(&keys, mesh)?;
        Ok(Some(Self {
            key_old,
            keys,
            shapes,
            vertex_count: mesh.positions.len(),
        }))
    }

    pub(super) fn positions_for_polygon(
        &self, blend: &Blend<'_>, locked: Option<usize>, mesh: &Mesh, frame: f32,
        channels: &ba_blend::shape::ShapeKeys, warnings: &mut Vec<String>,
    ) -> Result<Vec<[f32; 3]>> {
        if let Some(positions) = locked.and_then(|i| locked_positions(&self.keys, i, mesh)) {
            return Ok(positions.into_owned());
        }
        ensure!(frame.is_finite(), "invalid shape key animation frame");
        let key = blend.get(self.key_old).filter(|value| value.ty() == "Key")
            .context("missing shape key owner")?;
        let coefficients = coefficients(blend, key, channels, frame, warnings)?;
        let blended = shape::blend(&self.shapes, &coefficients)?;
        ensure!(blended.len() == mesh.positions.len(), "shape key result vertex count mismatch");
        Ok(blended.into_iter().map(|position| position.to_array()).collect())
    }

    pub(super) fn evaluate(
        &self,
        blend: &Blend<'_>,
        frame: f32,
        cached_actions: Option<(&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks)>,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<[f32; 3]>> {
        ensure!(frame.is_finite(), "invalid shape key animation frame");
        let key = blend
            .get(self.key_old)
            .filter(|v| v.ty() == "Key")
            .context("missing shape key owner")?;
        let coefficients = coefficients_with_actions(blend, key, &self.keys, frame, warnings, cached_actions)?;
        ensure!(
            coefficients.len() == self.shapes.deltas.len(),
            "shape key coefficient count mismatch"
        );
        // Filter to non-zero active delta streams while preserving exact
        // block addition order for deterministic floating-point parity.
        let active: Vec<(f32, &[glam::Vec3])> = coefficients
            .iter()
            .zip(&self.shapes.deltas)
            .filter_map(|(&c, delta)| {
                if c == 0.0 {
                    None
                } else {
                    Some((c, delta.as_slice()))
                }
            })
            .collect();
        let n = self.shapes.basis.len();
        ensure!(n == self.vertex_count, "shape key result vertex count mismatch");
        let mut out = vec![[0.0f32; 3]; n];
        let basis = self.shapes.basis.as_slice();
        let workers = if n >= 32_768 {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .clamp(1, 16)
                .min(n / 16_384)
        } else {
            1
        };
        let eval_chunk = |start: usize, dst: &mut [[f32; 3]]| -> bool {
            let mut ok = true;
            for (i, slot) in dst.iter_mut().enumerate() {
                let v = start + i;
                let mut p = basis[v];
                for &(c, delta) in &active {
                    p += delta[v] * c;
                }
                if !p.is_finite() {
                    ok = false;
                }
                *slot = p.to_array();
            }
            ok
        };
        let all_finite = if workers <= 1 {
            eval_chunk(0, &mut out)
        } else {
            let chunk = n.div_ceil(workers);
            let active_ref = &active;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                let (first, rest) = out.split_at_mut(chunk);
                for (i, slice) in rest.chunks_mut(chunk).enumerate() {
                    let start = (i + 1) * chunk;
                    handles.push(scope.spawn(move || {
                        let mut ok = true;
                        for (j, slot) in slice.iter_mut().enumerate() {
                            let v = start + j;
                            let mut p = basis[v];
                            for &(c, delta) in active_ref {
                                p += delta[v] * c;
                            }
                            if !p.is_finite() {
                                ok = false;
                            }
                            *slot = p.to_array();
                        }
                        ok
                    }));
                }
                let mut ok = eval_chunk(0, first);
                for h in handles {
                    ok &= h.join().unwrap_or(false);
                }
                ok
            })
        };
        ensure!(all_finite, "invalid shape key result position");
        Ok(out)
    }
}

/// Relative, unmasked keys with finite blend arithmetic cannot introduce
/// deformation diagnostics on a cage with validated topology.
pub(crate) fn count_preserving(mesh: ba_blend::Value<'_>, vertices: usize) -> bool {
    let Some(key) = mesh.follow("key").filter(|key| key.ty() == "Key") else { return false; };
    let Ok(Some(keys)) = ba_blend::shape::shape_key_metadata(mesh) else { return false };
    if !keys.relative || keys.blocks.is_empty() || key.int("elemsize") != 12
        || keys.blocks.iter().enumerate().any(|(index, block)| index != keys.basis
            && (block.relative >= keys.blocks.len() || !block.vertex_group.is_empty()))
    {
        return false;
    }
    let mut bound = 0.0f32;
    let Some(bytes) = vertices.checked_mul(12) else { return false };
    for block in key.list("block") {
        if usize::try_from(block.int("totelem")) != Ok(vertices) {
            return false;
        }
        if bytes == 0 {
            continue;
        }
        let Some(data) = block.data("data").and_then(|data| data.get(..bytes)) else { return false };
        for word in data.as_chunks::<4>().0 {
            let value = f32::from_le_bytes(*word).abs();
            if !value.is_finite() {
                return false;
            }
            bound = bound.max(value);
        }
    }
    let (frame, subframe) = super::scene_frame(mesh.file());
    let frame = frame as f32 + subframe;
    if !frame.is_finite() { return false; }
    let mut warnings = Vec::new();
    let Ok(coefficients) = coefficients(mesh.file(), key, &keys, frame, &mut warnings) else { return false };
    if !warnings.is_empty() { return false; }
    let delta_bound = 2.0 * bound;
    delta_bound.is_finite() && coefficients.into_iter().try_fold(bound, |sum, coefficient| {
        let sum = sum + delta_bound * coefficient.abs();
        sum.is_finite().then_some(sum)
    }).is_some()
}

pub(super) fn mesh_keys(blend: &Blend<'_>, mesh: &Mesh) -> Result<Option<ba_blend::shape::ShapeKeys>> {
    let Some(value) = blend.get(mesh.old).filter(|v| v.ty() == "Mesh") else {
        return Ok(None);
    };
    shape::shape_keys(value).context("invalid shape key data")
}

pub(super) use ba_anim::shape::locked_positions;

pub(super) fn locked_key(blend: &Blend<'_>, object_old: u64) -> Option<usize> {
    blend.get(object_old).and_then(shape::locked_key)
}

pub(crate) fn positions_for_object(
    blend: &Blend<'_>, object_old: u64, mesh: &Mesh, frame: f32,
) -> Result<Vec<[f32; 3]>> {
    positions_for_object_in(blend, object_old, blend, mesh, frame)
}

pub(super) fn positions_for_object_in(
    owner_file: &Blend<'_>, object_old: u64, mesh_file: &Blend<'_>, mesh: &Mesh, frame: f32,
) -> Result<Vec<[f32; 3]>> {
    positions_for_key_with_warnings(
        mesh_file, locked_key(owner_file, object_old), mesh, frame, &mut Vec::new(),
    )
}

pub(super) fn positions_for_key_with_warnings(
    blend: &Blend<'_>, locked_key: Option<usize>, mesh: &Mesh, frame: f32, warnings: &mut Vec<String>,
) -> Result<Vec<[f32; 3]>> {
    let keys = mesh_keys(blend, mesh)?.context("mesh has no shape keys")?;
    if let Some(index) = locked_key
        && let Some(positions) = locked_positions(&keys, index, mesh)
    {
        return Ok(positions.into_owned());
    }
    positions_with_keys(blend, &keys, mesh, frame, warnings)
}

/// Evaluate a mesh's shape keys at `frame` and return vertex positions.
pub(super) fn positions_with_keys(
    blend: &Blend<'_>, keys: &ba_blend::shape::ShapeKeys, mesh: &Mesh, frame: f32, warnings: &mut Vec<String>,
) -> Result<Vec<[f32; 3]>> {
    ensure!(frame.is_finite(), "invalid shape key animation frame");
    let key = blend.get(keys.old).filter(|value| value.ty() == "Key")
        .context("missing shape key owner")?;
    let prepared = shape::prepare(keys, mesh)?;
    let coefficients = coefficients(blend, key, keys, frame, warnings)?;
    let blended = shape::blend(&prepared, &coefficients)?;
    ensure!(
        blended.len() == mesh.positions.len(),
        "shape key result vertex count mismatch"
    );
    ensure!(
        blended.iter().all(|position| position.is_finite()),
        "invalid shape key result position"
    );
    Ok(blended.iter().map(|position| position.to_array()).collect())
}

pub(crate) fn coefficients(
    blend: &Blend<'_>,
    key: ba_blend::Value<'_>,
    keys: &ba_blend::shape::ShapeKeys,
    frame: f32,
    warnings: &mut Vec<String>,
) -> Result<Vec<f32>> {
    coefficients_with_actions(blend, key, keys, frame, warnings, None)
}

fn coefficients_with_actions(
    blend: &Blend<'_>,
    key: ba_blend::Value<'_>,
    keys: &ba_blend::shape::ShapeKeys,
    frame: f32,
    warnings: &mut Vec<String>,
    cached_actions: Option<(&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks)>,
) -> Result<Vec<f32>> {
    let (weights, time) = values_at_frame(blend, key, keys, frame, warnings, cached_actions)?;
    shape::coefficients(keys, &weights, time)
}

pub(crate) fn values_at_frame(
    blend: &Blend<'_>,
    key: ba_blend::Value<'_>,
    keys: &ba_blend::shape::ShapeKeys,
    frame: f32,
    warnings: &mut Vec<String>,
    cached_actions: Option<(&[ba_blend::rig::Action], &ba_anim::fmodifier::Stacks)>,
) -> Result<(Vec<f32>, f32)> {
    let actions = action::ActionSampler::new(blend, cached_actions.map(|(actions, _)| actions));
    values_with_sampler(key, keys, frame, warnings, &actions)
}

fn values_with_sampler(
    key: ba_blend::Value<'_>,
    keys: &ba_blend::shape::ShapeKeys,
    frame: f32,
    warnings: &mut Vec<String>,
    actions: &action::ActionSampler<'_>,
) -> Result<(Vec<f32>, f32)> {
    let mut weights: Vec<f32> = keys.blocks.iter().map(|block| block.value).collect();
    let mut time = keys.time;
    if let Some(data) = action::anim_data(key) {
        let mut values = actions.sample(&data, frame, &action::Values::new(), Some(warnings))?;
        if key.follow("adt").is_some_and(|a| a.ptr("drivers.first") != 0)
            && let Ok(drivers) = ba_anim::driver::Drivers::read_at(key, frame)
        {
            let mut driven = values.clone();
            if drivers.evaluate(frame, &mut driven).is_ok() {
                values = driven;
            }
        }
        binding::apply_shapes(&values, keys, &mut weights, &mut time)?;
    }
    Ok((weights, time))
}

/// Sample a modifier-free mesh at many frames, preparing shape deltas and
/// action tables once and blending only when the coefficients change.
pub(super) fn positions_batch_for_object(
    blend: &Blend<'_>, object_old: u64, mesh: &Mesh, frames: &[f32],
) -> Result<Vec<Vec<[f32; 3]>>> {
    if frames.is_empty() { return Ok(Vec::new()); }
    let keys = mesh_keys(blend, mesh)?.context("mesh has no shape keys")?;
    if let Some(positions) = locked_key(blend, object_old).and_then(|index| locked_positions(&keys, index, mesh)) {
        return Ok(vec![positions.into_owned(); frames.len()]);
    }
    let key = blend.get(keys.old).filter(|value| value.ty() == "Key").context("missing shape key owner")?;
    let prepared = shape::prepare(&keys, mesh)?;
    let actions = action::ActionSampler::new(blend, None);
    let mut out: Vec<Vec<[f32; 3]>> = Vec::with_capacity(frames.len());
    let mut previous = None;
    let mut warnings = Vec::new();
    for &frame in frames {
        ensure!(frame.is_finite(), "invalid shape key animation frame");
        warnings.clear();
        let (weights, time) = values_with_sampler(key, &keys, frame, &mut warnings, &actions)?;
        let coefficients = shape::coefficients(&keys, &weights, time)?;
        if let Some(positions) = out.last().filter(|_| previous.as_ref() == Some(&coefficients)) {
            out.push(positions.clone());
            continue;
        }
        let blended = shape::blend(&prepared, &coefficients)?;
        ensure!(blended.len() == mesh.positions.len(), "shape key result vertex count mismatch");
        ensure!(blended.iter().all(|position| position.is_finite()), "invalid shape key result position");
        out.push(blended.into_iter().map(|position| position.to_array()).collect());
        previous = Some(coefficients);
    }
    Ok(out)
}
