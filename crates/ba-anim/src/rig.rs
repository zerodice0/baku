//! Bridge from owned SDNA snapshots to the streams consumed by skinning.
//! Parsing, group remapping and rest inverses happen once at bind time.
mod external;
pub mod matrix;
use crate::{
    action::{self, Values},
    armature::Transform,
    binding,
    driver::Drivers,
    pose::{ObjectSpace, PosePlan},
    shape,
};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend, Value,
    mesh::{DeformWeights, Mesh},
    rig::{Action, AnimData, anim_data},
    shape::{ShapeKeys, shape_keys},
};
use glam::{Mat4, Quat, Vec3};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

// BHead addresses are only unique within one file. Intern each resolved
// (file, address) pair into a compact rig-local ID during binding.
#[derive(Default)]
struct Scope {
    ids: HashMap<(usize, u64), u64>,
    actions: Vec<Action>,
    stacks: crate::fmodifier::Stacks,
    curves: HashSet<u64>,
}
impl Scope {
    fn id(&mut self, v: Value<'_>) -> u64 {
        let next = self.ids.len() as u64 + 1;
        *self
            .ids
            .entry((std::ptr::from_ref(v.file()) as usize, v.old()))
            .or_insert(next)
    }
    fn animation<'a>(
        &mut self,
        owner: Value<'a>,
        resolve: &impl Fn(Value<'a>) -> Result<Value<'a>>,
    ) -> Result<Option<AnimData>> {
        let Some(mut data) = anim_data(owner) else {
            return Ok(None);
        };
        for pointer in std::iter::once(&mut data.action).chain(
            data.tracks
                .iter_mut()
                .flat_map(|t| &mut t.strips)
                .map(|s| &mut s.action),
        ) {
            if *pointer == 0 {
                continue;
            }
            let source = resolve(
                owner
                    .file()
                    .get(*pointer)
                    .context("missing animation source")?,
            )?;
            *pointer = self.id(source);
            if self.actions.iter().all(|a| a.old != *pointer) {
                let mut action = ba_blend::rig::action(source).context("expected linked action")?;
                action.old = *pointer;
                // F-Curve addresses key the stacks and are only unique in
                // one file. Linked actions must not share one.
                for curve in action.all_fcurves() {
                    let fresh = self.curves.insert(curve.old);
                    ensure!(
                        self.stacks.add_curve(source.file(), curve, fresh),
                        "ambiguous F-Modifier owner"
                    );
                }
                self.actions.push(action);
            }
        }
        Ok(Some(data))
    }
}

struct Object {
    id: u64,
    old: u64,
    needs_evaluated_world: bool,
    from_source_file: bool,
    parent: u64,
    parent_inverse: Mat4,
    base: Transform,
    delta: Transform,
    animation: Option<AnimData>,
    drivers: Option<Drivers>,
    drivers_failed: bool,
}

fn transform(v: Value<'_>, delta: bool) -> Transform {
    let field = |s, d| if delta { d } else { s };
    let [w, x, y, z] = v.floats(field("quat", "dquat"));
    let scale = if delta {
        "dscale"
    } else if v.field("scale").is_some() {
        "scale"
    } else {
        "size"
    };
    Transform {
        location: v.floats::<3>(field("loc", "dloc")).into(),
        rotation_mode: v.int("rotmode") as i32,
        rotation_euler: v.floats::<3>(field("rot", "drot")).into(),
        rotation_quaternion: Quat::from_xyzw(x, y, z, w),
        axis: v.floats::<3>(field("rotAxis", "drotAxis")).into(),
        angle: v.float(field("rotAngle", "drotAngle")),
        scale: v.floats::<3>(scale).into(),
    }
}

impl Object {
    fn local(&self, values: &Values) -> Result<Mat4> {
        object_matrix(binding::object_transform(values, self.base)?, self.delta)
    }
}

pub(crate) fn object_matrix(mut base: Transform, delta: Transform) -> Result<Mat4> {
    base.location += delta.location;
    base.scale *= delta.scale;
    let delta = Transform {
        location: Vec3::ZERO,
        scale: Vec3::ONE,
        ..delta
    }.matrix()?;
    let matrix = base.matrix()?;
    Ok(Mat4 { w_axis: matrix.w_axis, ..delta * matrix })
}

/// Immutable deformation streams in mesh coordinates.
pub struct Skin {
    pub name: String,
    pub basis: Vec<Vec3>,
    pub deltas: Vec<Vec<Vec3>>,
    pub indices: Vec<u32>,
    pub face_offsets: Vec<u32>,
    pub weights: ba_blend::mesh::DeformWeights,
    pub dual_quaternion: bool,
    pub mask: Option<crate::armature::ArmatureMask>,
    /// Mesh-to-armature transform at bind time, set for segmented rigs and envelopes.
    bind: Mat4,
    sources: WeightSources,
    object: u64,
    /// Group weights before envelopes, kept when the final weights depend on
    /// where shape keys put the points.
    unshaped: Option<ba_blend::mesh::DeformWeights>,
    keys: Option<ShapeKeys>,
    animation: Option<AnimData>,
}

fn indices(src: &[i32]) -> Result<Vec<u32>> {
    ensure!(src.iter().all(|&x| x >= 0), "negative mesh index");
    Ok(src.iter().map(|&x| x as u32).collect())
}

/// Legacy files store the vertex group names on the Object (`Object.defbase`);
/// Blender migrates them onto the Mesh when reading.
fn group_names<'a>(object: Value<'a>, mesh: &Mesh) -> Vec<String> {
    if !mesh.vertex_groups.is_empty() {
        return mesh.vertex_groups.clone();
    }
    object
        .list("defbase")
        .map(|group| group.string("name").to_owned())
        .collect()
}

fn scalar<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N]> {
    let end = at.checked_add(N).context("mesh weight offset overflow")?;
    bytes
        .get(at..end)
        .context("truncated vertex weights")?
        .try_into()
        .map_err(|_| anyhow::anyhow!("truncated vertex weights"))
}

/// Vertex weights of a legacy mesh whose dvert pointer sits in the Mesh
/// block instead of a CustomData layer.
fn legacy_weights(data: Value<'_>, count: usize) -> Result<ba_blend::mesh::DeformWeights> {
    let Some(bytes) = data.data("dvert") else {
        return Ok(ba_blend::mesh::DeformWeights::empty_rows(count));
    };
    let header = data.header();
    let endian = header.endian;
    let pointer = header.pointer_size;
    let stride = pointer.checked_add(8).context("mesh weight stride")?;
    let need = count.checked_mul(stride).context("mesh weight size")?;
    ensure!(bytes.len() >= need, "truncated vertex weights");
    let read_pointer = |at: usize| -> Result<u64> {
        match pointer {
            4 => Ok(u64::from(endian.u32(scalar::<4>(bytes, at)?))),
            8 => Ok(endian.u64(scalar::<8>(bytes, at)?)),
            _ => anyhow::bail!("invalid pointer size"),
        }
    };
    ba_blend::mesh::DeformWeights::try_from_rows(count, 0, |vertex, entries| {
        let base = vertex.checked_mul(stride).context("mesh weight offset")?;
        let dw = read_pointer(base)?;
        let totweight = endian.u32(scalar::<4>(bytes, base + pointer)?) as i32;
        ensure!(totweight >= 0, "negative vertex weight count");
        let totweight = usize::try_from(totweight).context("vertex weight count")?;
        if totweight == 0 {
            return Ok(());
        }
        ensure!(dw != 0, "missing vertex weights");
        let block = data.block(dw).context("missing vertex weights block")?;
        let payload = data.file().payload(block);
        let need = totweight.checked_mul(8).context("vertex weight size")?;
        ensure!(payload.len() >= need, "truncated vertex weights");
        for index in 0..totweight {
            let at = index.checked_mul(8).context("vertex weight offset")?;
            let group = endian.u32(scalar::<4>(payload, at)?);
            let weight = endian.f32(scalar::<4>(payload, at + 4)?);
            entries.push((group, weight));
        }
        Ok(())
    })
}

/// Resolve per-vertex group weights to the deforming bones of `pose`.
fn bone_weights(
    pose: &PosePlan,
    groups: &[String],
    source: &DeformWeights,
    count: usize,
) -> Result<DeformWeights> {
    if !source.has_entries() {
        return Ok(DeformWeights::empty_rows(count));
    }
    let map: Vec<_> = groups
        .iter()
        .map(|g| {
            pose.names()
                .get(g)
                .copied()
                .filter(|&i| pose.armature().bones[i].flag & (1 << 12) == 0)
        })
        .collect();
    DeformWeights::try_from_rows(count, source.entry_count(), |vertex, out| {
        for &(group, w) in source.get(vertex).unwrap_or_default() {
            ensure!(w.is_finite() && w >= 0.0, "invalid vertex weight");
            if let Some(i) = mapped_weight(&map, group) {
                out.push((i as u32, w));
            }
        }
        Ok(())
    })
}

/// Which `ArmatureModifierData.deformflag` weight sources a modifier reads.
#[derive(Clone, Copy, Debug)]
pub struct WeightSources {
    pub groups: bool,
    pub envelope: bool,
}

impl WeightSources {
    pub fn from_deformflag(flags: i64) -> Self {
        Self { groups: flags & 1 != 0, envelope: flags & 2 != 0 }
    }
}

/// `BONE_MULT_VG_ENV`
pub const MULT_VG_ENV: i32 = 1 << 11;
pub use crate::bendy::BBone;

fn finish_group_weights(weights: DeformWeights) -> Result<DeformWeights> {
    weights.try_filter(|entries| -> Result<bool> {
        let mut sum = 0f32;
        for &(_, weight) in entries {
            if weight != 0. { sum += weight; }
        }
        ensure!(sum.is_finite(), "vertex weight sum overflow");
        Ok(sum > 1e-4)
    }, |(_, weight)| weight != 0.)
}

/// The rest of `armature_vert_task_with_dvert`: envelope multipliers, the
/// envelope fallback for vertices no group reached, and the contribution
/// threshold below which a vertex stays where it is.
fn finish_weights(
    armature: &ba_blend::rig::Armature,
    to_armature: Mat4,
    positions: &[Vec3],
    envelope: bool,
    weights: &DeformWeights,
) -> Result<DeformWeights> {
    let fallback = OnceCell::new();
    DeformWeights::try_from_rows(weights.len(), weights.entry_count(), |vertex, out| {
        let entries = &weights[vertex];
        let start = out.len();
        let position = positions.get(vertex);
        let mut sum = 0.;
        if entries.is_empty() {
            if envelope && let Some(&point) = position {
                let envelopes = fallback.get_or_init(|| {
                    armature.bones.iter().enumerate().filter_map(|(i, bone)| {
                        (bone.flag & (1 << 12) == 0 && bone.envelope_weight != 0.).then(|| {
                            (i as u32, PreparedEnvelope::new(Envelope::from(bone)), bone.envelope_weight)
                        })
                    }).collect::<Vec<_>>()
                });
                let co = to_armature.transform_point3(point);
                // A distant bone usually contributes nothing. Never grow the
                // vertex's allocation to hold entries we would just discard.
                for (bone, capsule, multiplier) in envelopes {
                    let weight = capsule.factor(co) * multiplier;
                    if weight != 0. {
                        sum += weight;
                        out.push((*bone, weight));
                    }
                }
            }
        } else {
            // An assigned group suppresses fallback even when its weight
            // is zero or its envelope multiplier makes the weight zero.
            let mut point_in_armature = None;
            for &(index, mut weight) in entries {
                let bone = &armature.bones[index as usize];
                if bone.flag & MULT_VG_ENV != 0 && let Some(&point) = position {
                    let co = *point_in_armature.get_or_insert_with(|| to_armature.transform_point3(point));
                    weight *= Envelope::from(bone).factor(co);
                }
                if weight != 0. {
                    sum += weight;
                    out.push((index, weight));
                }
            }
        }
        // BKE armature_deform skips negligible contributions rather than
        // amplifying a near-zero influence to full weight.
        ensure!(sum.is_finite(), "vertex weight sum overflow");
        if sum <= 1e-4 { out.truncate(start); }
        Ok(())
    })
}

/// A bone's rest deform envelope in armature space.
#[derive(Clone, Copy, Debug)]
pub struct Envelope {
    head: Vec3,
    tail: Vec3,
    head_radius: f32,
    tail_radius: f32,
    distance: f32,
}

impl From<&ba_blend::rig::Bone> for Envelope {
    fn from(bone: &ba_blend::rig::Bone) -> Self {
        Self {
            head: Vec3::from_array(bone.arm_head),
            tail: Vec3::from_array(bone.arm_tail),
            head_radius: bone.head_radius,
            tail_radius: bone.tail_radius,
            distance: bone.envelope_distance,
        }
    }
}

impl Envelope {
    /// `distfactor_to_bone`: full inside the bone capsule, quadratic falloff
    /// over the envelope distance outside it.
    pub fn factor(&self, co: Vec3) -> f32 {
        PreparedEnvelope::new(*self).factor(co)
    }
}

struct PreparedEnvelope {
    envelope: Envelope,
    direction: Vec3,
    length: f32,
}

impl PreparedEnvelope {
    fn new(envelope: Envelope) -> Self {
        let axis = envelope.tail - envelope.head;
        Self { envelope, direction: axis.normalize_or_zero(), length: axis.length() }
    }

    fn factor(&self, co: Vec3) -> f32 {
        let Envelope { head, tail, head_radius, tail_radius, distance } = self.envelope;
        let falloff = |distance_squared: f32, radius: f32| {
            if distance_squared < radius * radius {
                return 1.;
            }
            let limit = radius + distance;
            if distance == 0. || distance_squared >= limit * limit {
                return 0.;
            }
            let d = distance_squared.sqrt() - radius;
            1. - d * d / (distance * distance)
        };
        let height = (co - head).dot(self.direction);
        if height < 0. {
            falloff(co.distance_squared(head), head_radius)
        } else if height > self.length {
            falloff(tail.distance_squared(co), tail_radius)
        } else {
            let radius = if self.length != 0. {
                head_radius + (tail_radius - head_radius) * (height / self.length)
            } else {
                head_radius
            };
            falloff(co.distance_squared(head) - height * height, radius)
        }
    }
}

fn mapped_weight(map: &[Option<usize>], group: u32) -> Option<usize> {
    // Blender's armature deform ignores MDeformWeight entries whose group
    // index is outside the target's group range.
    map.get(group as usize).copied().flatten()
}

fn same_channel(a: &Transform, b: &Transform) -> bool {
    let near = |x: f32, y: f32| (x - y).abs() <= 1e-4 * y.abs().max(1.0);
    let near3 = |u: glam::Vec3, v: glam::Vec3| near(u.x, v.x) && near(u.y, v.y) && near(u.z, v.z);
    let near4 = |u: glam::Quat, v: glam::Quat| {
        let (ua, va) = (u.to_array(), v.to_array());
        (0..4).all(|i| near(ua[i], va[i]))
    };
    a.rotation_mode == b.rotation_mode
        && near3(a.location, b.location)
        && near3(a.rotation_euler, b.rotation_euler)
        && near4(a.rotation_quaternion, b.rotation_quaternion)
        && near3(a.axis, b.axis)
        && near(a.angle, b.angle)
        && near3(a.scale, b.scale)
}

impl Skin {
    fn read<'a>(
        object: Value<'a>,
        scope: &mut Scope,
        armature: u64,
        pose: &PosePlan,
        resolve: &impl Fn(Value<'a>) -> Result<Value<'a>>,
    ) -> Result<Self> {
        let mut modifier = None;
        for m in object
            .list("modifiers")
            .filter(|m| m.ty() == "ArmatureModifierData")
        {
            if let Some(target) = m.follow("object")
                && scope.id(resolve(target)?) == armature
            {
                modifier = Some(m);
                break;
            }
        }
        let modifier = modifier.context("no matching armature modifier")?;
        let flags = modifier.int("deformflag");
        let sources = WeightSources::from_deformflag(flags);
        ensure!(sources.groups || sources.envelope, "armature uses neither vertex groups nor envelopes");
        let data = resolve(object.follow("data").context("missing skinned mesh")?)?;
        let mesh = data.file().mesh_for_deform(data.old())?;
        let mask = crate::armature::modifier_mask(
            &mesh,
            modifier.string("defgrp_name"),
            flags & i64::from(crate::armature::ARM_DEF_INVERT_VGROUP) != 0,
        )?;
        let groups = group_names(object, &mesh);
        let source = if !sources.groups || mesh.positions.is_empty() {
            Cow::Owned(DeformWeights::default())
        } else if mesh.weights.len() == mesh.positions.len() && !mesh.weights.is_empty() {
            Cow::Borrowed(&mesh.weights)
        } else {
            Cow::Owned(legacy_weights(data, mesh.positions.len())?)
        };
        // Envelopes need the bind transform; `Rig::read` finishes these.
        let weights = bone_weights(pose, &groups, &source, mesh.positions.len())?;
        let key = if data.ptr("key") != 0 {
            Some(resolve(data.follow("key").context("missing linked shape key")?)?)
        } else {
            None
        };
        let mut keys = key.map(shape_keys).transpose()?.flatten();
        let locked_basis = shape::locked_key(object)
            .and_then(|index| shape::locked_positions(keys.as_ref()?, index, &mesh))
            .map(|positions| positions.iter().copied().map(Vec3::from_array).collect());
        let animation;
        let (basis, deltas) = if let Some(basis) = locked_basis {
            keys = None;
            animation = None;
            (basis, Vec::new())
        } else if let Some(k) = &mut keys {
            animation = scope.animation(key.unwrap(), resolve)?;
            let s = shape::prepare(k, &mesh)?;
            // Per-frame sampling needs only the interpolation metadata.
            for block in &mut k.blocks {
                block.positions = Vec::new()
            }
            (s.basis, s.deltas)
        } else {
            animation = None;
            (
                mesh.positions
                    .iter()
                    .copied()
                    .map(Vec3::from_array)
                    .collect(),
                Vec::new(),
            )
        };
        Ok(Self {
            name: object.id_name().to_owned(),
            object: scope.id(object),
            indices: indices(&mesh.corner_verts)?,
            face_offsets: if mesh.face_offsets.is_empty() && mesh.corner_verts.is_empty() {
                vec![0]
            } else {
                indices(&mesh.face_offsets)?
            },
            basis,
            deltas,
            weights,
            keys,
            animation,
            dual_quaternion: flags & 4 != 0,
            mask,
            bind: Mat4::IDENTITY,
            sources,
            unshaped: None,
        })
    }

    fn coefficients(
        &self,
        actions: &[Action],
        stacks: &crate::fmodifier::Stacks,
        frame: f32,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<f32>> {
        let Some(keys) = &self.keys else {
            return Ok(Vec::new());
        };
        let mut weights: Vec<_> = keys.blocks.iter().map(|k| k.value).collect();
        let mut time = keys.time;
        if let Some(data) = &self.animation {
            let values = action::evaluate_with_warnings(
                data, actions, frame, &Values::new(), stacks, warnings,
            )?;
            binding::apply_shapes(&values, keys, &mut weights, &mut time)?;
        }
        shape::coefficients(keys, &weights, time)
    }
}

pub struct Rig {
    external: external::Sources,
    id: u64,
    pose: PosePlan,
    objects: Vec<Object>,
    drivers: Option<Drivers>,
    actions: Vec<Action>,
    stacks: crate::fmodifier::Stacks,
    dense: Option<crate::dense::DensePose>,
    segments: std::sync::Arc<crate::bendy::Segments>,
    skins: Vec<Skin>,
    /// Scene frame the file was saved at, when the file has a scene.
    saved_frame: Option<f32>,
    saved_pose_reason: Option<String>,
    rest_position: bool,
    drivers_failed: bool,
}

fn saved_frame(file: &Blend<'_>) -> Option<f32> {
    file.ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .filter(|v| v.ty() == "Scene")
        .or_else(|| file.ids("SC").next())
        .map(|scene| scene.int("r.cfra") as i32 as f32 + scene.float("r.subframe"))
}

pub struct SkinFrame {
    /// Bone deformations are blended in armature space, as in Blender,
    /// before transforming the result back to mesh space.
    pub to_armature: Mat4,
    pub to_mesh: Mat4,
    pub palette: Vec<Mat4>,
    pub coefficients: Vec<f32>,
}
pub struct Frame {
    pub world: Mat4,
    /// Matrices indexed like `Rig::pose().armature().bones`, in armature space.
    pub bones: Vec<Mat4>,
    /// Evaluated location, rotation and scale channels, in the same bone order.
    pub channels: Vec<Transform>,
    pub deform_palette: Vec<Mat4>,
    pub skins: Vec<SkinFrame>,
    /// Animated non-transform channels used by the B-Bone evaluator.
    bone_values: Values,
    /// First-evaluation Stretch To lengths: (bone name, constraint name, length).
    pub stretch_lengths: Vec<(String, String, f32)>,
    pub warnings: Vec<String>,
}

impl Rig {
    /// Bind the named armature and skinned objects. Object parents and constraint
    /// targets are included transitively. No source bytes are retained.
    pub fn read(file: &Blend<'_>, name: &str, meshes: &[&str]) -> Result<Self> {
        Self::read_resolved(file, name, meshes, Ok)
    }

    /// Bind specific materialized objects. A library reference and its local override can
    /// share a name; modifier and parenting links identify their operands by address.
    pub fn read_objects(file: &Blend<'_>, armature: u64, meshes: &[u64]) -> Result<Self> {
        let object = |old| {
            file.get(old).filter(|value| value.ty() == "Object")
                .with_context(|| format!("missing object {old:#x}"))
        };
        Self::bind_resolved(file, object(armature)?, meshes.iter().copied().map(object), &Ok, true, None)
    }

    /// Resolve a root object's file and follow its data links. `files` must be
    /// indexed by the graph's `FileId`s. A local override owns the pose and
    /// animation; its linked armature can live in a different library.
    pub fn read_linked(
        graph: &ba_blend::linked::LinkedGraph,
        files: &[Blend<'_>],
        name: &str,
        meshes: &[&str],
    ) -> Result<Self> {
        let original = graph
            .find_id_by_name(0, "OB", name)
            .and_then(|id| id.original.as_ref())
            .context("unresolved rig object")?;
        let source = files.get(original.file).context("missing rig library")?;
        let object = source.get(original.old).context("missing rig ID")?;
        ensure!(
            object.ty() == "Object" && object.id_name() == name,
            "rig library mismatch"
        );
        // Look only in the selected rig's hierarchy; a sibling shot
        // override must never silently retarget its bones or action.
        let root = graph
            .id(original.file, original.old)
            .and_then(|id| id.override_library.as_ref())
            .map(|o| o.hierarchy_root.pointer);
        let mut overrides = HashMap::new();
        for local in graph.local_overrides(original.file) {
            let Some(over) = local.override_library.as_ref() else {
                continue;
            };
            // None is a plain local rig. Some(0) is a legacy rootless
            // override. Neither is a wildcard for sibling hierarchies.
            if root != Some(over.hierarchy_root.pointer) {
                continue;
            }
            if let Some(reference) = &over.reference.original {
                let key = (reference.file, reference.old);
                overrides
                    .entry(key)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(local.old));
            }
        }
        Self::read_resolved(source, name, meshes, |value| {
            let file = files
                .iter()
                .position(|f| std::ptr::eq(f, value.file()))
                .context("unknown source library")?;
            let (from, old) = if value.ty() == "ID" {
                let loc = graph
                    .id(file, value.old())
                    .and_then(|id| id.original.as_ref())
                    .context("unresolved rig data link")?;
                (loc.file, loc.old)
            } else {
                (file, value.old())
            };
            if let Some(&candidate) = overrides.get(&(from, old)) {
                let local = candidate.context("ambiguous linked rig override")?;
                return source
                    .get(local)
                    .filter(|v| v.ty() != "ID")
                    .context("missing local override");
            }
            let target = files
                .get(from)
                .and_then(|f| f.get(old))
                .context("missing linked data")?;
            ensure!(target.id_name() == value.id_name(), "linked data mismatch");
            Ok(target)
        })
    }
    /// Bind local overrides to linked armature, mesh and action datablocks.
    /// Resolve `ID` placeholders to their source values; preserve full local
    /// objects (including local override channels and parenting).
    pub fn read_resolved<'a>(
        file: &'a Blend<'a>,
        name: &str,
        meshes: &[&str],
        resolve: impl Fn(Value<'a>) -> Result<Value<'a>>,
    ) -> Result<Self> {
        let lookup = |name| Self::named_object(file, name).and_then(&resolve);
        Self::bind_resolved(file, lookup(name)?, meshes.iter().copied().map(lookup), &resolve, true, None)
    }

    /// Refresh authored transforms when only pose channels changed since this binding.
    /// Constraint targets and dense animation bindings still use the complete rebind.
    pub fn refresh_local_pose(&mut self, owner: Value<'_>, channels: impl Iterator<Item = u64>) -> Result<bool> {
        if self.dense.is_some() {
            return Ok(false);
        }
        self.pose.refresh_local_channels(owner, channels)
    }

    /// Re-read pose and dependencies while retaining an unchanged local mesh binding.
    /// Call only after checking that the armature data, the mesh data and everything
    /// but the transform of the mesh objects are unchanged.
    pub fn refresh_pose_binding(&mut self, file: &Blend<'_>, name: &str, meshes: &[&str]) -> Result<()> {
        let lookup = |name| Self::named_object(file, name);
        let next = Self::bind_resolved(
            file, lookup(name)?, meshes.iter().copied().map(lookup), &Ok, true, Some(self),
        )?;
        *self = next;
        Ok(())
    }

    fn named_object<'a>(file: &'a Blend<'a>, name: &str) -> Result<Value<'a>> {
        file.ids("OB")
            .find(|o| o.id_name() == name)
            .or_else(|| {
                file.linked_ids()
                    .find(|id| id.code == "OB" && id.name == name)
                    .and_then(|id| file.get(id.old))
            })
            .with_context(|| format!("missing object {name}"))
    }

    fn bind_resolved<'a>(
        file: &'a Blend<'a>,
        owner: Value<'a>,
        meshes: impl ExactSizeIterator<Item = Result<Value<'a>>>,
        resolve: &impl Fn(Value<'a>) -> Result<Value<'a>>,
        allow_external: bool,
        previous: Option<&mut Self>,
    ) -> Result<Self> {
        let mut scope = Scope::default();
        let id = scope.id(owner);
        let data = resolve(owner.follow("data").context("missing armature ID")?)?;
        let armature = data
            .file()
            .armature(data.old())
            .context("missing armature data")?;
        let source = ba_blend::pose::pose(owner)?.unwrap_or_default();
        let saved = crate::pose_order::Saved::read(owner, &source, |old| {
            owner
                .file()
                .get(old)
                .and_then(|v| resolve(v).ok())
                .is_some_and(|v| std::ptr::eq(v.file(), owner.file()) && v.old() == owner.old())
        })
        .ok();
        let segments = std::sync::Arc::new(crate::bendy::Segments::new(&armature, data, owner)?);
        let bound = (|| -> Result<(PosePlan, external::Sources, Vec<Value<'a>>)> {
            let mut source = source.clone();
            let decoded = crate::constraints::transform_constraint::decode_pose(owner, &source)?;
            let mut transforms = Vec::with_capacity(decoded.len());
            for (channel, row) in source.channels.iter_mut().zip(decoded) {
                let mut out_row = Vec::with_capacity(row.len());
                for (c, item) in channel.constraints.iter_mut().zip(row) {
                    if let Some(item) = item {
                        c.target = item.target;
                        c.subtarget = item.subtarget;
                        out_row.push(Some(item.transform));
                    } else {
                        out_row.push(None);
                    }
                }
                transforms.push(out_row);
            }
            let decoded = crate::constraints::stretch_to::decode_pose(owner, &source)?;
            let mut stretches = Vec::with_capacity(decoded.len());
            for (channel, row) in source.channels.iter_mut().zip(decoded) {
                let row = channel
                    .constraints
                    .iter_mut()
                    .zip(row)
                    .map(|(constraint, item)| {
                        let item = item?;
                        constraint.target = item.target;
                        constraint.subtarget = item.subtarget;
                        Some(item.stretch)
                    })
                    .collect();
                stretches.push(row);
            }
            let mut constraint_actions = Vec::new();
            let decoded = crate::constraints::rig_constraints::decode_pose(
                owner,
                &source,
                resolve,
                &mut constraint_actions,
            )?;
            let mut extras = Vec::with_capacity(decoded.len());
            for (channel, row) in source.channels.iter_mut().zip(decoded) {
                let row = channel
                    .constraints
                    .iter_mut()
                    .zip(row)
                    .map(|(constraint, item)| {
                        let item = item?;
                        constraint.target = item.target;
                        constraint.subtarget = item.subtarget;
                        Some(item.data)
                    })
                    .collect();
                extras.push(row);
            }
            let mut required = vec![owner];
            let mut external = external::Sources::default();
            let mut paths = HashMap::new();
            for channel in &mut source.channels {
                for c in &mut channel.constraints {
                    if c.flags & ((1 << 2) | (1 << 9)) != 0 {
                        continue;
                    }
                    use crate::constraints::rig_constraints as extra;
                    let target = |old| resolve(owner.file().get(old).context("missing target ID")?);
                    if c.target != 0 {
                        let obj = target(c.target)?;
                        c.target = scope.id(obj);
                        if matches!(c.kind, extra::FOLLOW_PATH | extra::CLAMP_TO | extra::SPLINE_IK) {
                            if let std::collections::hash_map::Entry::Vacant(slot) = paths.entry(c.target) {
                                slot.insert(extra::CurvePath::read(obj)?);
                            }
                        }
                        if obj.int("type") == 1 && !c.subtarget.is_empty() {
                            c.target = external.bind_group(c.target, obj.old(), &c.subtarget, c.target_space);
                            c.subtarget.clear();
                            required.push(obj);
                        } else if c.target != id && !c.subtarget.is_empty() && allow_external {
                            let owner_rest = armature.bones.iter().find(|bone| bone.name == channel.name)
                                .map_or(Mat4::IDENTITY, |bone| Mat4::from_cols_array_2d(&bone.rest));
                            external.bind(obj, c, owner_rest, resolve)?;
                        } else {
                            required.push(obj);
                        }
                    }
                    let ik = c.kind == ba_blend::pose::IK;
                    for (old, name, ik_pole) in [
                        (&mut c.pole_target, &mut c.pole_subtarget, ik),
                        (&mut c.space_object, &mut c.space_subtarget, false),
                    ] {
                        if *old == 0 {
                            continue;
                        }
                        let obj = target(*old)?;
                        *old = scope.id(obj);
                        let space = if ik_pole { c.target_space } else { 0 };
                        if obj.int("type") == 1 && !name.is_empty() {
                            *old = external.bind_group(*old, obj.old(), name, space);
                            name.clear();
                            required.push(obj);
                        } else if *old != id && !name.is_empty() && allow_external {
                            *old = if ik_pole {
                                external.bind_sample(obj, *old, name, space, c.head_tail,
                                    c.kind, c.flags, Mat4::IDENTITY, resolve)?
                            } else {
                                external.bind_target(obj, *old, name, 0, 0., false, resolve)?
                            };
                            name.clear();
                        } else {
                            required.push(obj);
                        }
                    }
                    for binding in &mut c.targets {
                        if binding.weight <= 0. || binding.subtarget.is_empty() || binding.object == 0 {
                            binding.object = 0;
                            continue;
                        }
                        let obj = target(binding.object)?;
                        binding.object = scope.id(obj);
                        if binding.object != id && allow_external {
                            binding.object = external.bind_target(obj, binding.object,
                                &binding.subtarget, 0, 0., true, resolve)?;
                            binding.subtarget.clear();
                        }
                    }
                }
            }
            let mut pose = PosePlan::new_with_decoded(
                armature.clone(),
                id,
                &source,
                &transforms,
                &stretches,
                Some((extras, constraint_actions)),
                saved.as_ref(),
                Some(segments.clone()),
                Some(owner),
            )?;
            pose.set_paths(paths);
            Ok((pose, external, required))
        })();
        let mut saved_pose_reason = None;
        let (mut pose, external, mut required) = match bound {
            Ok(bound) => bound,
            Err(error) => {
                saved_pose_reason = Some(format!("{error:#}"));
                let saved = saved.as_ref().ok_or_else(|| anyhow::anyhow!("{error:#}"))?;
                (
                    PosePlan::from_saved(armature, &source, saved)
                        .with_context(|| format!("{error:#}"))?,
                    external::Sources::default(),
                    vec![owner],
                )
            }
        };
        let mut skins = Vec::new();
        let mut retained = Vec::new();
        if let Some(old) = &previous {
            ensure!(old.skins.len() == meshes.len(), "changed skin count");
        }
        for (i, obj) in meshes.enumerate() {
            let obj = obj?;
            let name = obj.id_name();
            required.push(obj);
            if let Some(old) = &previous {
                ensure!(old.skins[i].name == name && obj.follow("data").is_some_and(|m| m.ptr("key") == 0),
                    "changed or animated shape-key binding");
                retained.push(scope.id(obj));
            } else {
                skins.push(
                    Skin::read(obj, &mut scope, id, &pose, resolve)
                        .with_context(|| format!("binding {name}"))?,
                );
            }
        }
        let mut objects = Vec::new();
        let mut done = HashSet::new();
        for required_object in required {
            let mut current = Some(required_object);
            let mut path = Vec::new();
            while let Some(v) = current {
                let object_id = scope.id(v);
                if done.contains(&object_id) {
                    break;
                }
                ensure!(v.ty() == "Object", "expected object parent or target");
                ensure!(
                    path.iter().all(|o: &Object| o.id != object_id),
                    "cyclic object parenting"
                );
                current = if v.ptr("parent") == 0 {
                    None
                } else {
                    Some(resolve(v.follow("parent").context("missing parent")?)?)
                };
                let mut drivers_failed = false;
                let drivers = if object_id == id {
                    None
                } else {
                    match Drivers::read(v) {
                        Ok(drivers) => Some(drivers),
                        Err(_) => {
                            drivers_failed = true;
                            None
                        }
                    }
                };
                path.push(Object {
                    id: object_id,
                    old: v.old(),
                    needs_evaluated_world: v.ptr("parent") != 0 && v.int("partype") & 15 == 7
                        || v.list("constraints").any(|c| c.int("flag") & ((1 << 2) | (1 << 9)) == 0),
                    from_source_file: std::ptr::eq(v.file(), file),
                    parent: current.map_or(0, |parent| scope.id(parent)),
                    parent_inverse: Mat4::from_cols_array(&v.floats("parentinv")),
                    base: transform(v, false),
                    delta: transform(v, true),
                    animation: scope.animation(v, resolve)?,
                    drivers,
                    drivers_failed,
                });
            }
            for obj in path.into_iter().rev() {
                done.insert(obj.id);
                objects.push(obj);
            }
        }
        let actions = scope.actions;
        let stacks = scope.stacks;
        let (drivers, owner_drivers_failed) = match Drivers::read(owner) {
            Ok(drivers) => (Some(drivers), false),
            Err(_) if pose.saved_only() => (None, true),
            Err(error) => return Err(error),
        };
        // Dense sampling reads keys directly: it knows no value modifiers
        // and skips the channels its drivers have to compare.
        let dense = objects
            .iter()
            .find(|o| o.id == id && stacks.is_empty())
            .and_then(|o| o.animation.as_ref())
            .filter(|_| drivers.as_ref().is_none_or(|d| !d.reads_animation()))
            .and_then(|data| crate::dense::DensePose::bind(data, &actions, &pose));
        if let Some(old) = &previous {
            ensure!(old.segments.rest() == segments.rest(), "changed B-Bone rest binding");
        }
        let bound = previous.as_ref().map_or(&skins, |old| &old.skins);
        let envelopes = bound.iter().any(|s: &Skin| s.sources.envelope)
            || !bound.is_empty() && pose.armature().bones.iter().any(|b| b.flag & MULT_VG_ENV != 0);
        if segments.enabled() || envelopes {
            let mut world = HashMap::<u64, Mat4>::new();
            for obj in &objects {
                let local = obj.local(&Values::new())?;
                let w = if obj.parent == 0 {
                    local
                } else {
                    *world.get(&obj.parent).context("missing bind parent")?
                        * obj.parent_inverse
                        * local
                };
                world.insert(obj.id, w);
            }
            let rig = world.get(&id).context("missing armature bind transform")?;
            ensure!(
                rig.determinant().abs() > 1e-20,
                "singular armature bind transform"
            );
            if let Some(old) = &previous {
                for (skin, object) in old.skins.iter().zip(&retained) {
                    let mesh = world.get(object).context("missing skin bind transform")?;
                    ensure!(skin.bind == rig.inverse() * *mesh, "changed skin bind space");
                }
            }
            for skin in &mut skins {
                let mesh = world
                    .get(&skin.object)
                    .context("missing skin bind transform")?;
                skin.bind = rig.inverse() * *mesh;
            }
        }
        let multiplies = pose.armature().bones.iter().any(|b| b.flag & MULT_VG_ENV != 0);
        for skin in &mut skins {
            if skin.sources.envelope || multiplies {
                if !skin.deltas.is_empty() {
                    skin.unshaped = Some(skin.weights.clone());
                }
                skin.weights = finish_weights(
                    pose.armature(), skin.bind, &skin.basis, skin.sources.envelope, &skin.weights,
                )?;
            } else {
                skin.weights = finish_group_weights(std::mem::take(&mut skin.weights))?;
            }
            if segments.enabled() {
                skin.weights = segments.split(pose.armature(), skin.bind, &skin.basis, &skin.weights);
            }
        }
        if let Some(old) = previous {
            pose.retain_plain_evaluation(&mut old.pose);
            skins = std::mem::take(&mut old.skins);
            for (skin, object) in skins.iter_mut().zip(retained) { skin.object = object; }
        }
        let saved_frame = saved_frame(file);
        let drivers_failed =
            owner_drivers_failed || objects.iter().any(|object| object.drivers_failed);
        Ok(Self {
            external,
            id,
            pose,
            objects,
            skins,
            segments,
            actions,
            stacks,
            dense,
            drivers,
            saved_frame,
            saved_pose_reason,
            rest_position: data.int("flag") & 1 != 0,
            drivers_failed,
        })
    }
    /// A frame-only edit changes when an authored saved pose is valid, not
    /// the prepared bind streams. The caller must keep the source rig and all
    /// dependencies unchanged, and use this only with a single source file.
    pub fn refresh_saved_frame(&mut self, file: &Blend<'_>) {
        self.set_saved_frame(saved_frame(file));
    }

    fn set_saved_frame(&mut self, frame: Option<f32>) {
        self.saved_frame = frame;
        self.external.set_saved_frame(frame);
    }

    /// Whether a driver of the armature or an object it reaches could not
    /// be read.
    pub fn drivers_unsupported(&self) -> bool {
        self.drivers_failed
    }
    pub fn pose(&self) -> &PosePlan {
        &self.pose
    }
    /// Palette order includes deformation rings for segmented bones.
    pub fn bbone_joints(&self, frame: &Frame, i: usize, rest: bool) -> Result<Vec<Mat4>> {
        self.segments.joints(self.pose.armature(), &frame.bones, i,
            if rest || self.rest_position { None } else { Some(&frame.bone_values) })
    }
    pub fn bbone_index(&self, i: usize, co: Vec3) -> Result<(usize, f32)> {
        self.segments.index(self.pose.armature(), i, co)
    }
    pub fn bbone(&self, i: usize) -> Option<BBone> {
        self.segments.bbone(self.pose.armature(), i)
    }
    pub fn bbone_handles(&self, frame: &Frame, i: usize, rest: bool, ease: bool, offsets: bool) -> Result<[(Vec3, f32);2]> {
        self.segments.handle_vectors(self.pose.armature(), &frame.bones, i,
            if rest || self.rest_position { None } else { Some(&frame.bone_values) }, ease, offsets)
    }

    pub fn palette_rest(&self) -> &[Mat4] {
        self.segments.rest()
    }
    /// Whether any bone is segmented, so weights also depend on positions.
    pub fn segmented(&self) -> bool {
        self.segments.enabled()
    }
    pub fn deformation_palette(&self, frame: &Frame) -> Result<Vec<Mat4>> {
        self.segments.matrices(self.pose.armature(), &frame.bones,
            (!self.rest_position).then_some(&frame.bone_values))
    }
    pub fn split_armature_weights(&self, points: &[Vec3], weights: &mut DeformWeights) {
        if self.segments.enabled() {
            *weights = self.segments.split(self.pose.armature(), Mat4::IDENTITY, points, weights);
        }
    }
    pub fn skins(&self) -> &[Skin] {
        &self.skins
    }

    /// Move the initial weights into a position-only deformation program.
    /// Pose sampling and shape-dependent weight updates do not read them.
    pub fn take_position_skin_weights(&mut self, index: usize) -> DeformWeights {
        std::mem::take(&mut self.skins[index].weights)
    }

    /// Once a position-only program owns its inputs, the rig only retains
    /// streams that are needed to recompute shape-dependent weights.
    pub fn release_position_skin_inputs(&mut self) {
        for skin in &mut self.skins {
            skin.indices = Vec::new();
            skin.face_offsets = Vec::new();
            if skin.unshaped.is_none() {
                skin.basis = Vec::new();
                skin.deltas = Vec::new();
                skin.mask = None;
            }
        }
    }

    /// Whether the weights of skin `index` change with its shape keys, so
    /// [`Self::shaped_weights`] replaces [`Skin::weights`] per sample.
    pub fn weights_follow_shapes(&self, index: usize) -> bool {
        self.skins.get(index).is_some_and(|skin| skin.unshaped.is_some())
    }
    /// The weights of skin `index` at the shape-key `coefficients` of a
    /// sample: envelopes apply to the points the shape keys produced. `None`
    /// when [`Skin::weights`] holds for every sample.
    pub fn shaped_weights(&self, index: usize, coefficients: &[f32]) -> Result<Option<DeformWeights>> {
        let skin = self.skins.get(index).context("missing skin")?;
        let Some(unshaped) = &skin.unshaped else { return Ok(None) };
        ensure!(coefficients.len() == skin.deltas.len(), "shape coefficient count");
        let mut positions = skin.basis.clone();
        for (delta, &coefficient) in skin.deltas.iter().zip(coefficients) {
            if coefficient != 0. {
                for (position, &offset) in positions.iter_mut().zip(delta) {
                    *position += offset * coefficient;
                }
            }
        }
        let mut weights = finish_weights(self.pose.armature(), skin.bind, &positions, skin.sources.envelope, unshaped)?;
        if self.segments.enabled() {
            weights = self.segments.split(self.pose.armature(), skin.bind, &positions, &weights);
        }
        Ok(Some(weights))
    }
    /// Palette weights for vertices that are not the bound mesh of skin
    /// `index` but are deformed like it: groups resolve to deforming bones
    /// and segmented bones split at `positions`, as the skin's own weights.
    pub fn bind_weights(
        &self,
        index: usize,
        groups: &[String],
        weights: &DeformWeights,
        positions: &[Vec3],
        sources: WeightSources,
    ) -> Result<DeformWeights> {
        let skin = self.skins.get(index).context("missing skin")?;
        self.bind_deform_weights(skin.bind, groups, weights, positions, sources)
    }

    /// Armature-deform weights for any point stream: groups (when the
    /// modifier uses them), envelopes and envelope multipliers.
    pub fn bind_deform_weights(
        &self,
        to_armature: Mat4,
        groups: &[String],
        weights: &DeformWeights,
        positions: &[Vec3],
        sources: WeightSources,
    ) -> Result<DeformWeights> {
        ensure!(weights.len() <= positions.len(), "vertex weight count");
        let weights = if sources.groups { weights } else { &DeformWeights::default() };
        let mapped = bone_weights(&self.pose, groups, weights, positions.len())?;
        let armature = self.pose.armature();
        let mut out = if sources.envelope || armature.bones.iter().any(|bone| bone.flag & MULT_VG_ENV != 0) {
            finish_weights(armature, to_armature, positions, sources.envelope, &mapped)?
        } else {
            finish_group_weights(mapped)?
        };
        if self.segments.enabled() {
            out = self.segments.split(self.pose.armature(), to_armature, positions, &out);
        }
        Ok(out)
    }

    /// Bind a point geometry stream that did not originate in a Mesh ID.
    pub fn bind_point_weights(
        &self,
        to_armature: Mat4,
        groups: &[String],
        weights: &DeformWeights,
        positions: &[Vec3],
    ) -> Result<DeformWeights> {
        ensure!(weights.len() <= positions.len(), "vertex weight count");
        let mapped = bone_weights(&self.pose, groups, weights, positions.len())?;
        let out: DeformWeights = mapped.iter().map(|row| {
            if row.iter().map(|pair| pair.1).sum::<f32>() <= 1e-4 { &[] } else { row }
        }).collect();
        let out = if self.segments.enabled() {
            self.segments.split(self.pose.armature(), to_armature, positions, &out)
        } else { out };
        Ok(out)
    }
    pub fn evaluate(&self, frame: f32) -> Result<Frame> {
        self.evaluate_pose(frame, &[])
    }

    /// Local quaternion overrides are applied after action sampling and before constraints.
    pub fn evaluate_pose(&self, frame: f32, rotations: &[(usize, Quat)]) -> Result<Frame> {
        self.evaluate_pose_with_geometry(frame, rotations, None)
    }

    /// Sample the rig with access to the scene's evaluated constraint target geometry.
    pub fn evaluate_pose_with_geometry(
        &self, frame: f32, rotations: &[(usize, Quat)],
        geometry: Option<&crate::constraints::rig_constraints::GeometryQuery<'_>>,
    ) -> Result<Frame> {
        ensure!(frame.is_finite(), "invalid frame");
        let mut objects = HashMap::<u64, ObjectSpace>::with_capacity(self.objects.len());
        let mut rig_values = Values::new();
        let mut channels = self.pose.channels().to_vec();
        let mut warnings = Vec::new();
        for obj in &self.objects {
            let mut values = if obj.id == self.id
                && self
                    .dense
                    .as_ref()
                    .is_some_and(|d| d.sample(frame, &mut channels))
            {
                Values::new()
            } else if let Some(data) = &obj.animation {
                action::evaluate_with_warnings(
                    data, &self.actions, frame, &Values::new(), &self.stacks, &mut warnings,
                )?
            } else {
                Values::new()
            };
            if obj.id == self.id {
                // Dense actions have already sampled into channels. Sparse
                // actions must be bound before reading any transform driver.
                if let Some(drivers) = &self.drivers {
                    if drivers.needs_pose() {
                        binding::apply_pose(&values, self.pose.names(), &mut channels)?;
                    }
                    drivers.evaluate_with_pose(
                        frame,
                        &mut values,
                        Some((&self.pose, &channels)),
                    )?;
                    binding::apply_pose(&values, self.pose.names(), &mut channels)?;
                }
            } else if let Some(drivers) = &obj.drivers {
                drivers.evaluate(frame, &mut values)?;
            }
            let local = obj.local(&values)?;
            if obj.id == self.id {
                rig_values = values;
            }
            let parent_basis = if obj.parent == 0 {
                None
            } else {
                let parent = objects.get(&obj.parent).context("missing parent")?.world;
                Some(matrix::mul_m4_m4m4(parent, obj.parent_inverse))
            };
            let world = if obj.needs_evaluated_world {
                ensure!(obj.from_source_file, "unsupported linked constrained rig object");
                let request = crate::constraints::rig_constraints::GeometryRequest::ObjectWorld { object: obj.old };
                geometry.context("a constrained rig object requires scene transform evaluation")?(request)?
            } else {
                parent_basis.map_or(local, |basis| matrix::mul_m4_m4m4(basis, local))
            };
            ensure!(world.is_finite(), "invalid object transform");
            // Blender defines LOCAL for an unparented object relative to
            // its own rotated axes, with scale retained.
            let local = if obj.parent == 0 {
                let axes = glam::Mat3::from_cols(
                    local.x_axis.truncate().normalize_or_zero(),
                    local.y_axis.truncate().normalize_or_zero(),
                    local.z_axis.truncate().normalize_or_zero(),
                );
                if axes.determinant().abs() > 1e-20 {
                    Mat4::from_mat3(axes.inverse()) * world
                } else {
                    local
                }
            } else if obj.needs_evaluated_world {
                matrix::mul_m4_m4m4(matrix::invert_m4_m4(parent_basis.unwrap())
                    .context("singular constrained object parent")?, world)
            } else {
                local
            };
            objects.insert(obj.id, ObjectSpace { world, local });
        }
        if !rotations.is_empty() {
            binding::apply_pose(&rig_values, self.pose.names(), &mut channels)?;
            for &(i,q) in rotations {
                let channel = channels.get_mut(i).context("unknown bone")?;
                ensure!(q.is_normalized(), "invalid bone rotation");
                channel.rotation_mode = 0;
                channel.rotation_quaternion = q;
            }
        }
        let world = objects.get(&self.id).context("missing rig")?.world;
        // A saved pose matrix is the pose at the saved frame as long as no
        // channel moved away from the authored value since it was stored.
        let saved_ready = self.saved_frame == Some(frame)
            && self.pose.channels().len() == channels.len()
            && channels
                .iter()
                .zip(self.pose.channels())
                .all(|(now, stored)| same_channel(now, stored));
        let (bones, stretch_lengths) = if self.rest_position {
            (self.pose.armature().bones.iter().map(|bone| Mat4::from_cols_array_2d(&bone.rest)).collect(), Vec::new())
        } else if self.pose.saved_only() {
            let reason = self.saved_pose_reason.as_deref().unwrap_or("unresolved pose");
            ensure!(saved_ready, "saved pose is stale: {reason}");
            warnings.push(format!("using the saved pose: {reason}"));
            (self.pose
                .saved_matrices()
                .context("missing saved pose")?
                .to_vec(), Vec::new())
        } else {
            let solved = self.external.sample(frame, &mut objects, geometry, &mut warnings)
                .and_then(|()| self.pose.evaluate_at(&channels, world, &objects, &rig_values, frame, geometry));
            match solved {
                Ok((bones, writes)) => (bones, writes),
                Err(error) => match self.pose.saved_matrices() {
                    Some(saved) if saved_ready => {
                        warnings.push(format!("using the saved pose: {error:#}"));
                        (saved.to_vec(), Vec::new())
                    }
                    _ => return Err(error),
                },
            }
        };
        let deform = self
            .segments
            .matrices(self.pose.armature(), &bones, (!self.rest_position).then_some(&rig_values))?;
        let mut skins = Vec::with_capacity(self.skins.len());
        for skin in &self.skins {
            let mesh = objects.get(&skin.object).context("missing skin")?.world;
            ensure!(mesh.determinant().abs() > 1e-20, "singular mesh transform");
            // BKE armature_deform inverts the armature-to-target product.
            let spaces = matrix::invert_m4_m4(mesh)
                .map(|inverse| matrix::mul_m4_m4m4(inverse, world))
                .and_then(|post| Some((matrix::invert_m4_m4(post)?, post)));
            let (pre, post) =
                spaces.unwrap_or_else(|| (world.inverse() * mesh, mesh.inverse() * world));
            skins.push(SkinFrame {
                to_armature: pre,
                to_mesh: post,
                palette: deform.clone(),
                coefficients: skin.coefficients(&self.actions, &self.stacks, frame, &mut warnings)?,
            });
        }
        Ok(Frame {
            world,
            bones,
            channels,
            deform_palette:deform,
            skins,
            bone_values: rig_values,
            stretch_lengths,
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_group_weights_keep_order_and_diagnostics() {
        let weights = DeformWeights::from(vec![
            vec![(3, 0.), (2, 0.4), (1, 0.6)],
            vec![(2, 1e-4)],
            vec![(4, 0.7)],
        ]);
        assert_eq!(finish_group_weights(weights).unwrap().to_rows(), [
            vec![(2, 0.4), (1, 0.6)], vec![], vec![(4, 0.7)],
        ]);
        let overflow = DeformWeights::from(vec![vec![(0, f32::MAX), (1, f32::MAX)]]);
        assert_eq!(finish_group_weights(overflow).unwrap_err().to_string(), "vertex weight sum overflow");
    }

    #[test]
    fn envelope_weights_keep_group_precedence_and_bone_order() {
        use ba_blend::rig::{Armature, Bone};
        let bone = |flag, x, weight| Bone {
            old: 0,
            name: String::new(),
            parent: None,
            parent_old: 0,
            children: Vec::new(),
            head: [x, 0., 0.],
            tail: [x, 1., 0.],
            roll: 0.,
            arm_head: [x, 0., 0.],
            arm_tail: [x, 1., 0.],
            arm_roll: 0.,
            rest: Mat4::IDENTITY.to_cols_array_2d(),
            bone_mat: glam::Mat3::IDENTITY.to_cols_array_2d(),
            length: 1.,
            flag,
            segments: 1,
            inherit_scale_mode: 0,
            head_radius: 0.25,
            tail_radius: 0.25,
            envelope_distance: 0.5,
            envelope_weight: weight,
        };
        let armature = Armature {
            old: 0,
            name: String::new(),
            flag: 0,
            bones: vec![
                bone(MULT_VG_ENV, 0., 1.),
                bone(0, 8., 1.),
                bone(1 << 12, 0., 1.),
                bone(0, 0., 0.5),
            ],
            roots: vec![0, 1, 2, 3],
        };
        let points = [
            Vec3::new(0., 0.5, 0.),
            Vec3::new(0.5, 0.5, 0.),
            Vec3::new(0., 0.5, 0.),
            Vec3::new(1., 0.5, 0.),
            Vec3::new(5., 0.5, 0.),
            Vec3::new(0., 0.5, 0.),
            Vec3::new(0., 0.5, 0.),
        ].map(|point| point - Vec3::X);
        let rows = vec![
            vec![],
            vec![],
            vec![(3, 0.25), (0, 0.5)],
            vec![(0, 0.5)],
            vec![],
            vec![(1, 0.)],
            vec![(1, 0.0001)],
        ].into();
        let rows = finish_weights(&armature, Mat4::from_translation(Vec3::X), &points, true, &rows).unwrap();
        assert_eq!(rows.to_rows(), [
            vec![(0, 1.), (3, 0.5)],
            vec![(0, 0.75), (3, 0.375)],
            vec![(3, 0.25), (0, 0.5)],
            vec![],
            vec![],
            vec![],
            vec![],
        ]);
    }

    #[test]
    fn out_of_range_vertex_groups_are_ignored() {
        let map = [Some(2), None, Some(0)];
        assert_eq!(mapped_weight(&map, 0), Some(2));
        assert_eq!(mapped_weight(&map, 1), None);
        assert_eq!(mapped_weight(&map, 2), Some(0));
        assert_eq!(mapped_weight(&map, 3), None);
        assert_eq!(mapped_weight(&map, u32::MAX), None);
    }
}
