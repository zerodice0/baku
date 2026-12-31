use super::{Armature, qconj, qmul, qrot, quat_from_mat, validate_bones};
use crate::{Buf, Engine, Mat4, Mesh, Program, Result, Vec3, Vec4, anyhow, check_size, ensure};
use ba_anim::armature::ArmatureMask;
use ba_scene_graph::MeshArray;
use rayon::prelude::*;
use std::ops::Range;

const DEFORM_WGSL: &str = include_str!("deform.wgsl");

struct CpuBinding {
    basis: Buf<Vec4>,
    deltas: Vec<Vec4>,
    offsets: Vec<u32>,
    weights: Vec<(u32, f32)>,
    totals: Vec<f32>,
    mask: Vec<f32>,
}

struct CpuProgram {
    mesh: Mesh,
    binding: CpuBinding,
    inverse_offsets: Vec<u32>,
    inverse_vertices: Vec<u32>,
    palette: Vec<Mat4>,
    coefficients: Vec<f32>,
    spaces: Option<(Mat4, Mat4)>,
    candidates: Vec<u32>,
    changed: Vec<Range<usize>>,
    normals: Option<crate::mesh::CpuNormalRows>,
}

struct GpuProgram {
    bones: Buf<Mat4>,
    coefficients: Buf<f32>,
    program: Program<Mesh>,
}

enum Backend {
    Cpu(Box<CpuProgram>),
    Gpu(Box<GpuProgram>),
}

/// Reusable fused shape-key and armature deformation plan.
///
/// The plan owns its resident basis, shape deltas, skin weights, intermediate
/// positions and output mesh buffers. Each call to [`DeformProgram::run`]
/// refreshes only the small bone and shape-coefficient buffers and submits the
/// recorded graph in one batch, with no host readback.
pub struct DeformProgram {
    backend: Backend,
    output: Option<Mesh>,
    xyz: Option<MeshArray<[f32; 3]>>,
    packed: Vec<Mat4>,
    unpacked: Vec<Mat4>,
    rest: Vec<(Mat4, Mat4)>,
    vertex_count: usize,
    bone_count: usize,
    required_bones: usize,
    shape_count: usize,
    dual_quaternion: bool,
}

fn deform_shader(
    vertex_count: usize,
    shape_count: usize,
    stride: usize,
    dual_quaternion: bool,
) -> String {
    DEFORM_WGSL
        .replace("__VERTEX_COUNT__", &vertex_count.to_string())
        .replace("__SHAPE_COUNT__", &shape_count.to_string())
        .replace("__STRIDE__", &stride.to_string())
        .replace(
            "__USE_DQS__",
            if dual_quaternion { "true" } else { "false" },
        )
}

impl Armature {
    /// Prepare a resident shape-key + LBS/DQS deformation program.
    ///
    /// `mesh` supplies the basis geometry and topology. `deltas[k][i]` is the
    /// offset added to vertex `i` by shape key `k`, scaled by `coefficients[k]`
    /// on every [`DeformProgram::run`]. The armature's weights select LBS or
    /// dual-quaternion skinning; its bone count sets the palette size. Normals
    /// are recomputed from the deformed topology without downloading positions.
    pub fn prepare_deform(
        &self,
        e: &Engine,
        mesh: &Mesh,
        deltas: &[Vec<Vec3>],
    ) -> Result<DeformProgram> {
        self.prepare_deform_masked(e, mesh, deltas, None)
    }

    pub(crate) fn prepare_deform_masked(
        &self,
        e: &Engine,
        mesh: &Mesh,
        deltas: &[Vec<Vec3>],
        mask: Option<&ArmatureMask>,
    ) -> Result<DeformProgram> {
        ensure!(!e.is_recording(), "cannot nest prepared deformation graphs");
        mesh.validate()?;
        let vertex_count = mesh.vertex_count();
        check_size(vertex_count)?;
        let shape_count = deltas.len();
        ensure!(
            shape_count <= u32::MAX as usize,
            "armature: too many shape keys"
        );
        let total = vertex_count
            .checked_mul(shape_count)
            .ok_or_else(|| anyhow!("armature: shape key buffer size overflow"))?;
        ensure!(
            total <= u32::MAX as usize,
            "armature: shape key data exceeds GPU index range"
        );
        check_size(shape_count)?;
        check_size(total)?;
        validate_palette(&self.bones, 0)?;
        let mut flat_deltas = Vec::with_capacity(total);
        for (key, delta) in deltas.iter().enumerate() {
            ensure!(
                delta.len() == vertex_count,
                "armature: shape key {key} has {} deltas, expected {vertex_count}",
                delta.len()
            );
            for (vertex, delta) in delta.iter().enumerate() {
                ensure!(
                    delta.is_finite(),
                    "armature: shape key {key} delta at vertex {vertex} is not finite"
                );
                flat_deltas.push(Vec4::new(delta.x, delta.y, delta.z, 0.0));
            }
        }

        let mesh = mesh.resident(e)?;
        let mask = if let Some(mask) = mask {
            ensure!(
                mask.weights.len() == vertex_count && mask.weights.iter().all(|v| v.is_finite()),
                "invalid armature mask"
            );
            (0..vertex_count)
                .map(|i| mask.influence(i))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let bone_count = self.bones.len();
        let (backend, required_bones) = if e.is_gpu() {
            let weights = self.prepare_weights(e, vertex_count)?;
            let required_bones = weights.required_bones;
            // Use the otherwise unused W of a synthetic final delta for
            // the mask. Keep the fused kernel within eight storage buffers
            // and retain the unmasked program's original allocation size.
            let masked = !mask.is_empty();
            if masked {
                check_size(
                    total
                        .checked_add(vertex_count)
                        .ok_or_else(|| anyhow!("mask buffer overflow"))?,
                )?;
                flat_deltas.extend(mask.iter().map(|&w| Vec4::new(0., 0., 0., w)));
            }
            let deltas_buf = e.upload::<Vec4>(&flat_deltas)?;
            let coefficients = e.upload::<f32>(&vec![0.0f32; shape_count])?;
            let bones = e.alloc::<Mat4>(bone_count + if self.dual_quaternion { 2 } else { 0 })?;
            let shader = deform_shader(
                vertex_count,
                shape_count,
                weights.stride,
                self.dual_quaternion,
            );
            let shader = shader.replace("__MASKED__", if masked { "true" } else { "false" });
            let program = e.prepare(|recorder| {
                let out_positions = recorder.alloc::<Vec4>(vertex_count)?;
                let bindings: [&dyn crate::Binding; 8] = [
                    &mesh.positions,
                    &deltas_buf,
                    &coefficients,
                    &bones,
                    &weights.indices,
                    &weights.weights,
                    &weights.counts,
                    &out_positions,
                ];
                recorder.dispatch("armature_deform", &shader, vertex_count, &bindings)?;
                mesh.with_positions(recorder, out_positions)
            })?;
            (Backend::Gpu(Box::new(GpuProgram {
                bones,
                coefficients,
                program,
            })), required_bones)
        } else {
            let program = CpuProgram::new(self, mesh, flat_deltas, mask)?;
            let required_bones = program.binding.weights.iter().map(|&(i, _)| i as usize + 1).max().unwrap_or(0);
            (Backend::Cpu(Box::new(program)), required_bones)
        };

        Ok(DeformProgram {
            backend,
            output: None,
            xyz: None,
            packed: Vec::new(),
            unpacked: Vec::new(),
            rest: Vec::new(),
            vertex_count,
            bone_count,
            required_bones,
            shape_count,
            dual_quaternion: self.dual_quaternion,
        })
    }
}

fn validate_palette(bones: &[Mat4], required: usize) -> Result<()> {
    validate_bones(bones, required)?;
    for m in bones {
        ensure!(
            (m.row(3) - Vec4::W).abs().max_element() <= 1e-5,
            "armature requires affine transforms"
        );
    }
    Ok(())
}

// A DQ palette carries the canonical real quaternion in the unused fourth
// row of each affine matrix. Compute this once per bone, identically on both
// backends. The last two entries map points to/from the armature.
fn pack(packed: &mut Vec<Mat4>, previous: &mut Vec<Mat4>, bones: &[Mat4], rest: &[(Mat4, Mat4)], pre: Mat4, post: Mat4) {
    let first = previous.len() != bones.len() || packed.len() != bones.len() + 2;
    previous.resize(bones.len(), Mat4::IDENTITY);
    packed.resize(bones.len() + 2, Mat4::IDENTITY);
    for (i, &m) in bones.iter().enumerate() {
        if !first && m == previous[i] { continue; }
        previous[i] = m;
        let (base, inverse) = rest
            .get(i)
            .copied()
            .unwrap_or((Mat4::IDENTITY, Mat4::IDENTITY));
        // Blender splits scale in the posed bone's basis, preserving the
        // longitudinal axis. Orthonormalizing the deform matrix itself would
        // rotate a sheared joint around the wrong axis.
        let posed = m * base;
        let y = posed.y_axis.truncate().normalize_or_zero();
        let z = posed.x_axis.truncate().cross(y).normalize_or_zero();
        let x = y.cross(z);
        let rigid = Mat4::from_cols(x.extend(0.), y.extend(0.), z.extend(0.), Vec4::W) * inverse;
        let mut q = quat_from_mat(&rigid);
        if q.w < 0.0 {
            q = -q;
        }
        let mut b = m;
        b.x_axis.w = q.x;
        b.y_axis.w = q.y;
        b.z_axis.w = q.z;
        b.w_axis.w = q.w;
        packed[i] = b;
    }
    packed[bones.len()] = pre;
    packed[bones.len() + 1] = post;
}
impl DeformProgram {
    /// Bind the rest matrices dual-quaternion skinning blends against.
    pub fn bind_rest(&mut self, rest: impl Iterator<Item = Mat4>) {
        if self.dual_quaternion {
            self.rest = rest.map(|m| (m, m.inverse())).collect();
            self.unpacked.clear();
            if let Backend::Cpu(program) = &mut self.backend {
                program.palette.clear();
                self.output = None;
                self.xyz = None;
            }
        }
    }

    /// Changed position rows of the last CPU sample. GPU dispatch changes the whole surface.
    pub fn changed_positions(&self) -> Option<&[Range<usize>]> {
        match &self.backend {
            Backend::Cpu(program) => Some(&program.changed),
            Backend::Gpu(_) => None,
        }
    }

    /// Deform the resident mesh with the current bone palette and shape-key
    /// coefficients. Repeated calls reuse every buffer and the recorded graph.
    /// The returned mesh borrows this plan. GPU buffer handles (including
    /// clones) alias its output and will be overwritten by the next sample.
    pub fn run(&mut self, e: &Engine, bones: &[Mat4], coefficients: &[f32]) -> Result<&Mesh> {
        self.run_in_space(e, bones, coefficients, Mat4::IDENTITY, Mat4::IDENTITY)
    }
    /// As `run`, with the mesh-to-armature and armature-to-mesh transforms
    /// dual-quaternion skinning needs.
    pub fn run_in_space(
        &mut self,
        e: &Engine,
        bones: &[Mat4],
        coefficients: &[f32],
        pre: Mat4,
        post: Mat4,
    ) -> Result<&Mesh> {
        self.validate_sample(e, bones, coefficients, pre, post)?;
        let bones = if self.dual_quaternion {
            pack(&mut self.packed, &mut self.unpacked, bones, &self.rest, pre, post);
            &self.packed[..]
        } else if matches!(self.backend, Backend::Gpu(_)) {
            self.packed.clear();
            self.packed.extend(bones.iter().map(|&m| post * m * pre));
            &self.packed[..]
        } else {
            bones
        };
        self.xyz = None;
        match &mut self.backend {
            Backend::Cpu(program) => {
                ensure!(
                    !e.is_gpu(),
                    "armature: deform program was prepared for the CPU backend"
                );
                let spaces = (!self.dual_quaternion).then_some((pre, post));
                program.run(&mut self.output, bones, coefficients, spaces)?;
                Ok(self.output.as_ref().expect("CPU program supplies an output"))
            }
            Backend::Gpu(program) => {
                ensure!(
                    e.is_gpu(),
                    "armature: deform program was prepared for the GPU backend"
                );
                if self.vertex_count == 0 {
                    return Ok(program.program.output());
                }
                e.update(&program.bones, bones)?;
                e.update(&program.coefficients, coefficients)?;
                program.program.run()
            }
        }
    }

    pub(crate) fn run_positions_in_space(
        &mut self, e: &Engine, bones: &[Mat4], coefficients: &[f32], pre: Mat4, post: Mat4,
    ) -> Result<&MeshArray<[f32; 3]>> {
        self.validate_sample(e, bones, coefficients, pre, post)?;
        let Backend::Cpu(program) = &mut self.backend else {
            anyhow::bail!("position-only rig requires CPU");
        };
        let (bones, spaces) = if self.dual_quaternion {
            pack(&mut self.packed, &mut self.unpacked, bones, &self.rest, pre, post);
            (&self.packed[..], None)
        } else {
            (bones, Some((pre, post)))
        };
        self.output = None;
        let (_, positions) = program.sample_rows(
            self.xyz.as_mut(), bones, coefficients, spaces, |rows| Ok(&mut rows[..]),
            |p| p.to_array().map(|v| if v == 0. { 0. } else { v }),
        )?;
        if let Some(positions) = positions {
            self.xyz = Some(positions.into());
        }
        Ok(self.xyz.as_ref().expect("CPU program supplies positions"))
    }

    fn validate_sample(
        &self, e: &Engine, bones: &[Mat4], coefficients: &[f32], pre: Mat4, post: Mat4,
    ) -> Result<()> {
        ensure!(!e.is_recording(), "cannot submit deformation during graph recording");
        ensure!(
            bones.len() == self.bone_count,
            "armature: deform program expects {} bone matrices, got {}",
            self.bone_count, bones.len()
        );
        validate_palette(bones, self.required_bones)?;
        ensure!(pre.is_finite() && post.is_finite(), "nonfinite armature space");
        ensure!(
            coefficients.len() == self.shape_count,
            "armature: deform program expects {} shape coefficients, got {}",
            self.shape_count, coefficients.len()
        );
        for (i, &coefficient) in coefficients.iter().enumerate() {
            ensure!(coefficient.is_finite(), "armature: shape coefficient {i} is not finite");
        }
        Ok(())
    }
}

// `math::transform_point`: the columns are added in order, then the origin.
fn transform_point(m: &Mat4, p: Vec3) -> Vec3 {
    let linear = Vec3::ZERO + p.x * m.x_axis.truncate() + p.y * m.y_axis.truncate();
    linear + p.z * m.z_axis.truncate() + m.w_axis.truncate()
}

impl CpuProgram {
    fn new(armature: &Armature, mesh: Mesh, deltas: Vec<Vec4>, mask: Vec<f32>) -> Result<Self> {
        let n = mesh.vertex_count();
        let bones = armature.bones.len();
        ensure!(armature.weights.len() == n, "armature weight count differs from vertex count");
        let mut offsets = Vec::with_capacity(n + 1);
        let mut weights = Vec::with_capacity(armature.weights.entry_count());
        let mut totals = if armature.dual_quaternion { Vec::new() } else { Vec::with_capacity(n) };
        let mut inverse_offsets = vec![0u32; bones + 1];
        offsets.push(0);
        for (vertex, row) in armature.weights.iter().enumerate() {
            let mut total = 0.0;
            for &(bone, weight) in row {
                ensure!((bone as usize) < bones && weight.is_finite() && weight >= 0.,
                    "invalid armature influence at vertex {vertex}");
                total += weight;
            }
            ensure!(total.is_finite(), "armature: weight sum overflow");
            if total > 1e-4 && mask.get(vertex) != Some(&0.) {
                for &(bone, weight) in row.iter().filter(|(_, w)| *w > 0.) {
                    let weight = if armature.dual_quaternion { weight * total.recip() } else { weight };
                    weights.push((bone, weight));
                    inverse_offsets[bone as usize + 1] += 1;
                }
            }
            offsets.push(u32::try_from(weights.len()).map_err(|_| anyhow!("too many armature influences"))?);
            if !armature.dual_quaternion { totals.push(total); }
        }
        for i in 1..inverse_offsets.len() {
            inverse_offsets[i] += inverse_offsets[i - 1];
        }
        let mut inverse_vertices = vec![0; weights.len()];
        let mut cursors = inverse_offsets[..bones].to_vec();
        for (v, bounds) in offsets.windows(2).enumerate() {
            for &(bone, _) in &weights[bounds[0] as usize..bounds[1] as usize] {
                let cursor = &mut cursors[bone as usize];
                inverse_vertices[*cursor as usize] = v as u32;
                *cursor += 1;
            }
        }
        let normals = (!mesh.normals.is_empty()).then(|| crate::mesh::CpuNormalRows::new(&mesh.topology, n));
        let binding = CpuBinding { basis: mesh.positions.clone(), deltas, offsets, weights, totals, mask };
        Ok(Self {
            mesh, binding, inverse_offsets, inverse_vertices, normals, palette: Vec::new(),
            coefficients: Vec::new(), spaces: None, candidates: Vec::new(), changed: Vec::new(),
        })
    }

    fn run(
        &mut self, output: &mut Option<Mesh>, bones: &[Mat4], coefficients: &[f32], spaces: Option<(Mat4, Mat4)>,
    ) -> Result<()> {
        let (full, positions) = self.sample_rows(
            output.as_mut(), bones, coefficients, spaces,
            |mesh| mesh.positions.cpu_make_mut(), |p| p.extend(1.),
        )?;
        let initial = positions.is_some();
        if let Some(positions) = positions {
            let mut mesh = self.mesh.clone();
            mesh.positions = Buf::from_cpu(positions);
            *output = Some(mesh);
        }
        if let Some(normals) = &mut self.normals && (initial || !self.changed.is_empty()) {
            let mesh = output.as_mut().expect("initial sample available");
            let positions = mesh.positions.cpu()?;
            if full {
                mesh.normals = Buf::from_cpu(normals.full(&mesh.topology, positions));
            } else {
                normals.update(&mesh.topology, positions, &self.changed, mesh.normals.cpu_make_mut()?);
            }
        }
        Ok(())
    }

    fn sample_rows<T: Copy + PartialEq + Send, S>(
        &mut self,
        output: Option<&mut S>,
        bones: &[Mat4],
        coefficients: &[f32],
        spaces: Option<(Mat4, Mat4)>,
        mutable_rows: fn(&mut S) -> Result<&mut [T]>,
        encode: fn(Vec3) -> T,
    ) -> Result<(bool, Option<Vec<T>>)> {
        let basis = self.binding.basis.cpu()?;
        let full = output.is_none() || self.spaces != spaces || self.coefficients.as_slice() != coefficients
            || self.palette.len() != bones.len()
            || (spaces.is_none() && !self.palette.ends_with(&bones[bones.len()-2..]));
        self.changed.clear();
        let binding = &self.binding;
        let skin = |i| encode(binding.position(basis, i, bones, coefficients, spaces));
        let initial = if let Some(output) = output {
            self.candidates.clear();
            if !full {
                for (i, (matrix, old)) in bones.iter().zip(&self.palette).take(self.inverse_offsets.len()-1).enumerate() {
                    if matrix != old {
                        let a = self.inverse_offsets[i] as usize;
                        let b = self.inverse_offsets[i+1] as usize;
                        self.candidates.extend_from_slice(&self.inverse_vertices[a..b]);
                    }
                }
                self.candidates.sort_unstable();
                self.candidates.dedup();
            }
            if full || !self.candidates.is_empty() {
                let positions = mutable_rows(output)?;
                let changed = &mut self.changed;
                let mut update = |i: usize| {
                    let value = skin(i);
                    if value != positions[i] {
                        positions[i] = value;
                        if let Some(range) = changed.last_mut().filter(|range| range.end == i) {
                            range.end += 1;
                        } else {
                            changed.push(i..i+1);
                        }
                    }
                };
                if full {
                    for i in 0..basis.len() { update(i); }
                } else {
                    for &i in &self.candidates { update(i as usize); }
                }
            }
            None
        } else {
            let rows = 0..basis.len();
            let positions = if basis.len() >= 32_768 {
                rows.into_par_iter().with_min_len(8192).map(skin).collect()
            } else {
                rows.map(skin).collect()
            };
            if !basis.is_empty() { self.changed.push(0..basis.len()); }
            Some(positions)
        };
        self.palette.clear();
        self.palette.extend_from_slice(bones);
        self.coefficients.clear();
        self.coefficients.extend_from_slice(coefficients);
        self.spaces = spaces;
        Ok((full, initial))
    }
}

impl CpuBinding {
    fn position(
        &self, basis: &[Vec4], i: usize, bones: &[Mat4], coefficients: &[f32], spaces: Option<(Mat4, Mat4)>,
    ) -> Vec3 {
            let n = basis.len();
            let mut p = basis[i].truncate();
            for (key, &coefficient) in coefficients.iter().enumerate() {
                p += self.deltas[key * n + i].truncate() * coefficient;
            }
            let rest_p = p;
            let weights = &self.weights[self.offsets[i] as usize..self.offsets[i+1] as usize];
            let armature_weight = self.mask.get(i).copied().unwrap_or(1.);
            if let Some((pre, post)) = &spaces {
                // BKE armature_deform: every vertex makes the round trip
                // through armature space, where the weighted offsets of its
                // bones are summed and divided by the summed weight.
                if armature_weight != 0.0 {
                    let co = transform_point(pre, p);
                    let mut delta = Vec3::ZERO;
                    for &(bone, weight) in weights {
                        delta += weight * (transform_point(&bones[bone as usize], co) - co);
                    }
                    let co = if !weights.is_empty() {
                        co + delta * (armature_weight / self.totals[i])
                    } else {
                        co
                    };
                    p = transform_point(post, co);
                }
            } else if !weights.is_empty() && armature_weight != 0.0 {
                let mut lbs_p = Vec3::ZERO;
                let mut dq_real = Vec4::ZERO;
                let mut dq_dual = Vec4::ZERO;
                p = bones[bones.len() - 2].transform_point3(p);

                for &(bi, weight) in weights {
                    let bone = bones[bi as usize];
                    let transformed = bone * Vec4::new(p.x, p.y, p.z, 1.0);
                    lbs_p += transformed.truncate() * weight;

                    let q = bone.row(3);
                    // At this pivot, scale/shear is exactly a translation
                    // from the rigidly rotated point to the affine point.
                    let t = transformed.truncate() - qrot(q, p);
                    let d = qmul((0.5 * t).extend(0.0), q);
                    let signed = if dq_real.dot(q) < 0.0 {
                        -weight
                    } else {
                        weight
                    };
                    dq_real += signed * q;
                    dq_dual += signed * d;
                }

                let real_len2 = dq_real.length_squared();
                if real_len2 > 1e-12 {
                    let inv_len = real_len2.sqrt().recip();
                    let real_part = dq_real * inv_len;
                    let dual_orth = dq_dual - dq_real * (dq_real.dot(dq_dual) / real_len2);
                    let dual_part = dual_orth * inv_len;
                    let trans_q = qmul(dual_part, qconj(real_part));
                    p = qrot(real_part, p) + trans_q.truncate() * 2.0;
                } else {
                    p = lbs_p;
                }
                p = bones[bones.len() - 1].transform_point3(p);
                if armature_weight != 1. {
                    p = rest_p + (p - rest_p) * armature_weight;
                }
            }
            p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Topology;

    fn quad_mesh(e: &Engine) -> Result<Mesh> {
        let positions = [
            Vec3::new(-1.0, -1.0, 0.0),
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(-1.0, 1.0, 0.0),
        ];
        let mut topology = Topology::default();
        topology.push(&[0, 1, 2, 3]);
        Mesh::new(e, &positions, topology, &[])
    }

    fn fixture_mesh(e: &Engine) -> Result<Mesh> {
        let positions = [
            Vec3::new(-1.0, -1.0, 0.0),
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(-1.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let mut topology = Topology::default();
        topology.push(&[0, 1, 4]);
        topology.push(&[1, 2, 4]);
        topology.push(&[2, 3, 4]);
        topology.push(&[3, 0, 4]);
        topology.push(&[0, 3, 2, 1]);
        Mesh::new(e, &positions, topology, &[])
    }

    fn fixture_deltas() -> Vec<Vec<Vec3>> {
        let mut bulge = vec![Vec3::ZERO; 5];
        bulge[4] = Vec3::new(0.2, 0.0, 1.0);
        bulge[0] = Vec3::new(0.0, 0.0, 0.1);
        let mut twist = vec![Vec3::ZERO; 5];
        twist[1] = Vec3::new(0.0, 0.1, 0.0);
        twist[2] = Vec3::new(0.0, -0.1, 0.2);
        vec![bulge, twist]
    }

    fn fixture_weights() -> Vec<Vec<(u32, f32)>> {
        vec![
            vec![(0, 1.0)],
            vec![(0, 0.6), (1, 0.4)],
            vec![(1, 1.0)],
            vec![(0, 0.3), (1, 0.7)],
            vec![(0, 0.5), (1, 0.5)],
        ]
    }

    fn assert_parity(actual_engine: &Engine, expected: &Mesh, actual: &Mesh) -> Result<()> {
        expected.validate()?;
        actual.validate()?;
        assert_eq!(expected.topology, actual.topology);
        for (want, got) in [
            (&expected.positions, &actual.positions),
            (&expected.normals, &actual.normals),
        ] {
            let want = want.cpu()?;
            let got = actual_engine.download(got)?;
            assert_eq!(want.len(), got.len());
            for (i, (a, b)) in want.iter().zip(&got).enumerate() {
                assert!(
                    (*a - *b).abs().max_element() < 1e-5,
                    "vertex {i}: {a:?} vs {b:?}"
                );
            }
        }
        assert_eq!(
            expected.materials.cpu()?,
            actual_engine.download(&actual.materials)?
        );
        assert_eq!(
            expected.smooth.cpu()?,
            actual_engine.download(&actual.smooth)?
        );
        assert_eq!(expected.uvs.len(), actual.uvs.len());
        if !expected.uvs.is_empty() {
            for (a, b) in expected
                .uvs
                .cpu()?
                .iter()
                .zip(actual_engine.download(&actual.uvs)?)
            {
                assert!((*a - b).abs().max_element() < 1e-5);
            }
        }
        Ok(())
    }

    #[test]
    fn masked_skin_blends_from_the_shaped_rest_position() -> Result<()> {
        let weights = [0., 0.25, 0.75, 1.];
        for engine in [Engine::cpu(), Engine::auto()] {
            let mesh = quad_mesh(&engine)?;
            let basis = engine.download(&mesh.positions)?;
            for invert in [false, true] {
                let mask = ArmatureMask {
                    weights: weights.to_vec(),
                    invert,
                };
                for dual_quaternion in [false, true] {
                    let skin = Armature {
                        bones: vec![Mat4::IDENTITY],
                        weights: vec![vec![(0, 1.)]; 4].into(),
                        dual_quaternion,
                    };
                    let mut program = skin.prepare_deform_masked(
                        &engine,
                        &mesh,
                        &[vec![Vec3::Z; 4]],
                        Some(&mask),
                    )?;
                    let transform =
                        Mat4::from_translation(Vec3::new(2., 1., 0.)) * Mat4::from_rotation_y(0.4);
                    let result = program.run(&engine, &[transform], &[0.75])?;
                    for (i, got) in engine.download(&result.positions)?.iter().enumerate() {
                        let shaped = basis[i].truncate() + 0.75 * Vec3::Z;
                        let influence = if invert { 1. - weights[i] } else { weights[i] };
                        let expected = shaped.lerp(transform.transform_point3(shaped), influence);
                        assert!(
                            expected.abs_diff_eq(got.truncate(), 1e-5),
                            "{i}: {got:?} vs {expected:?}"
                        );
                    }
                }
            }
        }
        Ok(())
    }
    #[test]
    fn shape_keys_and_recomputed_normals_match_geometry() -> Result<()> {
        let cpu = Engine::cpu();
        let other = Engine::auto();
        for dual_quaternion in [false, true] {
            let mut delta = vec![Vec3::ZERO; 4];
            delta[1] = Vec3::new(0.0, 0.0, 2.0);
            delta[2] = Vec3::new(0.0, 0.0, 2.0);
            let deltas = [delta];
            let armature = Armature {
                bones: vec![Mat4::IDENTITY],
                weights: vec![vec![(0, 1.0)]; 4].into(),
                dual_quaternion,
            };
            let cpu_mesh = quad_mesh(&cpu)?;
            let other_mesh = quad_mesh(&other)?;
            let mut cpu_program = armature.prepare_deform(&cpu, &cpu_mesh, &deltas)?;
            let mut other_program = armature.prepare_deform(&other, &other_mesh, &deltas)?;
            let cpu_out = cpu_program.run(&cpu, &[Mat4::IDENTITY], &[0.5])?;
            let other_out = other_program.run(&other, &[Mat4::IDENTITY], &[0.5])?;
            assert_parity(&other, cpu_out, other_out)?;

            let expected_normal = Vec3::new(-1.0, 0.0, 2.0).normalize();
            for out in [cpu_out, other_out] {
                let positions = if out.positions.buffer().is_some() && other.is_gpu() {
                    other.download(&out.positions)?
                } else {
                    out.positions.cpu()?.to_vec()
                };
                assert!(positions[1].truncate().distance(Vec3::new(1.0, -1.0, 1.0)) < 1e-5);
                assert!(positions[3].truncate().distance(Vec3::new(-1.0, 1.0, 0.0)) < 1e-5);
                let normals = if out.normals.buffer().is_some() && other.is_gpu() {
                    other.download(&out.normals)?
                } else {
                    out.normals.cpu()?.to_vec()
                };
                for normal in normals {
                    assert!(
                        normal.truncate().normalize().distance(expected_normal) < 1e-4,
                        "{:?} vs {expected_normal:?}",
                        normal.truncate()
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn fused_deform_cpu_gpu_parity_lbs_and_dqs_reuse() -> Result<()> {
        let cpu = Engine::cpu();
        let other = Engine::auto();
        let deltas = fixture_deltas();
        let weights = fixture_weights();
        let cpu_mesh = fixture_mesh(&cpu)?;
        let other_mesh = fixture_mesh(&other)?;

        let bones_a = [
            Mat4::from_translation(Vec3::new(0.3, -0.2, 0.5)) * Mat4::from_rotation_y(0.6),
            Mat4::from_translation(Vec3::new(-0.4, 0.1, -0.3)) * Mat4::from_rotation_x(-0.5),
        ];
        let bones_b = [
            Mat4::from_rotation_z(0.4) * Mat4::from_translation(Vec3::new(0.1, 0.2, 0.0)),
            Mat4::from_translation(Vec3::new(0.2, 0.0, 0.3)) * Mat4::from_rotation_y(0.8),
        ];
        let coefficients_a = [1.0, 0.35];
        let coefficients_b = [-0.25, 1.2];

        for dual_quaternion in [false, true] {
            let armature = Armature {
                bones: vec![Mat4::IDENTITY; 2],
                weights: weights.clone().into(),
                dual_quaternion,
            };
            let mut cpu_program = armature.prepare_deform(&cpu, &cpu_mesh, &deltas)?;
            let mut other_program = armature.prepare_deform(&other, &other_mesh, &deltas)?;

            let cpu_a = cpu_program.run(&cpu, &bones_a, &coefficients_a)?.clone();
            let other_a = other_program.run(&other, &bones_a, &coefficients_a)?;
            assert_parity(&other, &cpu_a, other_a)?;

            let cpu_b = cpu_program.run(&cpu, &bones_b, &coefficients_b)?;
            let other_b = other_program.run(&other, &bones_b, &coefficients_b)?;
            assert_parity(&other, cpu_b, other_b)?;

            let first = cpu_a.positions.cpu()?;
            let second = cpu_b.positions.cpu()?;
            let moved = first
                .iter()
                .zip(second)
                .map(|(a, b)| (*a - *b).truncate().length())
                .fold(0.0f32, f32::max);
            assert!(
                moved > 1e-3,
                "updated palette/coefficients did not change output"
            );
        }
        Ok(())
    }

    #[test]
    fn deform_applies_shape_keys_without_skin_influences() -> Result<()> {
        let cpu = Engine::cpu();
        let other = Engine::auto();
        let mut delta = vec![Vec3::ZERO; 4];
        delta[2] = Vec3::new(0.0, 0.0, 1.0);
        let armature = Armature {
            bones: Vec::new(),
            weights: vec![Vec::new(); 4].into(),
            dual_quaternion: false,
        };
        let cpu_mesh = quad_mesh(&cpu)?;
        let other_mesh = quad_mesh(&other)?;
        let mut cpu_program = armature.prepare_deform(&cpu, &cpu_mesh, &[delta.clone()])?;
        let mut other_program = armature.prepare_deform(&other, &other_mesh, &[delta])?;
        let cpu_out = cpu_program.run(&cpu, &[], &[1.0])?;
        let other_out = other_program.run(&other, &[], &[1.0])?;
        assert_parity(&other, cpu_out, other_out)?;
        let positions = cpu_out.positions.cpu()?;
        assert!(positions[2].truncate().distance(Vec3::new(1.0, 1.0, 1.0)) < 1e-5);
        let normals = cpu_out.normals.cpu()?;
        assert!(normals[0].truncate().z < 0.99);
        Ok(())
    }

    #[test]
    fn packed_positions_update_only_the_bound_vertices_and_keep_the_previous_sample() -> Result<()> {
        let cpu = Engine::cpu();
        let mesh = quad_mesh(&cpu)?;
        let mut bones = [Mat4::IDENTITY; 2];
        let armature = Armature {
            bones: bones.to_vec(),
            weights: vec![vec![(0, 1.)], vec![(1, 1.)], vec![(1, 1.)], vec![(0, 1.)]].into(),
            dual_quaternion: false,
        };
        let mut plan = armature.prepare_deform(&cpu, &mesh, &[])?;
        let old = plan.run_positions_in_space(&cpu, &bones, &[], Mat4::IDENTITY, Mat4::IDENTITY)?.clone();
        bones[1] = Mat4::from_translation(3. * Vec3::Z);
        let new = plan.run_positions_in_space(&cpu, &bones, &[], Mat4::IDENTITY, Mat4::IDENTITY)?.clone();
        assert_eq!(plan.changed_positions(), Some(&[1..3][..]));
        assert_eq!(&*old, &[[-1., -1., 0.], [1., -1., 0.], [1., 1., 0.], [-1., 1., 0.]]);
        assert_eq!(&*new, &[[-1., -1., 0.], [1., -1., 3.], [1., 1., 3.], [-1., 1., 0.]]);
        Ok(())
    }

    #[test]
    fn dq_affine_pivot_and_running_hemisphere() -> Result<()> {
        for engine in [Engine::cpu(), Engine::auto()] {
            let e = &engine;
            let mesh = Mesh::new(e, &[Vec3::X], Topology::default(), &[])?;
            let single = Armature {
                bones: vec![Mat4::IDENTITY],
                weights: vec![vec![(0, 1.)]].into(),
                dual_quaternion: true,
            };
            let mut plan = single.prepare_deform(e, &mesh, &[])?;
            for s in [Vec3::splat(2.), Vec3::new(-3., 0.5, 1.), Vec3::ZERO] {
                let m = Mat4::from_scale(s);
                let output = plan.run(e, &[m], &[])?;
                let p = e.download(&output.positions)?[0].truncate();
                assert!(p.distance(m.transform_point3(Vec3::X)) < 1e-5);
            }
            let pre = Mat4::from_scale(Vec3::new(2., 1., 1.));
            let output = plan.run_in_space(
                e,
                &[Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2)],
                &[],
                pre,
                pre.inverse(),
            )?;
            assert!(
                e.download(&output.positions)?[0]
                    .truncate()
                    .distance(Vec3::Y * 2.)
                    < 1e-5
            );
            if e.is_gpu() {
                assert!(
                    e.prepare(|r| plan.run(r, &single.bones, &[]).map(|_| ()))
                        .is_err()
                );
            }
            let angle = 100f32.to_radians();
            let poses = Armature {
                bones: vec![
                    Mat4::from_rotation_z(angle),
                    Mat4::IDENTITY,
                    Mat4::from_rotation_z(-angle),
                ],
                weights: vec![vec![(0, 0.01), (1, 0.495), (2, 0.495)]].into(),
                dual_quaternion: true,
            };
            let mut plan = poses.prepare_deform(e, &mesh, &[])?;
            let output = plan.run(e, &poses.bones, &[])?;
            // Neither of the large influences should be flipped by the
            // tiny leading influence. Blend their half angles analytically.
            let (s, c) = (angle * 0.5).sin_cos();
            let expected = Mat4::from_rotation_z(2. * (-0.485 * s).atan2(0.505 * c + 0.495))
                .transform_point3(Vec3::X);
            assert!(
                e.download(&output.positions)?[0]
                    .truncate()
                    .distance(expected)
                    < 1e-5
            );
        }
        Ok(())
    }

    #[test]
    fn large_finite_faces_retain_normals() -> Result<()> {
        for engine in [Engine::cpu(), Engine::auto()] {
            let mesh = quad_mesh(&engine)?;
            let skin = Armature {
                bones: vec![Mat4::from_scale(Vec3::splat(2e19))],
                weights: vec![vec![(0, 1.)]; 4].into(),
                dual_quaternion: false,
            };
            let mut plan = skin.prepare_deform(&engine, &mesh, &[])?;
            let output = plan.run(&engine, &skin.bones, &[])?;
            for n in engine.download(&output.normals)? {
                assert!(n.truncate().distance(Vec3::Z) < 1e-5, "{n:?}");
            }
        }
        Ok(())
    }
    #[test]
    fn deform_rejects_invalid_inputs() -> Result<()> {
        let cpu = Engine::cpu();
        let mesh = quad_mesh(&cpu)?;
        let armature = Armature {
            bones: vec![Mat4::IDENTITY],
            weights: vec![vec![(0, 1.0)]; 4].into(),
            dual_quaternion: false,
        };
        assert!(
            armature
                .prepare_deform(&cpu, &mesh, &[vec![Vec3::ZERO; 3]])
                .is_err()
        );
        let mut non_finite = vec![Vec3::ZERO; 4];
        non_finite[1] = Vec3::new(f32::NAN, 0.0, 0.0);
        assert!(armature.prepare_deform(&cpu, &mesh, &[non_finite]).is_err());

        let mut program = armature.prepare_deform(&cpu, &mesh, &[])?;
        assert!(program.run(&cpu, &[Mat4::IDENTITY], &[1.0]).is_err());
        assert!(program.run(&cpu, &[], &[]).is_err());
        assert!(program.run(&cpu, &[Mat4::IDENTITY], &[]).is_ok());

        let mut with_key = armature.prepare_deform(&cpu, &mesh, &[vec![Vec3::ZERO; 4]])?;
        assert!(with_key.run(&cpu, &[Mat4::IDENTITY], &[f32::NAN]).is_err());
        let bad_bone = Mat4::from_translation(Vec3::new(f32::INFINITY, 0.0, 0.0));
        assert!(with_key.run(&cpu, &[bad_bone], &[0.0]).is_err());
        Ok(())
    }
    #[test]
    fn extreme_positions_and_mixed_edge_scales() -> Result<()> {
        for engine in [Engine::cpu(), Engine::auto()] {
            let mut topology = Topology::default();
            topology.push(&[0, 1, 2]);
            for p in [
                [
                    Vec3::new(-2e38, -2e38, 0.),
                    Vec3::new(2e38, -2e38, 0.),
                    Vec3::new(-2e38, 2e38, 0.),
                ],
                [Vec3::ZERO, Vec3::X, 1e23 * Vec3::Y],
                [Vec3::ZERO, 1e-5 * Vec3::X, 2e38 * Vec3::Y],
                [Vec3::ZERO, Vec3::X, Vec3::Y].map(|p| p + Vec3::Z * 2e38),
                [Vec3::ZERO, Vec3::X, Vec3::Y].map(|p| p + Vec3::Z * 1e29),
                [Vec3::ZERO, Vec3::X, Vec3::Y].map(|p| p * 1e-23 + Vec3::Z),
                [Vec3::ZERO, Vec3::X, Vec3::Y].map(|p| p * 1e-26 + Vec3::Z * 2e38),
            ] {
                let m = Mesh::new(&engine, &p, topology.clone(), &[])?;
                for normal in engine.download(&m.normals)? {
                    assert!(
                        normal.truncate().distance(Vec3::Z) < 1e-5,
                        "{} {normal:?} {p:?}",
                        engine.adapter_name()
                    );
                }
            }
            let mut topology = Topology::default();
            topology.push(&[0, 1, 2, 3]);
            topology.push(&[0, 1, 4]);
            let m = Mesh::new(
                &engine,
                &[
                    Vec3::ZERO,
                    Vec3::X,
                    Vec3::new(1e25, 1e25, 0.),
                    Vec3::new(0.5e25, 0.8660254e25, 0.),
                    Vec3::Z,
                    1e20 * Vec3::X,
                ],
                topology,
                &[],
            )?;
            let normals = engine.download(&m.normals)?;
            assert!(normals[5].truncate().distance(Vec3::X) < 1e-5);
            assert!(
                normals[0]
                    .truncate()
                    .distance(Vec3::new(0., -3., 2.).normalize())
                    < 1e-4
            );
        }
        Ok(())
    }
}
