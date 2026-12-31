//! Nested typed CRUD for modifiers, constraints, shader node trees and
//! armature bones. Every record is written with the real SDNA layouts and is
//! owned by its enclosing ID; mutations stage through [`Edit`] and publish
//! atomically through [`NativeEngine`].

use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};

/// One bone authored through `NativeEngine::armature_put`.
#[derive(Clone, Debug)]
pub struct BoneSpec {
    pub name: String,
    /// Index into the `BoneSpec` slice passed to `armature_put`, or `None` for a root.
    pub parent: Option<usize>,
    /// Rest head in armature space.
    pub head: [f32; 3],
    /// Rest tail in armature space.
    pub tail: [f32; 3],
    /// Rest roll in armature space, radians.
    pub roll: f32,
}
use std::collections::{HashMap, HashSet};

pub(super) mod apidata;
pub(super) mod animation;
pub(super) mod geometry;
mod modifiers;
pub(super) mod physics_modifiers;
pub(super) mod particles;
mod clip_editor;
mod particle_cache;
pub use particle_cache::ParticleRnaFrame;
mod point_cache_disk;
pub(super) mod curves_particles;
mod render;
pub(crate) mod vse;
pub(super) mod freestyle;
pub(super) mod rigid;
mod rigid_cache;

const MAX_TEXT: usize = 63;
const SOCK_COLLAPSED: i64 = 1 << 6;
const SOCK_IS_LINKED: i64 = 1 << 2;
const NODE_FLAG_DEFAULT: i64 = 65539;
const NODE_FLAG_OUTPUT: i64 = 65619;

pub(super) fn link_sort_id(link: ba_blend::Value<'_>) -> i64 {
    link.field("multi_input_sort_id")
        .or_else(|| link.field("multi_input_socket_index"))
        .map_or(0, |field| field.int(""))
}

fn has_field(e: &Edit<'_>, ty: &str, path: &str) -> bool {
    let dna = e.file.dna();
    let Some(mut sdna) = dna.find(ty) else {
        return false;
    };
    let mut parts = path.split('.').peekable();
    while let Some(name) = parts.next() {
        let Some(field) = dna.field(sdna, name) else {
            return false;
        };
        if parts.peek().is_none() {
            return true;
        }
        if field.pointer {
            return false;
        }
        let Some(next) = dna.find(dna.type_name(field.ty)) else {
            return false;
        };
        sdna = next;
    }
    false
}

fn field_size(e: &Edit<'_>, ty: &str, path: &str) -> Option<usize> {
    let dna = e.file.dna();
    let mut sdna = dna.find(ty)?;
    let mut parts = path.split('.').peekable();
    while let Some(name) = parts.next() {
        let field = dna.field(sdna, name)?;
        if parts.peek().is_none() {
            return Some(field.size);
        }
        if field.pointer {
            return None;
        }
        sdna = dna.find(dna.type_name(field.ty))?;
    }
    None
}

fn int_if(e: &mut Edit<'_>, key: Key, ty: &str, field: &str, value: i64) -> Result<()> {
    if has_field(e, ty, field) {
        e.int(key, field, value)?;
    }
    Ok(())
}

fn floats_if(e: &mut Edit<'_>, key: Key, ty: &str, field: &str, values: &[f32]) -> Result<()> {
    if has_field(e, ty, field) {
        e.floats(key, field, values)?;
    }
    Ok(())
}


fn ptr_if(e: &mut Edit<'_>, key: Key, ty: &str, field: &str, value: u64) -> Result<()> {
    if has_field(e, ty, field) {
        e.ptr(key, field, value)?;
    }
    Ok(())
}

fn mat3_mul(a: &[f32; 9], b: &[f32; 9]) -> [f32; 9] {
    let mut out = [0.0_f32; 9];
    for col in 0..3 {
        for row in 0..3 {
            out[col * 3 + row] =
                a[row] * b[col * 3] + a[3 + row] * b[col * 3 + 1] + a[6 + row] * b[col * 3 + 2];
        }
    }
    out
}

fn mat3_transpose(m: &[f32; 9]) -> [f32; 9] {
    let mut out = [0.0_f32; 9];
    for col in 0..3 {
        for row in 0..3 {
            out[col * 3 + row] = m[row * 3 + col];
        }
    }
    out
}

fn mat3_apply(m: &[f32; 9], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|row| m[row] * v[0] + m[3 + row] * v[1] + m[6 + row] * v[2])
}

fn axis_angle_to_mat3(axis: [f32; 3], angle: f32) -> [f32; 9] {
    let [x, y, z] = axis;
    let c = angle.cos();
    let s = angle.sin();
    let ico = 1.0 - c;
    let nsi = [x * s, y * s, z * s];
    let n00 = (x * x) * ico;
    let n01 = (x * y) * ico;
    let n11 = (y * y) * ico;
    let n02 = (x * z) * ico;
    let n12 = (y * z) * ico;
    let n22 = (z * z) * ico;
    [
        n00 + c,
        n01 + nsi[2],
        n02 - nsi[1],
        n01 - nsi[2],
        n11 + c,
        n12 + nsi[0],
        n02 + nsi[1],
        n12 - nsi[0],
        n22 + c,
    ]
}

/// Blender's `vec_roll_to_mat3` for a bone direction and roll.
pub(super) fn vec_roll_to_mat3(vec: [f32; 3], roll: f32) -> [f32; 9] {
    let d = vec[0] * vec[0] + vec[1] * vec[1] + vec[2] * vec[2];
    if !(d > 1.0e-35_f32) || !d.is_finite() {
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    }
    let len = d.sqrt();
    let inv = 1.0 / len;
    let x = vec[0] * inv;
    let y = vec[1] * inv;
    let z = vec[2] * inv;
    const SAFE_THRESHOLD: f32 = 6.1e-3;
    const CRITICAL_THRESHOLD: f32 = 2.5e-4;
    const THRESHOLD_SQUARED: f32 = CRITICAL_THRESHOLD * CRITICAL_THRESHOLD;
    let mut theta = 1.0 + y;
    let theta_alt = x * x + z * z;
    let mut b = [0.0_f32; 9];
    if theta > SAFE_THRESHOLD || theta_alt > THRESHOLD_SQUARED {
        b[1] = -x;
        b[3] = x;
        b[4] = y;
        b[5] = z;
        b[7] = -z;
        if theta <= SAFE_THRESHOLD {
            theta = theta_alt * 0.5 + theta_alt * theta_alt * 0.125;
        }
        b[0] = 1.0 - x * x / theta;
        b[8] = 1.0 - z * z / theta;
        b[6] = -x * z / theta;
        b[2] = b[6];
    } else {
        b = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        b[0] = -1.0;
        b[4] = -1.0;
    }
    let r = axis_angle_to_mat3([x, y, z], roll);
    mat3_mul(&r, &b)
}

fn arm_mat_from(orientation: &[f32; 9], head: [f32; 3]) -> [f32; 16] {
    let mut out = [0.0_f32; 16];
    for col in 0..3 {
        for row in 0..3 {
            out[col * 4 + row] = orientation[col * 3 + row];
        }
    }
    out[12] = head[0];
    out[13] = head[1];
    out[14] = head[2];
    out[15] = 1.0;
    out
}

fn mat3_from_arm_mat(m: &[f32; 16]) -> [f32; 9] {
    [m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10]]
}

fn validate_bone_specs(bones: &[BoneSpec]) -> Result<(Vec<usize>, Vec<Option<usize>>)> {
    if bones.is_empty() {
        return Err(ShimError::value("armature needs at least one bone"));
    }
    let mut names = HashSet::with_capacity(bones.len());
    for (i, bone) in bones.iter().enumerate() {
        text_arg(&bone.name, MAX_TEXT, "bone name")?;
        if !names.insert(bone.name.as_str()) {
            return Err(ShimError::value(format!(
                "duplicate bone name {:?}",
                bone.name
            )));
        }
        for (label, v) in [
            ("bone head", bone.head),
            ("bone tail", bone.tail),
        ] {
            if !v.iter().all(|x| x.is_finite()) {
                return Err(ShimError::value(format!("non-finite {label} for {:?}", bone.name)));
            }
        }
        if !bone.roll.is_finite() {
            return Err(ShimError::value(format!(
                "non-finite bone roll for {:?}",
                bone.name
            )));
        }
        let d = [
            bone.tail[0] - bone.head[0],
            bone.tail[1] - bone.head[1],
            bone.tail[2] - bone.head[2],
        ];
        let length = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        if !length.is_finite() || length < 1e-6 {
            return Err(ShimError::value(format!(
                "zero-length bone {:?}",
                bone.name
            )));
        }
        if let Some(parent) = bone.parent {
            if parent >= bones.len() {
                return Err(ShimError::value(format!(
                    "bone {:?} has parent index {parent} out of range",
                    bone.name
                )));
            }
            if parent == i {
                return Err(ShimError::value(format!(
                    "bone {:?} is its own parent",
                    bone.name
                )));
            }
        }
    }
    let mut children = vec![Vec::new(); bones.len()];
    let mut roots = Vec::new();
    for (i, bone) in bones.iter().enumerate() {
        match bone.parent {
            Some(parent) => children[parent].push(i),
            None => roots.push(i),
        }
    }
    enum Step {
        Enter(usize),
        Exit(usize),
    }
    let mut order = Vec::with_capacity(bones.len());
    let mut state = vec![0u8; bones.len()];
    let mut stack: Vec<Step> = roots.iter().rev().map(|&r| Step::Enter(r)).collect();
    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(node) => {
                if state[node] != 0 {
                    return Err(ShimError::value(format!(
                        "bone parent cycle at {:?}",
                        bones[node].name
                    )));
                }
                state[node] = 1;
                order.push(node);
                stack.push(Step::Exit(node));
                for &child in children[node].iter().rev() {
                    stack.push(Step::Enter(child));
                }
            }
            Step::Exit(node) => state[node] = 2,
        }
    }
    if order.len() != bones.len() {
        return Err(ShimError::value("bone parent cycle"));
    }
    let mut new_index = vec![usize::MAX; bones.len()];
    for (new_i, &old_i) in order.iter().enumerate() {
        new_index[old_i] = new_i;
    }
    let mut parents = Vec::with_capacity(order.len());
    for &old_i in &order {
        let parent = bones[old_i].parent.map(|p| new_index[p]);
        parents.push(parent);
    }
    Ok((order, parents))
}

fn prepare_bone_specs<'a>(
    bones: &'a [BoneSpec],
    order: &[usize],
    parents: &[Option<usize>],
) -> Result<Vec<(&'a BoneSpec, Option<usize>, BoneRest)>> {
    let mut out: Vec<(&BoneSpec, Option<usize>, BoneRest)> = Vec::with_capacity(order.len());
    for (&index, &parent) in order.iter().zip(parents) {
        let bone = &bones[index];
        let parent_rest = parent.map(|i| {
            let (parent, _, rest) = &out[i];
            (parent.tail, rest.arm_mat, rest.length)
        });
        let rest = finalize_bone_rest(bone.head, bone.tail, bone.roll, parent_rest);
        if !rest.length.is_finite() || rest.length <= f32::EPSILON {
            return Err(ShimError::value(format!("bone '{}' has invalid length", bone.name)));
        }
        out.push((bone, parent, rest));
    }
    Ok(out)
}

fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0_f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let p0 = b[col * 4] * a[row];
            let p1 = b[col * 4 + 1] * a[4 + row];
            let p2 = b[col * 4 + 2] * a[8 + row];
            let p3 = b[col * 4 + 3] * a[12 + row];
            out[col * 4 + row] = (p0 + p1) + (p2 + p3);
        }
    }
    out
}

fn mat4_rigid_inverse(m: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0_f32; 16];
    for col in 0..3 {
        for row in 0..3 {
            out[col * 4 + row] = m[row * 4 + col];
        }
    }
    let t = [m[12], m[13], m[14]];
    for row in 0..3 {
        out[12 + row] = -(out[row] * t[0] + out[4 + row] * t[1] + out[8 + row] * t[2]);
    }
    out[15] = 1.0;
    out
}

fn bone_offset_matrix(bone_mat: &[f32; 9], head: [f32; 3], parent_length: f32) -> [f32; 16] {
    let mut out = [0.0_f32; 16];
    for col in 0..3 {
        for row in 0..3 {
            out[col * 4 + row] = bone_mat[col * 3 + row];
        }
    }
    out[12] = head[0];
    out[13] = head[1] + parent_length;
    out[14] = head[2];
    out[15] = 1.0;
    out
}

fn bone_arm_mat(
    bone_mat: &[f32; 9],
    head: [f32; 3],
    parent: Option<(&[f32; 16], f32)>,
) -> [f32; 16] {
    match parent {
        Some((parent_mat, parent_length)) => {
            mat4_mul(parent_mat, &bone_offset_matrix(bone_mat, head, parent_length))
        }
        None => arm_mat_from(bone_mat, head),
    }
}

struct BoneRest {
    head: [f32; 3],
    tail: [f32; 3],
    roll: f32,
    length: f32,
    bone_mat: [f32; 9],
    arm_mat: [f32; 16],
}

/// Blender's `armature_finalize_restpose`: edit-bone armature-space geometry to local
/// bone geometry and rest matrices, through the parent's rest matrix.
fn finalize_bone_rest(
    arm_head: [f32; 3],
    arm_tail: [f32; 3],
    arm_roll: f32,
    parent: Option<([f32; 3], [f32; 16], f32)>,
) -> BoneRest {
    let (head, tail) = if let Some((parent_tail, parent_mat, _)) = parent {
        let inverse = mat4_rigid_inverse(&parent_mat);
        let inv3 = mat3_from_arm_mat(&inverse);
        let to_local = |point: [f32; 3]| {
            mat3_apply(
                &inv3,
                [
                    point[0] - parent_tail[0],
                    point[1] - parent_tail[1],
                    point[2] - parent_tail[2],
                ],
            )
        };
        (to_local(arm_head), to_local(arm_tail))
    } else {
        (arm_head, arm_tail)
    };
    let local_vec = [tail[0] - head[0], tail[1] - head[1], tail[2] - head[2]];
    let length =
        (local_vec[0] * local_vec[0] + local_vec[1] * local_vec[1] + local_vec[2] * local_vec[2])
            .sqrt();
    let parent_mat = parent.map(|(_, mat, length)| (mat, length));
    let compose = |bone_mat: &[f32; 9]| {
        bone_arm_mat(
            bone_mat,
            head,
            parent_mat.as_ref().map(|(mat, length)| (mat, *length)),
        )
    };
    let bone_mat_zero = vec_roll_to_mat3(local_vec, 0.0);
    let arm_mat_zero = compose(&bone_mat_zero);
    let arm_vec = [
        arm_tail[0] - arm_head[0],
        arm_tail[1] - arm_head[1],
        arm_tail[2] - arm_head[2],
    ];
    let premat = if arm_vec[0] * arm_vec[0] + arm_vec[1] * arm_vec[1] + arm_vec[2] * arm_vec[2]
        > 1.0e-35_f32
    {
        vec_roll_to_mat3(arm_vec, arm_roll)
    } else {
        mat3_from_arm_mat(&arm_mat_zero)
    };
    let postmat = mat3_from_arm_mat(&arm_mat_zero);
    let difmat = mat3_mul(&mat3_transpose(&premat), &postmat);
    let roll = (-difmat[6]).atan2(difmat[8]);
    let bone_mat = vec_roll_to_mat3(local_vec, roll);
    let arm_mat = compose(&bone_mat);
    BoneRest {
        head,
        tail,
        roll,
        length,
        bone_mat,
        arm_mat,
    }
}

/// Socket type codes stored in `bNodeSocket.type`.
pub const SOCKET_FLOAT: i16 = 0;
pub const SOCKET_VECTOR: i16 = 1;
pub const SOCKET_RGBA: i16 = 2;
pub const SOCKET_SHADER: i16 = 3;
pub const SOCKET_BOOLEAN: i16 = 4;
pub const SOCKET_INT: i16 = 6;
pub const SOCKET_STRING: i16 = 7;
pub const SOCKET_OBJECT: i16 = 8;
pub const SOCKET_IMAGE: i16 = 9;
pub const SOCKET_GEOMETRY: i16 = 10;
pub const SOCKET_COLLECTION: i16 = 11;
pub const SOCKET_TEXTURE: i16 = 12;
pub const SOCKET_MATERIAL: i16 = 13;
pub const SOCKET_ROTATION: i16 = 14;
pub const SOCKET_MENU: i16 = 15;
pub const SOCKET_MATRIX: i16 = 16;
pub const SOCKET_BUNDLE: i16 = 17;
pub const SOCKET_CLOSURE: i16 = 18;
pub const SOCKET_INT_VECTOR: i16 = 24;


fn normalize_kind(kind: &str) -> String {
    kind.trim()
        .chars()
        .map(|ch| match ch {
            '-' | ' ' => '_',
            other => other.to_ascii_uppercase(),
        })
        .collect()
}

fn text_arg(value: &str, max: usize, what: &str) -> Result<()> {
    if value.is_empty() {
        return Err(ShimError::value(format!("empty {what}")));
    }
    if value.len() > max {
        return Err(ShimError::value(format!("{what} too long")));
    }
    if value.contains('\0') {
        return Err(ShimError::value(format!("NUL in {what}")));
    }
    Ok(())
}

fn fit_prefix(value: &str, max: usize) -> &str {
    if value.len() <= max {
        return value;
    }
    let mut end = max;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

pub(super) fn unique_child_name(base: &str, max: usize, existing: &[String]) -> String {
    unique_child_name_by(base, max, |candidate| existing.iter().any(|name| name == candidate))
}

fn unique_child_name_by(base: &str, max: usize, taken: impl Fn(&str) -> bool) -> String {
    let base = fit_prefix(base, max);
    if !taken(base) {
        return base.to_owned();
    }
    let (stem, mut number) = base
        .rsplit_once('.')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|(stem, suffix)| suffix.parse::<i32>().ok().map(|n| (stem, i64::from(n))))
        .unwrap_or((base, 0));
    loop {
        number += 1;
        let suffix = format!(".{number:03}");
        let keep = max.saturating_sub(suffix.len());
        let prefix = fit_prefix(stem, keep);
        let candidate = format!("{prefix}{suffix}");
        if !taken(&candidate) {
            return candidate;
        }
    }
}

pub(super) fn armature_bone_records(
    armature: ba_blend::Value<'_>,
) -> impl Iterator<Item = Result<ba_blend::Value<'_>>> {
    let mut next = armature.ptr("bonebase.first");
    let mut siblings = Vec::new();
    let mut seen = HashSet::new();
    std::iter::from_fn(move || loop {
        if next == 0 {
            next = siblings.pop()?;
        }
        let old = std::mem::take(&mut next);
        if !seen.insert(old) {
            continue;
        }
        let Some(record) = armature.local_get(old).filter(|record| record.ty() == "Bone") else {
            return Some(Err(ShimError::invalid("armature bone list contains an invalid record")));
        };
        let sibling = record.ptr("next");
        next = record.ptr("childbase.first");
        if next == 0 {
            next = sibling;
        } else if sibling != 0 {
            siblings.push(sibling);
        }
        return Some(Ok(record));
    })
}

fn finite3(values: [f32; 3], what: &str) -> Result<()> {
    if values.iter().all(|value| value.is_finite()) {
        Ok(())
    } else {
        Err(ShimError::value(format!("non-finite {what}")))
    }
}

fn legacy_node_type(idname: &str) -> i16 {
    match idname {
        "ShaderNodeRGB" => 101,
        "ShaderNodeValue" => 102,
        "ShaderNodeMixRGB" => 103,
        "ShaderNodeValToRGB" => 104,
        "ShaderNodeMath" => 115,
        "ShaderNodeVectorMath" => 116,
        "ShaderNodeGamma" => 120,
        "ShaderNodeHueSaturation" => 121,
        "ShaderNodeInvert" => 122,
        "ShaderNodeOutputMaterial" => 124,
        "ShaderNodeOutputWorld" => 125,
        "ShaderNodeMixShader" => 126,
        "ShaderNodeAddShader" => 127,
        "ShaderNodeBsdfDiffuse" => 128,
        "ShaderNodeAttribute" => 129,
        "ShaderNodeBackground" => 130,
        "ShaderNodeBsdfGlossy" | "ShaderNodeBsdfAnisotropic" => 131,
        "ShaderNodeBsdfGlass" => 132,
        "ShaderNodeEmission" => 133,
        "ShaderNodeBsdfTranslucent" => 137,
        "ShaderNodeBsdfTransparent" => 138,
        "ShaderNodeAmbientOcclusion" => 140,
        "ShaderNodeNewGeometry" => 141,
        "ShaderNodeVectorCurve" => 110,
        "ShaderNodeRGBCurve" => 111,
        "ShaderNodeFloatCurve" => 709,
        "ShaderNodeCameraData" => 114,
        "ShaderNodeTexImage" => 143,
        "ShaderNodeTexEnvironment" => 144,
        "ShaderNodeTexSky" => 145,
        "ShaderNodeTexGradient" => 146,
        "ShaderNodeTexVoronoi" => 147,
        "ShaderNodeTexWave" => 149,
        "ShaderNodeTexNoise" => 150,
        "ShaderNodeTexChecker" => 152,
        "ShaderNodeTexCoord" => 155,
        "ShaderNodeMapping" => 165,
        "ShaderNodeNormalMap" => 166,
        "ShaderNodeBump" => 170,
        "ShaderNodeBrightContrast" => 171,
        "ShaderNodeLightPath" => 172,
        "ShaderNodeFresnel" => 127,
        "ShaderNodeLayerWeight" => 174,
        "ShaderNodeObjectInfo" => 175,
        "ShaderNodeVolumeScatter" => 181,
        "ShaderNodeVolumeAbsorption" => 182,
        "ShaderNodeUVMap" => 187,
        "ShaderNodeBsdfPrincipled" => 193,
        "ShaderNodeVolumePrincipled" => 197,
        "ShaderNodeDisplacement" => 198,
        "ShaderNodeVectorDisplacement" => 199,
        "ShaderNodeBsdfRefraction" => 173,
        "ShaderNodeMapRange" => 702,
        "ShaderNodeVertexColor" => 706,
        "ShaderNodeMix" => 712,
        _ => 0,
    }
}

fn socket_type_from_idname(idname: &str) -> Result<i16> {
    match idname {
        "NodeSocketFloat"
        | "NodeSocketFloatFactor"
        | "NodeSocketFloatPercentage"
        | "NodeSocketFloatAngle"
        | "NodeSocketFloatDistance"
        | "NodeSocketFloatTime"
        | "NodeSocketFloatUnsigned" => return Ok(SOCKET_FLOAT),
        "NodeSocketVector"
        | "NodeSocketVectorXYZ"
        | "NodeSocketVectorDirection"
        | "NodeSocketVectorEuler"
        | "NodeSocketVectorTranslation"
        | "NodeSocketVectorVelocity"
        | "NodeSocketVectorAcceleration"
        | "NodeSocketVectorFactor" => return Ok(SOCKET_VECTOR),
        "NodeSocketColor" | "NodeSocketRGBA" => return Ok(SOCKET_RGBA),
        "NodeSocketShader" => return Ok(SOCKET_SHADER),
        "NodeSocketBool" | "NodeSocketBoolean" => return Ok(SOCKET_BOOLEAN),
        "NodeSocketInt"
        | "NodeSocketIntFactor"
        | "NodeSocketIntPercentage"
        | "NodeSocketIntUnsigned" => return Ok(SOCKET_INT),
        "NodeSocketString" => return Ok(SOCKET_STRING),
        "NodeSocketObject" => return Ok(SOCKET_OBJECT),
        "NodeSocketImage" => return Ok(SOCKET_IMAGE),
        "NodeSocketGeometry" => return Ok(SOCKET_GEOMETRY),
        "NodeSocketCollection" => return Ok(SOCKET_COLLECTION),
        "NodeSocketTexture" => return Ok(SOCKET_TEXTURE),
        "NodeSocketMaterial" => return Ok(SOCKET_MATERIAL),
        "NodeSocketRotation" => return Ok(SOCKET_ROTATION),
        "NodeSocketMenu" => return Ok(SOCKET_MENU),
        "NodeSocketMatrix" => return Ok(SOCKET_MATRIX),
        "NodeSocketBundle" => return Ok(SOCKET_BUNDLE),
        "NodeSocketClosure" => return Ok(SOCKET_CLOSURE),
        _ => {}
    }
    if idname.starts_with("NodeSocketFloat") {
        Ok(SOCKET_FLOAT)
    } else if idname.starts_with("NodeSocketIntVector") {
        Ok(SOCKET_INT_VECTOR)
    } else if idname.starts_with("NodeSocketInt") {
        Ok(SOCKET_INT)
    } else if idname.starts_with("NodeSocketBool") {
        Ok(SOCKET_BOOLEAN)
    } else if idname.starts_with("NodeSocketVector") {
        Ok(SOCKET_VECTOR)
    } else if idname.starts_with("NodeSocketColor") || idname.starts_with("NodeSocketRGBA") {
        Ok(SOCKET_RGBA)
    } else if idname.starts_with("NodeSocketShader") {
        Ok(SOCKET_SHADER)
    } else if idname.starts_with("NodeSocketString") {
        Ok(SOCKET_STRING)
    } else if idname.starts_with("NodeSocketObject") {
        Ok(SOCKET_OBJECT)
    } else if idname.starts_with("NodeSocketImage") {
        Ok(SOCKET_IMAGE)
    } else if idname.starts_with("NodeSocketGeometry") {
        Ok(SOCKET_GEOMETRY)
    } else if idname.starts_with("NodeSocketCollection") {
        Ok(SOCKET_COLLECTION)
    } else if idname.starts_with("NodeSocketTexture") {
        Ok(SOCKET_TEXTURE)
    } else if idname.starts_with("NodeSocketMaterial") {
        Ok(SOCKET_MATERIAL)
    } else if idname.starts_with("NodeSocketRotation") {
        Ok(SOCKET_ROTATION)
    } else if idname.starts_with("NodeSocketMenu") {
        Ok(SOCKET_MENU)
    } else if idname.starts_with("NodeSocketMatrix") {
        Ok(SOCKET_MATRIX)
    } else if idname.starts_with("NodeSocketBundle") {
        Ok(SOCKET_BUNDLE)
    } else if idname.starts_with("NodeSocketClosure") {
        Ok(SOCKET_CLOSURE)
    } else {
        Err(ShimError::unsupported(format!(
            "unsupported node socket idname {idname:?}"
        )))
    }
}

fn socket_default_type(socket_type: i16) -> Option<&'static str> {
    match socket_type {
        SOCKET_FLOAT => Some("bNodeSocketValueFloat"),
        SOCKET_VECTOR => Some("bNodeSocketValueVector"),
        SOCKET_RGBA => Some("bNodeSocketValueRGBA"),
        SOCKET_BOOLEAN => Some("bNodeSocketValueBoolean"),
        SOCKET_INT => Some("bNodeSocketValueInt"),
        SOCKET_STRING => Some("bNodeSocketValueString"),
        SOCKET_OBJECT => Some("bNodeSocketValueObject"),
        SOCKET_IMAGE => Some("bNodeSocketValueImage"),
        SOCKET_COLLECTION => Some("bNodeSocketValueCollection"),
        SOCKET_TEXTURE => Some("bNodeSocketValueTexture"),
        SOCKET_MATERIAL => Some("bNodeSocketValueMaterial"),
        SOCKET_ROTATION => Some("bNodeSocketValueRotation"),
        SOCKET_MENU => Some("bNodeSocketValueMenu"),
        _ => None,
    }
}

fn init_socket_value(e: &mut Edit<'_>, key: Key, socket_type: i16) -> Result<()> {
    match socket_type {
        SOCKET_FLOAT => {
            e.int(key, "subtype", 0)?;
            e.floats(key, "value", &[0.0_f32])?;
            e.floats(key, "min", &[f32::MIN])?;
            e.floats(key, "max", &[f32::MAX])?;
        }
        SOCKET_INT => {
            e.int(key, "subtype", 0)?;
            e.int(key, "value", 0)?;
            e.int(key, "min", i64::from(i32::MIN))?;
            e.int(key, "max", i64::from(i32::MAX))?;
        }
        SOCKET_BOOLEAN => {
            e.int(key, "value", 0)?;
        }
        SOCKET_VECTOR => {
            e.int(key, "subtype", 0)?;
            if field_size(e, "bNodeSocketValueVector", "value") == Some(12) {
                e.floats(key, "value", &[0.0_f32; 3])?;
            } else {
                e.floats(key, "value", &[0.0_f32; 4])?;
            }
            floats_if(e, key, "bNodeSocketValueVector", "min", &[f32::MIN])?;
            floats_if(e, key, "bNodeSocketValueVector", "max", &[f32::MAX])?;
            int_if(e, key, "bNodeSocketValueVector", "dimensions", 3)?;
        }
        SOCKET_RGBA => {
            e.floats(key, "value", &[0.0_f32, 0.0, 0.0, 1.0])?;
        }
        SOCKET_STRING => {
            e.int(key, "subtype", 0)?;
            e.string(key, "value", "")?;
        }
        SOCKET_ROTATION => {
            e.floats(key, "value_euler", &[0.0_f32; 3])?;
        }
        SOCKET_MENU => {
            e.int(key, "value", 0)?;
        }
        SOCKET_OBJECT | SOCKET_IMAGE | SOCKET_COLLECTION | SOCKET_TEXTURE | SOCKET_MATERIAL => {}
        _ => {}
    }
    Ok(())
}


#[derive(Clone, Copy)]
struct LinkInfo {
    key: Key,
    fromnode: u64,
    tonode: u64,
    fromsock: u64,
    tosock: u64,
}

struct SocketUpdate {
    key: Key,
    link: Option<u64>,
    flag: i64,
}

struct NodeRemovalPlan {
    tree: Key,
    links: Vec<Key>,
    sockets: Vec<(Key, &'static str, Key)>,
    nodes: Vec<Key>,
    data_delete: Vec<Key>,
    socket_updates: Vec<SocketUpdate>,
}

/// Marks a node tree or master collection that lives inside its owner.
pub(super) const ID_FLAG_EMBEDDED_DATA: i64 = 1 << 10;

impl NativeEngine {
    fn tree_link_infos(&self, tree: Handle) -> Result<Vec<LinkInfo>> {
        let mut infos = Vec::new();
        for handle in self.collection_items(tree, "links")? {
            let value = self.value(handle)?;
            if value.ty() != "bNodeLink" {
                return Err(ShimError::invalid("tree links contain a non-link record"));
            }
            infos.push(LinkInfo {
                key: handle.key,
                fromnode: value.ptr("fromnode"),
                tonode: value.ptr("tonode"),
                fromsock: value.ptr("fromsock"),
                tosock: value.ptr("tosock"),
            });
        }
        Ok(infos)
    }

    fn socket_updates_for_removed_links(
        &self,
        tree: Handle,
        infos: &[LinkInfo],
        removed: &HashSet<Key>,
        removed_sockets: &HashSet<Key>,
    ) -> Result<Vec<SocketUpdate>> {
        let owner = tree.key.owner;
        let mut remaining_first: HashMap<Key, u64> = HashMap::new();
        let mut affected: HashSet<Key> = HashSet::new();
        for info in infos {
            if removed.contains(&info.key) {
                for old in [info.fromsock, info.tosock] {
                    if old == 0 {
                        continue;
                    }
                    let key = Key::data(owner, old);
                    if !removed_sockets.contains(&key) {
                        affected.insert(key);
                    }
                }
            } else {
                for old in [info.fromsock, info.tosock] {
                    if old == 0 {
                        continue;
                    }
                    let key = Key::data(owner, old);
                    remaining_first.entry(key).or_insert(info.key.old);
                }
            }
        }
        let mut updates = Vec::new();
        for key in affected {
            let Ok(handle) = self.handle(key) else {
                continue;
            };
            let value = self.value(handle)?;
            if value.ty() != "bNodeSocket" {
                continue;
            }
            let old_link = value.ptr("link");
            let old_flag = value.int("flag");
            let replacement = remaining_first.get(&key).copied().unwrap_or(0);
            let flag = if replacement != 0 {
                old_flag | SOCK_IS_LINKED
            } else {
                old_flag & !SOCK_IS_LINKED
            };
            updates.push(SocketUpdate {
                key,
                link: (old_link != 0).then_some(replacement),
                flag,
            });
        }
        Ok(updates)
    }

    fn node_removal_plan(
        &self,
        tree: Handle,
        nodes: &[Handle],
        remove_all_links: bool,
    ) -> Result<NodeRemovalPlan> {
        let owner = tree.key.owner;
        let mut node_keys = Vec::with_capacity(nodes.len());
        let node_set: HashSet<Key> = nodes.iter().map(|node| node.key).collect();
        let mut sockets = Vec::new();
        let mut socket_set = HashSet::new();
        let mut data_delete = HashSet::new();
        for &node in nodes {
            let value = self.value(node)?;
            if value.ty() != "bNode" {
                return Err(ShimError::invalid("expected a node"));
            }
            node_keys.push(node.key);
            let storage = value.ptr("storage");
            if storage != 0 {
                data_delete.insert(Key::data(owner, storage));
            }
            for list in ["inputs", "outputs"] {
                for socket in self.collection_items(node, list)? {
                    let socket_value = self.value(socket)?;
                    if socket_value.ty() != "bNodeSocket" {
                        return Err(ShimError::invalid(
                            "node socket list contains a non-socket record",
                        ));
                    }
                    let default_value = socket_value.ptr("default_value");
                    if default_value != 0 {
                        data_delete.insert(Key::data(owner, default_value));
                    }
                    sockets.push((node.key, list, socket.key));
                    socket_set.insert(socket.key);
                }
            }
        }
        let infos = self.tree_link_infos(tree)?;
        let mut removed_links = HashSet::new();
        for info in &infos {
            let from_node = Key::data(owner, info.fromnode);
            let to_node = Key::data(owner, info.tonode);
            let from_sock = Key::data(owner, info.fromsock);
            let to_sock = Key::data(owner, info.tosock);
            if remove_all_links
                || node_set.contains(&from_node)
                || node_set.contains(&to_node)
                || socket_set.contains(&from_sock)
                || socket_set.contains(&to_sock)
            {
                removed_links.insert(info.key);
            }
        }
        let socket_updates =
            self.socket_updates_for_removed_links(tree, &infos, &removed_links, &socket_set)?;
        Ok(NodeRemovalPlan {
            tree: tree.key,
            links: removed_links.into_iter().collect(),
            sockets,
            nodes: node_keys,
            data_delete: data_delete.into_iter().collect(),
            socket_updates,
        })
    }

    fn collect_bone_tree(&self, armature: Handle) -> Result<Vec<Handle>> {
        let value = self.value(armature)?;
        if value.ty() != "bArmature" {
            return Err(ShimError::invalid("expected an armature"));
        }
        armature_bone_records(value)
            .map(|bone| self.handle(Key::data(armature.owner(), bone?.old())))
            .collect()
    }

    /// List an object's modifier records in ListBase order.
    pub fn modifiers(&self, object: Handle) -> Result<Vec<Handle>> {
        if self.value(object)?.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        self.collection_items(object, "modifiers")
    }

    /// Find a modifier on an object by its (unique) name.
    pub fn find_modifier(&self, object: Handle, name: &str) -> Result<Handle> {
        for handle in self.modifiers(object)? {
            if self.value(handle)?.string("modifier.name") == name {
                return Ok(handle);
            }
        }
        Err(ShimError::missing(format!("modifier {name:?}")))
    }

    /// Return the canonical modifier kind name for a modifier record.
    pub fn modifier_kind(&self, modifier: Handle) -> Result<&'static str> {
        let value = self.value(modifier)?;
        let base = value
            .field("modifier")
            .ok_or_else(|| ShimError::invalid("expected a modifier record"))?;
        Ok(modifiers::kind_name(base.int("type") as i32))
    }

    /// Create a real SDNA modifier record under an object and append it to
    /// `Object.modifiers`. Names are made unique within the object.
    pub fn create_modifier(&mut self, object: Handle, kind: &str, name: &str) -> Result<Handle> {
        self.create_modifier_record(object, kind, name, true)
    }

    pub(super) fn create_modifier_record(&mut self, object: Handle, kind: &str, name: &str, initialize: bool) -> Result<Handle> {
        let spec = modifiers::spec(kind)?;
        text_arg(name, MAX_TEXT, "modifier name")?;
        if self.value(object)?.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        self.writable(object)?;
        let owner = object.key.owner;
        let object_key = object.key;
        let name = name.to_owned();
        let key = self.edit(move |e| {
            let existing: Vec<String> = e
                .value(object_key)?
                .list("modifiers")
                .map(|item| item.string("modifier.name").to_owned())
                .collect();
            let unique = unique_child_name(&name, MAX_TEXT, &existing);
            let item = e.add(owner, spec.ty, 1)?;
            e.string(item, "modifier.name", &unique)?;
            e.int(item, "modifier.type", i64::from(spec.id))?;
            e.int(item, "modifier.mode", 3)?;
            e.int(item, "modifier.flag", 0)?;
            if initialize {
                modifiers::init(e, item, spec.id)?;
                if spec.ty == "ParticleSystemModifierData" {
                    particles::attach(e, object_key, item, &unique)?;
                } else if spec.ty == "CollisionModifierData" {
                    let old = e.value(object_key)?.ptr("pd");
                    let field = if old == 0 { particles::allocate_field(e, object_key)? } else { Key::data(owner, old) };
                    e.int(field, "deflect", 1)?;
                } else if spec.ty == "SoftbodyModifierData" {
                    physics_modifiers::soft_body(e, object_key)?;
                }
            }
            e.push(object_key, "modifiers", item)?;
            Ok(item)
        })?;
        self.handle(key)
    }

    /// Unlink and delete one modifier record from an object.
    pub fn remove_modifier(&mut self, object: Handle, modifier: Handle) -> Result<()> {
        if self.value(object)?.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        self.writable(object)?;
        if self.kind(modifier)? != Kind::Modifier {
            return Err(ShimError::invalid("expected a modifier"));
        }
        if !self
            .collection_items(object, "modifiers")?
            .iter()
            .any(|handle| handle.key == modifier.key)
        {
            return Err(ShimError::missing("modifier is not on this object"));
        }
        let object_key = object.key;
        let modifier_key = modifier.key;
        self.edit(move |e| {
            match e.value(modifier_key)?.ty() {
                "ParticleSystemModifierData" => particles::detach(e, object_key, modifier_key)?,
                "CollisionModifierData" => {
                    let old = e.value(object_key)?.ptr("pd");
                    if old != 0 { e.int(Key::data(object_key.owner, old), "deflect", 0)?; }
                }
                ty if ty.starts_with("GreasePencil") => modifiers::free_grease_data(e, modifier_key)?,
                _ => physics_modifiers::free(e, object_key, modifier_key)?,
            }
            e.unlink(object_key, "modifiers", modifier_key)?;
            e.delete(modifier_key)
        })
    }

    /// List an Object's or pose channel's constraint records.
    pub fn constraints(&self, owner: Handle) -> Result<Vec<Handle>> {
        let ty = self.value(owner)?.ty();
        if !matches!(ty, "Object" | "bPoseChannel") {
            return Err(ShimError::invalid("expected an Object or pose channel"));
        }
        self.collection_items(owner, "constraints")
    }

    /// Find a constraint on an Object or pose channel by name.
    pub fn find_constraint(&self, owner: Handle, name: &str) -> Result<Handle> {
        for handle in self.constraints(owner)? {
            if self.value(handle)?.string("name") == name {
                return Ok(handle);
            }
        }
        Err(ShimError::missing(format!("constraint {name:?}")))
    }

    /// Return the canonical constraint kind name.
    pub fn constraint_kind(&self, constraint: Handle) -> Result<&'static str> {
        let value = self.value(constraint)?;
        if value.ty() != "bConstraint" {
            return Err(ShimError::invalid("expected a constraint"));
        }
        Ok(animation::kind_name(value.int("type") as i32))
    }

    /// Create a constraint and its real typed data block under an Object or
    /// pose channel. Names are made unique within the owner.
    pub fn create_constraint(
        &mut self,
        owner_handle: Handle,
        kind: &str,
        name: &str,
    ) -> Result<Handle> {
        let spec = animation::spec(kind)?;
        text_arg(name, MAX_TEXT, "constraint name")?;
        let owner_ty = self.value(owner_handle)?.ty();
        if !matches!(owner_ty, "Object" | "bPoseChannel") {
            return Err(ShimError::invalid("expected an Object or pose channel"));
        }
        self.writable(owner_handle)?;
        let is_pose = owner_ty == "bPoseChannel";
        let id_owner = owner_handle.key.owner;
        let owner_key = owner_handle.key;
        let name = name.to_owned();
        let key = self.edit(move |e| {
            let existing: Vec<String> = e
                .value(owner_key)?
                .list("constraints")
                .map(|item| item.string("name").to_owned())
                .collect();
            let unique = unique_child_name(&name, MAX_TEXT, &existing);
            let old_constraints: Vec<Key> = e
                .value(owner_key)?
                .list("constraints")
                .map(|item| Key::data(id_owner, item.old()))
                .collect();
            for item in old_constraints {
                let flag = e.value(item)?.int("flag");
                e.int(item, "flag", flag & !16)?;
            }
            let constraint = e.add(id_owner, "bConstraint", 1)?;
            let data = e.add(id_owner, spec.ty, 1)?;
            e.ptr(constraint, "data", data.old)?;
            e.int(constraint, "type", i64::from(spec.id))?;
            e.int(constraint, "flag", 16)?;
            e.int(constraint, "ownspace", 0)?;
            e.int(constraint, "tarspace", 0)?;
            e.int(
                constraint,
                "ui_expand_flag",
                if matches!(spec.id, 12 | 22) { 7 } else { 1 },
            )?;
            e.floats(constraint, "enforce", &[1.0_f32])?;
            e.floats(constraint, "headtail", &[0.0_f32])?;
            e.string(constraint, "name", &unique)?;
            animation::init(e, data, spec.id)?;
            // Blender starts these two on a bone in the space they are usually used in.
            match spec.id {
                1 if is_pose => e.int(constraint, "ownspace", 2)?,
                12 if is_pose => {
                    e.int(constraint, "ownspace", 1)?;
                    e.int(data, "mix_mode", 5)?;
                }
                _ => {}
            }
            e.push(owner_key, "constraints", constraint)?;
            Ok(constraint)
        })?;
        self.doc.stretch_unmeasured |= is_pose && spec.id == 15;
        self.handle(key)
    }

    /// Whether the typed data has the standard object target pointer.
    pub fn constraint_accepts_target(&self, constraint: Handle) -> Result<bool> {
        let value = self.value(constraint)?;
        Ok(super::paths::constraint_target_field(value, "target").is_some())
    }

    pub fn set_active_object_constraint(&mut self, object: Handle, constraint: Handle) -> Result<()> {
        self.writable(object)?;
        let constraints = self.constraints(object)?;
        if !constraints.contains(&constraint) { return Err(ShimError::missing("constraint is not on this object")); }
        self.edit(|e| {
            for item in constraints {
                let flag = e.value(item.key)?.int("flag");
                e.int(item.key, "flag", (flag & !16) | if item == constraint { 16 } else { 0 })?;
            }
            Ok(())
        })
    }

    /// Fix where the owner of a Child Of constraint stands to its target: `inverse` is the
    /// inverse of the target's matrix, columns first. The constraint no longer asks for it.
    pub fn child_of_set_inverse(&mut self, constraint: Handle, inverse: [f32; 16]) -> Result<()> {
        const CHILDOF_SET_INVERSE: i64 = 1 << 9;
        let value = self.value(constraint)?;
        let data = value
            .follow("data")
            .filter(|data| value.ty() == "bConstraint" && data.ty() == "bChildOfConstraint")
            .ok_or_else(|| ShimError::invalid("expected a Child Of constraint"))?;
        let flag = data.int("flag") & !CHILDOF_SET_INVERSE;
        let key = Key::data(constraint.key.owner, data.old());
        self.writable(constraint)?;
        self.edit(move |e| {
            e.floats(key, "invmat", &inverse)?;
            e.int(key, "flag", flag)
        })
    }

    /// Unlink and delete a constraint and its typed data block.
    pub fn remove_constraint(&mut self, owner_handle: Handle, constraint: Handle) -> Result<()> {
        let owner_ty = self.value(owner_handle)?.ty();
        if !matches!(owner_ty, "Object" | "bPoseChannel") {
            return Err(ShimError::invalid("expected an Object or pose channel"));
        }
        self.writable(owner_handle)?;
        let value = self.value(constraint)?;
        if value.ty() != "bConstraint" {
            return Err(ShimError::invalid("expected a constraint"));
        }
        let data_old = value.ptr("data");
        if !self
            .collection_items(owner_handle, "constraints")?
            .iter()
            .any(|handle| handle.key == constraint.key)
        {
            return Err(ShimError::missing("constraint is not on this owner"));
        }
        let owner_key = owner_handle.key;
        let constraint_key = constraint.key;
        let id_owner = owner_handle.key.owner;
        self.edit(move |e| {
            e.unlink(owner_key, "constraints", constraint_key)?;
            if data_old != 0 {
                let data_key = Key::data(id_owner, data_old);
                if e.bytes(data_key).is_ok() {
                    animation::delete_constraint_children(e, data_key)?;
                    e.delete(data_key)?;
                }
            }
            e.delete(constraint_key)
        })
    }

    /// Ensure an Object has an allocated `SoftBody` (`Object.soft`) with Blender defaults.
    pub fn ensure_object_softbody(&mut self, object: Handle) -> Result<Handle> {
        if self.value(object)?.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        self.writable(object)?;
        if let Some(existing) = self.ptr(object, "soft_body")? {
            return Ok(existing);
        }
        let sb_key = self.edit(|e| physics_modifiers::soft_body(e, object.key))?;
        self.handle(sb_key)
    }

    /// Return the owner's embedded node tree, if present.
    pub fn node_tree(&self, owner: Handle) -> Result<Option<Handle>> {
        let ty = self.value(owner)?.ty();
        if !matches!(ty, "Material" | "World" | "Lamp" | "Scene" | "FreestyleLineStyle") {
            return Err(ShimError::invalid("expected a Material, World, Light, Scene or Line Style"));
        }
        self.ptr(owner, "nodetree")
    }

    /// Create and enable the owner's embedded `bNodeTree`.
    pub fn create_node_tree(&mut self, owner: Handle, name: &str) -> Result<Handle> {
        text_arg(name, 255, "node tree name")?;
        let owner_ty = self.value(owner)?.ty();
        if !matches!(owner_ty, "Material" | "World" | "Lamp" | "Scene" | "FreestyleLineStyle") {
            return Err(ShimError::invalid("expected a Material, World, Light, Scene or Line Style"));
        }
        let is_scene = owner_ty == "Scene";
        let has_use_nodes = self.value(owner)?.field("use_nodes").is_some();
        self.writable(owner)?;
        if self.value(owner)?.ptr("nodetree") != 0 {
            return Err(ShimError::value("owner already has a node tree"));
        }
        let id_owner = owner.key.owner;
        let owner_key = owner.key;
        let owner_old = owner.key.old;
        let full_name = format!("NT{name}");
        let (tree_idname, tree_type) = if is_scene {
            ("CompositorNodeTree", 1)
        } else {
            ("ShaderNodeTree", 0)
        };
        let key = self.edit(move |e| {
            let tree = e.add(id_owner, "bNodeTree", 1)?;
            e.string(tree, "id.name", &full_name)?;
            e.int(tree, "id.flag", 1024)?;
            e.int(tree, "id.us", 1)?;
            e.int(tree, "id.flag", ID_FLAG_EMBEDDED_DATA)?;
            e.string(tree, "idname", tree_idname)?;
            e.int(tree, "type", tree_type)?;
            int_if(e, tree, "bNodeTree", "next_node_identifier_seed", 1)?;
            int_if(e, tree, "bNodeTree", "default_group_node_width", 140)?;
            ptr_if(e, tree, "bNodeTree", "owner_id", owner_old)?;
            e.ptr(owner_key, "nodetree", tree.old)?;
            if has_use_nodes { e.int(owner_key, "use_nodes", 1)?; }
            Ok(tree)
        })?;
        self.handle(key)
    }

    pub(super) fn initialize_light_nodes(&mut self, light: Handle) -> Result<()> {
        let tree = self.create_node_tree(light, "Shader Nodetree")?;
        let emission = self.create_node_at(tree, "ShaderNodeEmission", "Emission", [-200., 100.])?;
        let output = self.create_node_at(tree, "ShaderNodeOutputLight", "Light Output", [200., 100.])?;
        self.populate_stock_node_sockets(tree, emission)?;
        self.populate_stock_node_sockets(tree, output)?;
        self.create_link(tree, emission, self.outputs(emission)?[0], output, self.inputs(output)?[0])?;
        self.node_tree_active_set(tree, Some(output))
    }

    pub(super) fn enable_linestyle_nodes(&mut self, style: Handle) -> Result<()> {
        self.writable(style)?;
        if self.node_tree(style)?.is_some() {
            return self.edit(|e| e.int(style.key, "use_nodes", 1));
        }
        self.transaction(|e| {
            let tree = e.create_node_tree(style, "stroke_shader")?;
            let uv = e.create_node_at(tree, "ShaderNodeUVAlongStroke", "UV Along Stroke", [-200., 100.])?;
            let texture = e.create_node_at(tree, "ShaderNodeTexImage", "Image Texture", [0., 100.])?;
            let output = e.create_node_at(tree, "ShaderNodeOutputLineStyle", "Line Style Output", [300., 100.])?;
            for node in [uv, texture, output] {
                e.populate_stock_node_sockets(tree, node)?;
            }
            e.create_link(tree, uv, e.outputs(uv)?[0], texture, e.inputs(texture)?[0])?;
            e.create_link(tree, texture, e.outputs(texture)?[0], output, e.inputs(output)?[0])?;
            e.edit(|edit| {
                let flag = edit.value(texture.key)?.int("flag");
                edit.int(texture.key, "flag", flag | (1 << 4) | (1 << 14))
            })
        })
    }

    /// Return an existing embedded tree or create one when absent.
    pub fn ensure_node_tree(&mut self, owner: Handle, name: &str) -> Result<Handle> {
        if let Some(tree) = self.node_tree(owner)? {
            return Ok(tree);
        }
        self.create_node_tree(owner, name)
    }

    /// Create a shader, compositor, texture, or geometry node group.
    pub fn create_node_group(&mut self, name: &str, tree_idname: &str) -> Result<Handle> {
        let tree_type = match tree_idname {
            "ShaderNodeTree" => 0,
            "CompositorNodeTree" => 1,
            "TextureNodeTree" => 2,
            "GeometryNodeTree" => 3,
            _ => {
                return Err(ShimError::unsupported(format!(
                    "unsupported node tree type {tree_idname:?}"
                )));
            }
        };
        let tree = self.create(Kind::ShaderNodeTree, name)?;
        if tree_type != 0 {
            let key = tree.key;
            let idname = tree_idname.to_owned();
            self.edit(move |e| {
                e.string(key, "idname", &idname)?;
                e.int(key, "type", tree_type)?;
                Ok(())
            })?;
        }
        Ok(tree)
    }

    /// List a tree's nodes in ListBase order.
    pub fn nodes(&self, tree: Handle) -> Result<Vec<Handle>> {
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        self.collection_items(tree, "nodes")
    }

    /// List a tree's links in ListBase order.
    pub fn links(&self, tree: Handle) -> Result<Vec<Handle>> {
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        self.collection_items(tree, "links")
    }

    /// Find a node by name (or user label).
    pub fn find_node(&self, tree: Handle, name: &str) -> Result<Handle> {
        for handle in self.nodes(tree)? {
            let value = self.value(handle)?;
            if value.string("name") == name || value.string("label") == name {
                return Ok(handle);
            }
        }
        Err(ShimError::missing(format!("node {name:?}")))
    }

    /// List a node's input sockets.
    pub fn inputs(&self, node: Handle) -> Result<Vec<Handle>> {
        if self.value(node)?.ty() != "bNode" {
            return Err(ShimError::invalid("expected a node"));
        }
        self.collection_items(node, "inputs")
    }

    /// List a node's output sockets.
    pub fn outputs(&self, node: Handle) -> Result<Vec<Handle>> {
        if self.value(node)?.ty() != "bNode" {
            return Err(ShimError::invalid("expected a node"));
        }
        self.collection_items(node, "outputs")
    }

    /// List all sockets of a node: inputs first, then outputs.
    pub fn sockets(&self, node: Handle) -> Result<Vec<Handle>> {
        let mut all = self.inputs(node)?;
        all.extend(self.outputs(node)?);
        Ok(all)
    }

    /// Find a socket on a node by identifier, display name, or idname.
    pub fn find_socket(&self, node: Handle, name: &str) -> Result<Handle> {
        for handle in self.sockets(node)? {
            let value = self.value(handle)?;
            if value.string("identifier") == name
                || value.string("name") == name
                || value.string("idname") == name
            {
                return Ok(handle);
            }
        }
        Err(ShimError::missing(format!("socket {name:?}")))
    }

    /// Create a node record in a tree, at the origin.
    pub fn create_node(&mut self, tree: Handle, idname: &str, name: &str) -> Result<Handle> {
        self.create_node_at(tree, idname, name, [0.0, 0.0])
    }

    /// Create a node record at a UI location. The node name is made unique in
    /// the tree and its identifier is allocated monotonically.
    pub fn create_node_at(
        &mut self,
        tree: Handle,
        idname: &str,
        name: &str,
        location: [f32; 2],
    ) -> Result<Handle> {
        text_arg(idname, MAX_TEXT, "node idname")?;
        text_arg(name, MAX_TEXT, "node name")?;
        if !location.iter().all(|value| value.is_finite()) {
            return Err(ShimError::value("non-finite node location"));
        }
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        self.writable(tree)?;
        let owner = tree.key.owner;
        let tree_key = tree.key;
        let idname = idname.to_owned();
        let name = name.to_owned();
        let key = self.edit(move |e| {
            let view = e.value(tree_key)?;
            let mut existing = Vec::new();
            let mut max_identifier = 0i64;
            let mut count = 0i64;
            let has_seed = view.field("next_node_identifier_seed").is_some();
            let mut has_group_output = false;
            for item in view.list("nodes") {
                has_group_output |= item.string("idname") == "NodeGroupOutput";
                existing.push(item.string("name").to_owned());
                max_identifier = max_identifier.max(item.int("identifier"));
                count += 1;
            }
            if max_identifier >= i64::from(i32::MAX) {
                return Err(ShimError::range("node identifier space exhausted"));
            }
            let unique = unique_child_name(&name, MAX_TEXT, &existing);
            let identifier = max_identifier.saturating_add(1).max(1);
            let node = e.add(owner, "bNode", 1)?;
            e.string(node, "name", &unique)?;
            e.string(node, "idname", &idname)?;
            int_if(e, node, "bNode", "identifier", identifier)?;
            let flag = if idname.starts_with("ShaderNodeOutput")
                || (idname == "NodeGroupOutput" && !has_group_output
                    && view.string("idname") != "TextureNodeTree")
            {
                NODE_FLAG_OUTPUT
            } else {
                NODE_FLAG_DEFAULT
            };
            e.int(node, "flag", flag)?;
            int_if(e, node, "bNode", "ui_order", count)?;
            let (c1, c2) = match idname.as_str() {
                "ShaderNodeBsdfPrincipled" => (4, 6),
                "ShaderNodeBsdfGlass" | "ShaderNodeBsdfAnisotropic" | "ShaderNodeBsdfGlossy" => {
                    (4, 0)
                }
                "ShaderNodeBsdfMetallic" => (4, 1),
                "ShaderNodeBsdfSheen" | "ShaderNodeDisplacement" => (1, 0),
                "ShaderNodeSubsurfaceScattering" => (6, 0),
                "ShaderNodeAmbientOcclusion" => (16, 0),
                "ShaderNodeBevel" => (4, 0),
                "ShaderNodeTexWhiteNoise" => (3, 0),
                "ShaderNodeBsdfRefraction" => (0, 0),
                _ => (0, 0),
            };
            e.int(node, "custom1", c1)?;
            e.int(node, "custom2", c2)?;
            floats_if(e, node, "bNode", "location", &location)?;
            floats_if(e, node, "bNode", "locx", &[location[0]])?;
            floats_if(e, node, "bNode", "locy", &[location[1]])?;
            let tree_type = view.string("idname");
            let width = if matches!(idname.as_str(), "NodeGroupInput" | "NodeGroupOutput") {
                140.0
            } else if tree_type == "ShaderNodeTree" {
                match idname.as_str() {
                    "ShaderNodeBsdfHairPrincipled" | "ShaderNodeBsdfMetallic"
                    | "ShaderNodeBsdfPrincipled" | "ShaderNodeFloatCurve"
                    | "ShaderNodeRGBCurve" | "ShaderNodeTexEnvironment" | "ShaderNodeTexImage"
                    | "ShaderNodeValToRGB" | "ShaderNodeVectorCurve"
                    | "ShaderNodeVolumeCoefficients" | "ShaderNodeVolumePrincipled" => 240.0,
                    "ShaderNodeTexBrick" => 180.0,
                    "ShaderNodeBlackbody" | "ShaderNodeBsdfAnisotropic" | "ShaderNodeBsdfDiffuse"
                    | "ShaderNodeBsdfGlass" | "ShaderNodeBsdfHair" | "ShaderNodeBsdfRefraction"
                    | "ShaderNodeBsdfToon" | "ShaderNodeHueSaturation" | "ShaderNodeLightFalloff"
                    | "ShaderNodeNormalMap" | "ShaderNodeSubsurfaceScattering"
                    | "ShaderNodeTangent" | "ShaderNodeTexNoise" | "ShaderNodeTexSky"
                    | "ShaderNodeTexVoronoi" | "ShaderNodeTexWave" | "ShaderNodeUVMap"
                    | "ShaderNodeVolumeScatter" | "ShaderNodeWavelength" => 160.0,
                    _ => 140.0,
                }
            } else {
                160.0
            };
            e.floats(node, "width", &[width])?;
            e.floats(node, "height", &[100.0_f32])?;
            e.floats(node, "color", &[0.608_f32, 0.608, 0.608])?;
            if has_seed {
                e.int(
                    tree_key,
                    "next_node_identifier_seed",
                    identifier.saturating_add(1).min(i64::from(i32::MAX)),
                )?;
            }
            if tree_type == "GeometryNodeTree" && Self::geometry_node_name(&idname).is_some() {
                if idname.starts_with("GeometryNode") || idname.starts_with("FunctionNode") {
                    geometry::init_node(e, node, &idname)?;
                }
            } else if !super::generated_rna::init_node(e, node, tree_type, &idname, flag)? {
                if tree_type == "GeometryNodeTree" {
                    return Err(ShimError::rna_type(format!("node type {idname:?} is not registered for {tree_type}")));
                }
                e.int(node, "type", i64::from(legacy_node_type(&idname)))?;
            }
            super::generated_rna::init_node_resource(e, node, tree_type, &idname)?;
            e.push(tree_key, "nodes", node)?;
            Ok(node)
        })?;
        self.handle(key)
    }

    /// Create a typed node socket. The type code must be one of the
    /// `SOCKET_*` constants. The identifier is made unique on the node.
    pub fn create_socket_typed(
        &mut self,
        node: Handle,
        input: bool,
        socket_type: i16,
        idname: &str,
        identifier: &str,
        name: &str,
    ) -> Result<Handle> {
        if (!(0..=SOCKET_CLOSURE).contains(&socket_type) && socket_type != SOCKET_INT_VECTOR) || socket_type == 5 {
            return Err(ShimError::value(format!(
                "invalid socket type {socket_type}"
            )));
        }
        text_arg(idname, MAX_TEXT, "socket idname")?;
        text_arg(identifier, MAX_TEXT, "socket identifier")?;
        text_arg(name, MAX_TEXT, "socket name")?;
        if self.value(node)?.ty() != "bNode" {
            return Err(ShimError::invalid("expected a node"));
        }
        self.writable(node)?;
        let owner = node.key.owner;
        let node_key = node.key;
        let idname = idname.to_owned();
        let identifier = identifier.to_owned();
        let name = name.to_owned();
        let list = if input { "inputs" } else { "outputs" };
        let key = self.edit(move |e| {
            let view = e.value(node_key)?;
            let mut existing = Vec::new();
            for item in view.list(list) {
                existing.push(item.string("identifier").to_owned());
            }
            let unique_id = unique_child_name(&identifier, MAX_TEXT, &existing);
            let socket = e.add(owner, "bNodeSocket", 1)?;
            e.string(socket, "identifier", &unique_id)?;
            e.string(socket, "name", &name)?;
            e.string(socket, "idname", &idname)?;
            e.int(socket, "type", i64::from(socket_type))?;
            e.int(socket, "flag", SOCK_COLLAPSED)?;
            e.int(socket, "limit", if input { 1 } else { 4095 })?;
            e.int(socket, "in_out", if input { 1 } else { 2 })?;
            let value = if socket_type == SOCKET_INT_VECTOR {
                geometry::interface::new_value(e, owner, socket_type)?
            } else if let Some(ty) = socket_default_type(socket_type) {
                let value = e.add(owner, ty, 1)?;
                init_socket_value(e, value, socket_type)?;
                value.old
            } else {
                0
            };
            if value != 0 {
                if matches!(socket_type, SOCKET_VECTOR | SOCKET_INT_VECTOR) && idname.ends_with("2D") {
                    let value_key = Key::data(owner, value);
                    let ty = if socket_type == SOCKET_VECTOR { "bNodeSocketValueVector" } else { "bNodeSocketValueIntVector" };
                    int_if(e, value_key, ty, "dimensions", 2)?;
                }
                e.ptr(socket, "default_value", value)?;
            }
            e.push(node_key, list, socket)?;
            Ok(socket)
        })?;
        self.handle(key)
    }

    /// Infer the socket type from its `NodeSocket*` idname and create it.
    pub fn create_socket(
        &mut self,
        node: Handle,
        input: bool,
        idname: &str,
        identifier: &str,
        name: &str,
    ) -> Result<Handle> {
        let socket_type = socket_type_from_idname(idname)?;
        self.create_socket_typed(node, input, socket_type, idname, identifier, name)
    }

    pub fn create_input_socket(
        &mut self,
        node: Handle,
        idname: &str,
        identifier: &str,
        name: &str,
    ) -> Result<Handle> {
        self.create_socket(node, true, idname, identifier, name)
    }

    pub fn create_output_socket(
        &mut self,
        node: Handle,
        idname: &str,
        identifier: &str,
        name: &str,
    ) -> Result<Handle> {
        self.create_socket(node, false, idname, identifier, name)
    }

    fn socket_value_key_indexed(
        &self,
        socket: Handle,
        expected: &str,
        index: Option<i32>,
    ) -> Result<Key> {
        let value = self.value(socket)?;
        if value.ty() != "bNodeSocket" {
            return Err(ShimError::invalid("expected a socket"));
        }
        if value.int("in_out") & 1 != 0
            && (value.int("flag") & SOCK_IS_LINKED != 0 || value.ptr("link") != 0)
        {
            let owner = self.value(self.handle(Key::id(socket.owner()))?)?;
            let tree = if owner.ty() == "bNodeTree" { Some(owner) } else { owner.follow("nodetree") };
            if tree.is_some_and(|tree| tree.list("links")
                .any(|link| link.ptr("tosock") == socket.old() && link.int("flag") & 16 == 0))
            {
                return Err(ShimError::linked("linked socket has no writable default"));
            }
        }
        self.check_driven_indexed(socket, "default_value", index)?;
        let old = value.ptr("default_value");
        if old == 0 {
            return Err(ShimError::missing("socket has no default value"));
        }
        let key = Key::data(socket.key.owner, old);
        let handle = self.handle(key)?;
        let target = self.value(handle)?;
        if target.ty() != expected {
            return Err(ShimError::invalid(format!(
                "expected {expected}, got {}",
                target.ty()
            )));
        }
        Ok(key)
    }

    pub fn set_socket_float(&mut self, socket: Handle, value: f32) -> Result<()> {
        self.set_socket_float_indexed(socket, value, None)
    }

    /// Set the hard bounds of a float socket's default value, where the
    /// document's `bNodeSocketValueFloat` carries them.
    pub fn set_socket_float_range(
        &mut self,
        socket: Handle,
        min: Option<f32>,
        max: Option<f32>,
    ) -> Result<()> {
        if min.is_some_and(|v| !v.is_finite()) || max.is_some_and(|v| !v.is_finite()) {
            return Err(ShimError::value("non-finite float socket range"));
        }
        let value = self.value(socket)?;
        let old = value.ptr("default_value");
        if old == 0 {
            return Err(ShimError::missing("socket has no default value"));
        }
        let key = Key::data(socket.key.owner, old);
        let target = self.value(self.handle(key)?)?;
        if target.ty() != "bNodeSocketValueFloat" {
            return Err(ShimError::invalid("float socket has no float default value"));
        }
        self.writable(socket)?;
        self.edit(move |e| {
            if let Some(min) = min {
                e.floats(key, "min", &[min])?;
            }
            if let Some(max) = max {
                e.floats(key, "max", &[max])?;
            }
            Ok(())
        })
    }

    pub(super) fn set_socket_float_indexed(
        &mut self,
        socket: Handle,
        value: f32,
        index: Option<i32>,
    ) -> Result<()> {
        if !value.is_finite() {
            return Err(ShimError::value("non-finite float socket value"));
        }
        let key = self.socket_value_key_indexed(socket, "bNodeSocketValueFloat", index)?;
        self.writable(socket)?;
        self.edit(move |e| e.floats(key, "value", &[value]))?;
        self.note_animated_write(socket, "default_value", index.unwrap_or(-1));
        Ok(())
    }

    pub fn set_socket_int(&mut self, socket: Handle, value: i32) -> Result<()> {
        self.set_socket_int_indexed(socket, value, None)
    }

    pub(super) fn set_socket_int_indexed(
        &mut self,
        socket: Handle,
        value: i32,
        index: Option<i32>,
    ) -> Result<()> {
        let key = self.socket_value_key_indexed(socket, "bNodeSocketValueInt", index)?;
        self.writable(socket)?;
        self.edit(move |e| e.int(key, "value", i64::from(value)))?;
        self.note_animated_write(socket, "default_value", index.unwrap_or(-1));
        Ok(())
    }

    pub fn set_socket_bool(&mut self, socket: Handle, value: bool) -> Result<()> {
        self.set_socket_bool_indexed(socket, value, None)
    }

    pub(super) fn set_socket_bool_indexed(
        &mut self,
        socket: Handle,
        value: bool,
        index: Option<i32>,
    ) -> Result<()> {
        let key = self.socket_value_key_indexed(socket, "bNodeSocketValueBoolean", index)?;
        self.writable(socket)?;
        self.edit(move |e| e.int(key, "value", i64::from(value)))?;
        self.note_animated_write(socket, "default_value", index.unwrap_or(-1));
        Ok(())
    }

    pub fn set_socket_vector(&mut self, socket: Handle, value: [f32; 3]) -> Result<()> {
        self.set_socket_vector_indexed(socket, &value, None)
    }

    /// Write a vector socket's leading components; the stored ones past them stay.
    pub(super) fn set_socket_vector_indexed(
        &mut self,
        socket: Handle,
        value: &[f32],
        index: Option<i32>,
    ) -> Result<()> {
        if !value.iter().all(|component| component.is_finite()) {
            return Err(ShimError::value("non-finite vector socket value"));
        }
        let key = self.socket_value_key_indexed(socket, "bNodeSocketValueVector", index)?;
        self.writable(socket)?;
        self.edit(|e| {
            let view = e.value(key)?;
            let slots = view.field("value").map_or(0, |field| field.bytes().len() / 4);
            if !matches!(slots, 3 | 4) || value.len() > slots {
                return Err(ShimError::value("invalid vector socket value width"));
            }
            let mut stored = view.floats::<4>("value");
            stored[..value.len()].copy_from_slice(value);
            e.floats(key, "value", &stored[..slots])
        })?;
        self.note_animated_write(socket, "default_value", index.unwrap_or(-1));
        Ok(())
    }

    pub fn set_socket_color(&mut self, socket: Handle, value: [f32; 4]) -> Result<()> {
        self.set_socket_color_indexed(socket, value, None)
    }

    pub(super) fn set_socket_color_indexed(
        &mut self,
        socket: Handle,
        value: [f32; 4],
        index: Option<i32>,
    ) -> Result<()> {
        if !value.iter().all(|component| component.is_finite()) {
            return Err(ShimError::value("non-finite color socket value"));
        }
        let key = self.socket_value_key_indexed(socket, "bNodeSocketValueRGBA", index)?;
        self.writable(socket)?;
        self.edit(move |e| e.floats(key, "value", &value))?;
        self.note_animated_write(socket, "default_value", index.unwrap_or(-1));
        Ok(())
    }

    pub fn set_socket_string(&mut self, socket: Handle, value: &str) -> Result<()> {
        self.set_socket_string_indexed(socket, value, None)
    }

    pub(super) fn set_socket_string_indexed(
        &mut self,
        socket: Handle,
        value: &str,
        index: Option<i32>,
    ) -> Result<()> {
        if value.contains('\0') || value.len() >= 1024 {
            return Err(ShimError::value("invalid string socket value"));
        }
        let key = self.socket_value_key_indexed(socket, "bNodeSocketValueString", index)?;
        self.writable(socket)?;
        let value = value.to_owned();
        self.edit(move |e| e.string(key, "value", &value))?;
        self.note_animated_write(socket, "default_value", index.unwrap_or(-1));
        Ok(())
    }

    /// Create a bNodeLink between an output and input socket and push it onto
    /// `bNodeTree.links`. Socket link flags and the input's link pointer are
    /// updated to match Blender's stored representation.
    pub fn create_link(
        &mut self,
        tree: Handle,
        from_node: Handle,
        from_socket: Handle,
        to_node: Handle,
        to_socket: Handle,
    ) -> Result<Handle> {
        self.create_link_with_dynamic(tree, from_node, from_socket, to_node, to_socket, true)
    }

    pub fn create_rna_link(
        &mut self,
        tree: Handle,
        from: (Handle, Handle),
        to: (Handle, Handle),
        verify_limits: bool,
        handle_dynamic_sockets: bool,
    ) -> Result<Handle> {
        let old = if verify_limits && self.value(to.1)?.int("flag") & geometry::SOCK_MULTI_INPUT == 0 {
            self.value(tree)?.list("links").filter(|link| link.ptr("tosock") == to.1.old())
                .map(|link| self.handle(Key::data(tree.owner(), link.old())))
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        self.transaction(|engine| {
            engine.remove_node_links(tree, &old)?;
            engine.create_link_with_dynamic(tree, from.0, from.1, to.0, to.1, handle_dynamic_sockets)
        })
    }

    fn create_link_with_dynamic(
        &mut self,
        tree: Handle,
        from_node: Handle,
        from_socket: Handle,
        to_node: Handle,
        to_socket: Handle,
        handle_dynamic_sockets: bool,
    ) -> Result<Handle> {
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        self.writable(tree)?;
        if self.value(from_node)?.ty() != "bNode"
            || self.value(to_node)?.ty() != "bNode"
            || self.value(from_socket)?.ty() != "bNodeSocket"
            || self.value(to_socket)?.ty() != "bNodeSocket"
        {
            return Err(ShimError::invalid(
                "link endpoints must be nodes and sockets",
            ));
        }
        if from_socket.key == to_socket.key {
            return Err(ShimError::value("cannot link a socket to itself"));
        }
        let owner = tree.key.owner;
        if from_node.key.owner != owner
            || to_node.key.owner != owner
            || from_socket.key.owner != owner
            || to_socket.key.owner != owner
        {
            return Err(ShimError::invalid("link endpoints belong to another ID"));
        }
        let mut found = (false, false);
        for node in self.value(tree)?.list("nodes") {
            found.0 |= node.old() == from_node.old();
            found.1 |= node.old() == to_node.old();
            if found == (true, true) {
                break;
            }
        }
        if found != (true, true) {
            return Err(ShimError::missing("node is not in this tree"));
        }
        if !self.value(from_node)?.list("outputs").any(|socket| socket.old() == from_socket.old()) {
            return Err(ShimError::invalid(
                "from socket is not an output of from node",
            ));
        }
        if !self.value(to_node)?.list("inputs").any(|socket| socket.old() == to_socket.old()) {
            return Err(ShimError::invalid("to socket is not an input of to node"));
        }
        let from_value = self.value(from_socket)?;
        if from_value.int("in_out") & 2 == 0 {
            return Err(ShimError::invalid("from socket is not an output"));
        }
        let to_value = self.value(to_socket)?;
        if to_value.int("in_out") & 1 == 0 {
            return Err(ShimError::invalid("to socket is not an input"));
        }
        if handle_dynamic_sockets
            && let Some((node, items, ty, name, source)) = self.simzone_extend_socket(from_node, from_socket, to_socket)?
            .map(|(node,items,ty,name)|(node,items,ty,name,true))
            .or(self.simzone_extend_socket(to_node,to_socket,from_socket)?
                .map(|(node,items,ty,name)|(node,items,ty,name,false)))
        {
            return self.transaction(|engine| {
                let item = engine.geometry_node_new_item(node,items,ty,&name)?;
                let id = format!("Item_{}",item["identifier"]);
                let (endpoint,list) = if source { (from_node,"outputs") } else { (to_node,"inputs") };
                let socket = engine.collection_items(endpoint,list)?.into_iter()
                    .find(|&h|engine.value(h).is_ok_and(|v|v.string("identifier")==id))
                    .ok_or_else(||ShimError::missing("extended state socket"))?;
                if source { engine.create_link(tree,from_node,socket,to_node,to_socket) }
                else { engine.create_link(tree,from_node,from_socket,to_node,socket) }
            });
        }
        let from_flag = from_value.int("flag");
        let to_flag = to_value.int("flag");
        let multi_input_index = if to_flag & geometry::SOCK_MULTI_INPUT != 0 {
            self.value(tree)?
                .list("links")
                .filter(|link| link.ptr("tosock") == to_socket.key.old)
                .map(|link| link_sort_id(link) + 1)
                .max()
                .unwrap_or(0)
        } else {
            0
        };
        let tree_key = tree.key;
        let from_node_key = from_node.key;
        let to_node_key = to_node.key;
        let from_socket_key = from_socket.key;
        let to_socket_key = to_socket.key;
        let key = self.edit(move |e| {
            let link = e.add(owner, "bNodeLink", 1)?;
            e.ptr(link, "fromnode", from_node_key.old)?;
            e.ptr(link, "tonode", to_node_key.old)?;
            e.ptr(link, "fromsock", from_socket_key.old)?;
            e.ptr(link, "tosock", to_socket_key.old)?;
            e.int(link, "flag", 2)?;
            let dna = e.file.dna();
            let schema = dna.find("bNodeLink").ok_or_else(|| ShimError::missing("bNodeLink schema"))?;
            let sort = if dna.field(schema, "multi_input_sort_id").is_some() {
                "multi_input_sort_id"
            } else {
                "multi_input_socket_index"
            };
            e.int(link, sort, multi_input_index)?;
            e.push(tree_key, "links", link)?;
            e.int(from_socket_key, "flag", from_flag | SOCK_IS_LINKED)?;
            e.int(to_socket_key, "flag", to_flag | SOCK_IS_LINKED)?;
            e.ptr(to_socket_key, "link", link.old)?;
            Ok(link)
        })?;
        self.handle(key)
    }

    /// Delete a link and repair the endpoint sockets' flags and link pointer.
    pub fn remove_link(&mut self, tree: Handle, link: Handle) -> Result<()> {
        if self.value(link)?.ty() != "bNodeLink" {
            return Err(ShimError::invalid("expected a node link"));
        }
        self.remove_node_links(tree, &[link])
    }

    pub(super) fn remove_node_links(&mut self, tree: Handle, links: &[Handle]) -> Result<()> {
        if links.is_empty() { return Ok(()); }
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        self.writable(tree)?;
        let infos = self.tree_link_infos(tree)?;
        let removed: HashSet<_> = links.iter().map(|link| link.key).collect();
        if infos.iter().filter(|info| removed.contains(&info.key)).count() != removed.len() {
            return Err(ShimError::missing("link is not in this tree"));
        }
        let updates = self.socket_updates_for_removed_links(tree, &infos, &removed, &HashSet::new())?;
        self.edit(move |e| {
            for &key in &removed {
                e.unlink(tree.key, "links", key)?;
                e.delete(key)?;
            }
            for update in &updates {
                if let Some(old) = update.link { e.ptr(update.key, "link", old)?; }
                e.int(update.key, "flag", update.flag)?;
            }
            Ok(())
        })
    }

    /// Remove a socket from a node, deleting links that touched it and its
    /// default-value block when present.
    pub fn remove_socket(&mut self, tree: Handle, node: Handle, socket: Handle) -> Result<()> {
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        self.writable(tree)?;
        if self.value(node)?.ty() != "bNode" || self.value(socket)?.ty() != "bNodeSocket" {
            return Err(ShimError::invalid("expected a node and socket"));
        }
        if !self
            .collection_items(tree, "nodes")?
            .iter()
            .any(|handle| handle.key == node.key)
        {
            return Err(ShimError::missing("node is not in this tree"));
        }
        let inputs = self.collection_items(node, "inputs")?;
        let outputs = self.collection_items(node, "outputs")?;
        let list = if inputs.iter().any(|handle| handle.key == socket.key) {
            "inputs"
        } else if outputs.iter().any(|handle| handle.key == socket.key) {
            "outputs"
        } else {
            return Err(ShimError::missing("socket is not on this node"));
        };
        let socket_value = self.value(socket)?;
        let default_old = socket_value.ptr("default_value");
        let owner = tree.key.owner;
        let infos = self.tree_link_infos(tree)?;
        let mut removed = HashSet::new();
        let mut removed_sockets = HashSet::new();
        removed_sockets.insert(socket.key);
        for info in &infos {
            if info.fromsock == socket.key.old || info.tosock == socket.key.old {
                removed.insert(info.key);
            }
        }
        let updates =
            self.socket_updates_for_removed_links(tree, &infos, &removed, &removed_sockets)?;
        let links: Vec<Key> = removed.into_iter().collect();
        let tree_key = tree.key;
        let node_key = node.key;
        let socket_key = socket.key;
        self.edit(move |e| {
            for &link in &links {
                e.unlink(tree_key, "links", link)?;
            }
            for update in &updates {
                if let Some(old) = update.link {
                    e.ptr(update.key, "link", old)?;
                }
                e.int(update.key, "flag", update.flag)?;
            }
            for &link in &links {
                e.delete(link)?;
            }
            e.unlink(node_key, list, socket_key)?;
            e.delete(socket_key)?;
            if default_old != 0 {
                let data = Key::data(owner, default_old);
                if e.bytes(data).is_ok() {
                    e.delete(data)?;
                }
            }
            Ok(())
        })
    }

    fn apply_node_removal(
        e: &mut Edit<'_>,
        plan: &NodeRemovalPlan,
        remove_tree: bool,
        owner: Option<Key>,
    ) -> Result<()> {
        for &link in &plan.links {
            e.unlink(plan.tree, "links", link)?;
        }
        for &link in &plan.links {
            e.delete(link)?;
        }
        for update in &plan.socket_updates {
            if let Some(old) = update.link {
                e.ptr(update.key, "link", old)?;
            }
            e.int(update.key, "flag", update.flag)?;
        }
        for &(node, list, socket) in &plan.sockets {
            e.unlink(node, list, socket)?;
        }
        for &(_, _, socket) in &plan.sockets {
            e.delete(socket)?;
        }
        for &data in &plan.data_delete {
            if e.bytes(data).is_ok() {
                e.delete(data)?;
            }
        }
        for &node in &plan.nodes {
            e.unlink(plan.tree, "nodes", node)?;
        }
        for &node in &plan.nodes {
            e.delete(node)?;
        }
        if remove_tree {
            e.delete(plan.tree)?;
            if let Some(owner_key) = owner {
                e.ptr(owner_key, "nodetree", 0)?;
                e.int(owner_key, "use_nodes", 0)?;
            }
        }
        Ok(())
    }

    /// Remove a node from a tree, together with its sockets, storage,
    /// default-value blocks, and every link that referenced it.
    pub fn remove_node(&mut self, tree: Handle, node: Handle) -> Result<()> {
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        self.writable(tree)?;
        if self.value(node)?.ty() != "bNode" {
            return Err(ShimError::invalid("expected a node"));
        }
        if !self
            .collection_items(tree, "nodes")?
            .iter()
            .any(|handle| handle.key == node.key)
        {
            return Err(ShimError::missing("node is not in this tree"));
        }
        self.remove_nodes(tree, &[node])
    }

    pub(super) fn remove_nodes(&mut self, tree: Handle, nodes: &[Handle]) -> Result<()> {
        let plan = self.node_removal_plan(tree, nodes, false)?;
        self.edit(move |e| Self::apply_node_removal(e, &plan, false, None))
    }

    /// Detach and delete an owner's entire node tree and all of its records.
    pub fn remove_node_tree(&mut self, owner: Handle) -> Result<()> {
        let ty = self.value(owner)?.ty();
        if !matches!(ty, "Material" | "World") {
            return Err(ShimError::invalid("expected a Material or World"));
        }
        self.writable(owner)?;
        let Some(tree) = self.ptr(owner, "nodetree")? else {
            return Ok(());
        };
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("nodetree does not point to a node tree"));
        }
        let nodes = self.collection_items(tree, "nodes")?;
        let plan = self.node_removal_plan(tree, &nodes, true)?;
        let owner_key = owner.key;
        self.edit(move |e| Self::apply_node_removal(e, &plan, true, Some(owner_key)))
    }

    /// Root bones in `bArmature.bonebase` order.
    pub fn root_bones(&self, armature: Handle) -> Result<Vec<Handle>> {
        if self.value(armature)?.ty() != "bArmature" {
            return Err(ShimError::invalid("expected an armature"));
        }
        self.collection_items(armature, "bonebase")
    }

    /// All bones in depth-first order, matching the armature snapshot order.
    pub fn bones(&self, armature: Handle) -> Result<Vec<Handle>> {
        self.collect_bone_tree(armature)
    }

    pub fn armature_active_bone(&self, armature: Handle) -> Result<Option<Handle>> {
        let old = self.value(armature)?.ptr("act_bone");
        (old != 0).then(|| self.handle(Key::data(armature.owner(), old))).transpose()
    }

    pub fn armature_set_active_bone(&mut self, armature: Handle, bone: Option<Handle>) -> Result<()> {
        self.writable(armature)?;
        if let Some(bone) = bone {
            if self.value(bone)?.ty() != "Bone" {
                return Err(ShimError::rna_type("Armature.bones.active expects a Bone"));
            }
            if bone.owner() != armature.owner() {
                // Blender leaves the active bone unchanged if the new bone belongs to another armature.
                return Ok(());
            }
        }
        self.edit(|edit| {
            if let Some(bone) = bone {
                let flag = edit.value(bone.key)?.int("flag");
                edit.int(bone.key, "flag", flag | 1)?;
            }
            edit.ptr(armature.key, "act_bone", bone.map_or(0, |h| h.key.old))
        })
    }

    /// Direct child bones in `Bone.childbase` order.
    pub fn bone_children(&self, bone: Handle) -> Result<Vec<Handle>> {
        if self.value(bone)?.ty() != "Bone" {
            return Err(ShimError::invalid("expected a bone"));
        }
        self.collection_items(bone, "childbase")
    }

    /// Find a bone by its unique name within an armature.
    pub fn find_bone(&self, armature: Handle, name: &str) -> Result<Handle> {
        let value = self.value(armature)?;
        if value.ty() != "bArmature" {
            return Err(ShimError::invalid("expected an armature"));
        }
        for bone in armature_bone_records(value) {
            let bone = bone?;
            if bone.string("name") == name {
                return self.handle(Key::data(armature.owner(), bone.old()));
            }
        }
        Err(ShimError::missing(format!("bone {name:?}")))
    }

    /// Put an armature skeleton on an Empty object (converting it to an
    /// armature) or replace the bones of an existing armature object. The
    /// replacement is atomic; pose channels, constraints and action/NLA keys
    /// of bones whose names are kept survive, while obsolete channels are
    /// removed.
    pub fn armature_put(&mut self, obj: u64, bones: &[BoneSpec]) -> Result<()> {
        let (order, parents) = validate_bone_specs(bones)?;
        let prepared = prepare_bone_specs(bones, &order, &parents)?;
        let object = self.handle(Key::id(obj))?;
        {
            let value = self.value(object)?;
            if value.ty() != "Object" {
                return Err(ShimError::invalid("expected an Object"));
            }
            let object_type = value.int("type");
            if !matches!(object_type, 0 | 25) {
                return Err(ShimError::invalid(
                    "object must be an Empty or an Armature to hold bones",
                ));
            }
        }
        self.writable(object)?;
        self.transaction(move |engine| {
            let object = engine.handle(Key::id(obj))?;
            let armature = {
                let value = engine.value(object)?;
                let object_type = value.int("type");
                if object_type == 25 {
                    let data_old = value.ptr("data");
                    if data_old == 0 {
                        return Err(ShimError::invalid("armature object has no armature data"));
                    }
                    let armature = engine.handle(Key::id(data_old))?;
                    if engine.value(armature)?.ty() != "bArmature" {
                        return Err(ShimError::invalid(
                            "armature object data is not an armature",
                        ));
                    }
                    engine.writable(armature)?;
                    armature
                } else {
                    let name = value.id_name().to_owned();
                    let armature = engine.create(Kind::Armature, &name)?;
                    let armature_old = armature.old();
                    let object_key = object.key;
                    engine.edit(move |e| {
                        e.int(object_key, "type", 25)?;
                        e.ptr(object_key, "data", armature_old)?;
                        let armature_key = Key::id(armature_old);
                        let users = e.value(armature_key)?.int("id.us").saturating_add(1);
                        e.int(armature_key, "id.us", users)?;
                        Ok(())
                    })?;
                    armature
                }
            };
            let armature_key = armature.key;
            let owner = armature.owner();
            let old_bones = engine.bones(armature)?;
            let mut members = Vec::new();
            if !old_bones.is_empty() {
                for collection in engine.bone_collection_items(armature, "collections_all")? {
                    for item in engine.value(collection)?.list("bones") {
                        members.push((collection.key, Key::data(owner, item.old())));
                    }
                }
            }
            engine.edit(move |e| {
                if !old_bones.is_empty() {
                    e.ptr(armature_key, "act_bone", 0)?;
                    e.ptr(armature_key, "bonebase.first", 0)?;
                    e.ptr(armature_key, "bonebase.last", 0)?;
                }
                for (collection, member) in members {
                    e.unlink(collection, "bones", member)?;
                    e.delete(member)?;
                }
                for bone in old_bones {
                    e.delete(bone.key)?;
                }
                let mut keys: Vec<Key> = Vec::with_capacity(prepared.len());
                for (bone, parent, rest) in &prepared {
                    let record = e.add(owner, "Bone", 1)?;
                    e.string(record, "name", &bone.name)?;
                    let parent_key = parent.map(|index| keys[index]);
                    e.ptr(record, "parent", parent_key.map_or(0, |key| key.old))?;
                    e.floats(record, "head", &rest.head)?;
                    e.floats(record, "tail", &rest.tail)?;
                    e.floats(record, "roll", &[rest.roll])?;
                    e.floats(record, "arm_head", &bone.head)?;
                    e.floats(record, "arm_tail", &bone.tail)?;
                    e.floats(record, "arm_roll", &[bone.roll])?;
                    e.floats(record, "length", &[rest.length])?;
                    e.floats(record, "arm_mat", &rest.arm_mat)?;
                    e.floats(record, "bone_mat", &rest.bone_mat)?;
                    e.int(record, "segments", 1)?;
                    e.int(record, "inherit_scale_mode", 0)?;
                    e.int(record, "flag", 0)?;
                    floats_if(e, record, "Bone", "dist", &[0.25_f32])?;
                    floats_if(e, record, "Bone", "weight", &[1.0_f32])?;
                    floats_if(e, record, "Bone", "rad_head", &[0.1_f32])?;
                    floats_if(e, record, "Bone", "rad_tail", &[0.05_f32])?;
                    floats_if(e, record, "Bone", "xwidth", &[0.1_f32])?;
                    floats_if(e, record, "Bone", "zwidth", &[0.1_f32])?;
                    floats_if(e, record, "Bone", "ease1", &[1.0_f32])?;
                    floats_if(e, record, "Bone", "ease2", &[1.0_f32])?;
                    floats_if(e, record, "Bone", "scale_in", &[1.0_f32, 1.0, 1.0])?;
                    floats_if(e, record, "Bone", "scale_out", &[1.0_f32, 1.0, 1.0])?;
                    if let Some(parent_key) = parent_key {
                        e.push(parent_key, "childbase", record)?;
                    } else {
                        e.push(armature_key, "bonebase", record)?;
                    }
                    keys.push(record);
                }
                Ok(())
            })?;
            engine.sync_armature_poses(armature)?;
            Ok(())
        })
    }

    /// Create a real `Bone` record under an armature, optionally parented to
    /// another bone. Head and tail are in armature space.
    pub fn create_bone(
        &mut self,
        armature: Handle,
        name: &str,
        head: [f32; 3],
        tail: [f32; 3],
        parent: Option<Handle>,
    ) -> Result<Handle> {
        self.create_bone_with_roll(armature, name, head, tail, parent, 0.0)
    }

    /// The armature-space rest orientation (column-major) of a bone along `vec` with `roll`.
    pub fn bone_rest_matrix(vec: [f32; 3], roll: f32) -> [f32; 9] {
        vec_roll_to_mat3(vec, roll)
    }

    /// `create_bone` with a roll around the bone's axis, in armature space.
    pub fn create_bone_with_roll(
        &mut self,
        armature: Handle,
        name: &str,
        head: [f32; 3],
        tail: [f32; 3],
        parent: Option<Handle>,
        arm_roll: f32,
    ) -> Result<Handle> {
        self.create_bone_record(armature, name, head, tail, parent, arm_roll, false)
    }

    /// Add the default RNA edit bone and reconcile its armature's pose users.
    pub fn create_edit_bone(&mut self, armature: Handle, name: &str) -> Result<Handle> {
        self.create_bone_record(armature, name, [0.; 3], [0., 1., 0.], None, 0., true)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_bone_record(
        &mut self,
        armature: Handle,
        name: &str,
        head: [f32; 3],
        tail: [f32; 3],
        parent: Option<Handle>,
        arm_roll: f32,
        edit_bone: bool,
    ) -> Result<Handle> {
        if !arm_roll.is_finite() {
            return Err(ShimError::value("non-finite bone roll"));
        }
        text_arg(name, MAX_TEXT, "bone name")?;
        finite3(head, "bone head")?;
        finite3(tail, "bone tail")?;
        let arm = self.value(armature)?;
        if arm.ty() != "bArmature" {
            return Err(ShimError::invalid("expected an armature"));
        }
        self.writable(armature)?;
        if let Some(parent_handle) = parent {
            if self.value(parent_handle)?.ty() != "Bone" {
                return Err(ShimError::invalid("parent is not a bone"));
            }
            if parent_handle.owner() != armature.owner() {
                return Err(ShimError::missing("parent bone is not in this armature"));
            }
        }
        let base = fit_prefix(name, MAX_TEXT);
        let mut duplicate = false;
        let mut found_parent = parent.is_none();
        for record in armature_bone_records(arm) {
            let record = record?;
            duplicate |= record.string("name") == base;
            found_parent |= parent.is_some_and(|parent| parent.old() == record.old());
        }
        if !found_parent {
            return Err(ShimError::missing("parent bone is not in this armature"));
        }
        let unique = if duplicate {
            let names = armature_bone_records(arm)
                .map(|record| Ok(record?.string("name")))
                .collect::<Result<HashSet<_>>>()?;
            std::borrow::Cow::Owned(unique_child_name_by(base, MAX_TEXT, |candidate| names.contains(candidate)))
        } else {
            std::borrow::Cow::Borrowed(base)
        };
        let owner = armature.key.owner;
        let armature_key = armature.key;
        let parent_key = parent.map(|handle| handle.key);
        let arm_vec = [tail[0] - head[0], tail[1] - head[1], tail[2] - head[2]];
        let length =
            (arm_vec[0] * arm_vec[0] + arm_vec[1] * arm_vec[1] + arm_vec[2] * arm_vec[2]).sqrt();
        if length <= 1e-8 {
            return Err(ShimError::value("zero-length bone"));
        }
        let parent_state = match parent {
            Some(parent_handle) => {
                let parent_value = self.value(parent_handle)?;
                Some((
                    parent_value.floats::<3>("arm_tail"),
                    parent_value.floats::<16>("arm_mat"),
                    parent_value.float("length"),
                ))
            }
            None => None,
        };
        let rest = finalize_bone_rest(head, tail, arm_roll, parent_state);
        let local_head = rest.head;
        let local_tail = rest.tail;
        let local_roll = rest.roll;
        let length = rest.length;
        let arm_mat = rest.arm_mat;
        let bone_mat = rest.bone_mat;
        let key = self.edit(move |e| {
            let bone = e.add(owner, "Bone", 1)?;
            e.string(bone, "name", &unique)?;
            e.ptr(bone, "parent", parent_key.map_or(0, |key| key.old))?;
            e.floats(bone, "head", &local_head)?;
            e.floats(bone, "tail", &local_tail)?;
            e.floats(bone, "roll", &[local_roll])?;
            e.floats(bone, "arm_head", &head)?;
            e.floats(bone, "arm_tail", &tail)?;
            e.floats(bone, "arm_roll", &[arm_roll])?;
            e.floats(bone, "length", &[length])?;
            e.floats(bone, "arm_mat", &arm_mat)?;
            e.floats(bone, "bone_mat", &bone_mat)?;
            e.int(bone, "segments", 1)?;
            for (field, value) in [("weight",1.),("dist",0.25),("xwidth",0.1),("zwidth",0.1),("rad_head",0.1),("rad_tail",0.05),("ease1",1.),("ease2",1.)] {
                e.floats(bone, field, &[value])?;
            }
            e.floats(bone, "scale_in", &[1.;3])?;
            e.floats(bone, "scale_out", &[1.;3])?;
            e.int(bone, "inherit_scale_mode", 0)?;
            if let Some(parent_key) = parent_key {
                e.push(parent_key, "childbase", bone)?;
            } else {
                e.push(armature_key, "bonebase", bone)?;
            }
            if edit_bone {
                let tip_selected = 4;
                e.int(bone, "flag", tip_selected)?;
                // Edit values see the input SDNA while staging. Include the
                // newly appended root explicitly in the same atomic edit.
                Self::write_armature_poses(e, armature_key, Some((bone, &unique, tip_selected)))?;
            }
            Ok(bone)
        })?;
        self.handle(key)
    }

    pub fn set_armature_bone_name(&mut self, handle: Handle, name: &str) -> Result<()> {
        self.writable(handle)?;
        let value = self.value(handle)?;
        let (armature, bone) = match value.ty() {
            "Bone" => (self.handle(Key::id(handle.owner()))?, handle),
            "bPoseChannel" => {
                let object = self.value(self.handle(Key::id(handle.owner()))?)?;
                let armature = self.handle(Key::id(object.ptr("data")))?;
                // Newer files keep the rest-bone binding in the pose runtime,
                // not in the serialized channel. Resolve it like PoseBone.bone.
                (armature, self.find_bone(armature, value.string("name"))?)
            }
            _ => return Err(ShimError::value("expected a bone")),
        };
        let old = self.value(bone)?.string("name");
        let name = fit_prefix(name.split('\0').next().unwrap_or_default(), MAX_TEXT);
        if name == old {
            return Ok(());
        }
        self.rename_armature_bones(armature, &[(bone, old.to_owned(),
            if name.is_empty() { "Bone".to_owned() } else { name.to_owned() })], false)
    }

    /// Rename a set of bones simultaneously, retaining their pose channel records.
    pub fn rename_armature_bones(
        &mut self,
        armature: Handle,
        names: &[(Handle, String, String)],
        flip: bool,
    ) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        self.writable(armature)?;
        let renamed: HashSet<_> = names.iter().map(|(bone, _, _)| *bone).collect();
        let mut taken = self.bones(armature)?.into_iter()
            .filter(|bone| !renamed.contains(bone))
            .map(|bone| self.value(bone).map(|v| v.string("name").to_owned()))
            .collect::<Result<Vec<_>>>()?;
        let mut by_name = HashMap::new();
        let mut bone_writes = Vec::with_capacity(names.len());
        for (bone, old, proposed) in names {
            let mut new = unique_child_name(proposed, MAX_TEXT, &taken);
            if flip && new != *proposed {
                let mut unavailable = taken.clone();
                unavailable.push(new);
                new = unique_child_name(proposed, MAX_TEXT, &unavailable);
            }
            taken.push(new.clone());
            by_name.insert(old.as_str(), new.clone());
            bone_writes.push((bone.key, new));
        }
        let mut writes = Vec::new();
        let objects = self.items(Kind::Object);
        let rigs: HashSet<_> = objects.iter().copied().filter(|&obj| {
            self.value(obj).is_ok_and(|v| v.ptr("data") == armature.old())
        }).map(Handle::old).collect();
        let paths = by_name.iter().map(|(old, new)| {
            let old = serde_json::to_string(old).map_err(ShimError::invalid)?;
            let new = serde_json::to_string(new).map_err(ShimError::invalid)?;
            Ok((format!("pose.bones[{old}]"), format!("pose.bones[{new}]")))
        }).collect::<Result<Vec<_>>>()?;
        let rename_path = |path: &str| paths.iter().find_map(|(old,new)|
            path.strip_prefix(old).map(|suffix| format!("{new}{suffix}")));
        let mut curve_paths = HashMap::new();
        let mut actions = HashSet::new();
        let mut meshes = HashSet::new();
        let path_field = super::animation::fcurve_path_field(self.document())?;
        for object in objects {
            let v = self.value(object)?;
            if rigs.contains(&object.old()) {
                if let Some(anim) = ba_blend::rig::anim_data(v) {
                    actions.extend(std::iter::once((anim.action, anim.slot_handle)).chain(
                        anim.tracks.into_iter().flat_map(|track| track.strips).map(|s| (s.action, s.slot_handle))
                    ).filter(|&(id, _)| id != 0));
                }
                if let Some(adt) = v.follow("adt") {
                    for curve in adt.list("drivers") {
                        if let Some(path) = rename_path(curve.string(path_field)) {
                            curve_paths.insert(Key::data(object.old(), curve.old()), (curve.ptr(path_field), path));
                        }
                    }
                }
                if let Some(pose) = v.follow("pose") {
                    for chan in pose.list("chanbase") {
                        if let Some(name) = by_name.get(chan.string("name")) {
                            writes.push((Key::data(object.old(), chan.old()), "name", name.clone()));
                        }
                    }
                }
            }
            if rigs.contains(&v.ptr("parent")) && v.int("partype") & 15 == 7 {
                if let Some(name) = by_name.get(v.string("parsubstr")) {
                    writes.push((object.key, "parsubstr", name.clone()));
                }
            }
            if v.list("modifiers").any(|m| m.ty() == "ArmatureModifierData" && rigs.contains(&m.ptr("object"))) {
                let owner = v.follow("data").filter(|d| d.field("vertex_group_names").is_some()).unwrap_or(v);
                if meshes.insert(owner.old()) {
                    for group in owner.list(if owner.ty() == "Object" { "defbase" } else { "vertex_group_names" }) {
                        if let Some(name) = by_name.get(group.string("name")) {
                            writes.push((Key::data(owner.old(), group.old()), "name", name.clone()));
                        }
                    }
                }
            }
            let pose_constraints = v.follow("pose").into_iter().flat_map(|p| p.list("chanbase")).flat_map(|c| c.list("constraints"));
            for constraint in v.list("constraints").chain(pose_constraints) {
                let Some(data) = constraint.follow("data") else { continue };
                for (target, subtarget) in [("tar", "subtarget"), ("poletar", "polesubtarget"), ("target", "subtarget")] {
                    if rigs.contains(&data.ptr(target)) {
                        if let Some(name) = by_name.get(data.string(subtarget)) {
                            writes.push((Key::data(object.old(), data.old()), subtarget, name.clone()));
                        }
                    }
                }
                for target in data.list("targets") {
                    if rigs.contains(&target.ptr("tar")) {
                        if let Some(name) = by_name.get(target.string("subtarget")) {
                            writes.push((Key::data(object.old(), target.old()), "subtarget", name.clone()));
                        }
                    }
                }
            }
        }
        for (old, slot) in actions {
            let Some(action) = self.document().action(old) else { continue };
            if self.document().get(old).is_some_and(|a| a.ptr("id.lib") != 0) { continue }
            for curve in action.fcurves.iter().chain(action.slot_fcurves(slot)) {
                if let Some(path) = rename_path(&curve.rna_path)
                    && let Some(raw) = self.document().get(curve.old)
                {
                    curve_paths.insert(Key::data(old, curve.old), (raw.ptr(path_field), path));
                    if let Some(group) = raw.follow("grp")
                        && let Some(name) = by_name.get(group.string("name"))
                    {
                        writes.push((Key::data(old, group.old()), "name", name.clone()));
                    }
                }
            }
        }
        self.edit(|edit| {
            for (key, name) in bone_writes { edit.string(key, "name", &name)?; }
            for (key, field, name) in writes { edit.string(key, field, &name)?; }
            for (key, (old, path)) in curve_paths {
                super::animation::write_text_field(edit, key.owner, key, "FCurve", path_field, &path)?;
                if old != 0 { edit.delete(Key::data(key.owner, old))?; }
            }
            Ok(())
        })
    }

    /// Set edit-selection and visibility flags without touching rest geometry.
    pub fn set_armature_bone_flags(&mut self, bones: &[(Handle, i64)]) -> Result<()> {
        for &(bone, _) in bones {
            self.writable(bone)?;
            if self.value(bone)?.ty() != "Bone" {
                return Err(ShimError::invalid("expected a bone"));
            }
        }
        if bones.is_empty() {
            return Ok(());
        }
        let mut selection = HashMap::new();
        for &(bone, flag) in bones {
            let v = self.value(bone)?;
            if (v.int("flag") ^ flag) & 7 != 0 {
                selection.entry(bone.owner()).or_insert_with(HashMap::new)
                    .insert(v.string("name").to_owned(), (flag & 7) << 6);
            }
        }
        let mut pose_writes = Vec::new();
        if !selection.is_empty() {
            for object in self.items(Kind::Object) {
                let v = self.value(object)?;
                if v.int("mode") != 1 || v.ptr("id.lib") != 0 { continue }
                let Some(changes) = selection.get(&v.ptr("data")) else { continue };
                if let Some(pose) = v.follow("pose") {
                    for channel in pose.list("chanbase") {
                        if let Some(&flags) = changes.get(channel.string("name")) {
                            let old = channel.int("flag");
                            let next = (old & !(7 << 6)) | flags;
                            if old != next {
                                pose_writes.push((Key::data(object.old(), channel.old()), next));
                            }
                        }
                    }
                }
            }
        }
        self.edit(|edit| {
            for &(bone, flag) in bones {
                edit.int(bone.key, "flag", flag)?;
            }
            for (channel, flags) in pose_writes { edit.int(channel, "flag", flags)?; }
            Ok(())
        })
    }

    pub fn reorder_armature_bones(&mut self, armature: Handle, edit_order: &[Handle]) -> Result<()> {
        let ranks: HashMap<_,_> = edit_order.iter().enumerate().map(|(i,b)| (b.old(),i)).collect();
        let mut siblings: HashMap<u64, Vec<Key>> = HashMap::new();
        for bone in self.bones(armature)? {
            siblings.entry(self.value(bone)?.ptr("parent")).or_default().push(bone.key);
        }
        let mut changes = Vec::new();
        for (parent, list) in siblings {
            let rank = |bone: &Key| ranks.get(&bone.old).copied().unwrap_or(usize::MAX);
            if list.windows(2).all(|pair| rank(&pair[0]) <= rank(&pair[1])) { continue }
            let mut sorted = list.clone();
            sorted.sort_by_key(rank);
            let (owner, field) = if parent == 0 {
                (armature.key, "bonebase")
            } else {
                (Key::data(armature.old(), parent), "childbase")
            };
            changes.push((owner, field, list, sorted));
        }
        if changes.is_empty() { return Ok(()) }
        self.edit(|e| {
            for (owner, field, list, sorted) in changes {
                for bone in list { e.unlink(owner, field, bone)?; }
                for bone in sorted { e.push(owner, field, bone)?; }
            }
            Ok(())
        })
    }

    /// Unlike the RNA setter, changing operator focus does not select the bone.
    pub fn set_armature_bone_focus(&mut self, armature: Handle, bone: Option<Handle>) -> Result<()> {
        self.writable(armature)?;
        self.edit(|edit| edit.ptr(armature.key, "act_bone", bone.map_or(0, Handle::old)))
    }

    /// Copy the authored parameters of a bone without copying its structural links.
    pub fn copy_armature_bone_settings(
        &mut self,
        from: Handle,
        to: Handle,
        color: bool,
    ) -> Result<()> {
        self.writable(to)?;
        self.edit(|edit| {
            for field in ["weight", "dist", "xwidth", "zwidth", "rad_head", "rad_tail",
                "ease1", "ease2", "curveInX", "curveInY", "curveOutX", "curveOutY", "roll1",
                "roll2"] {
                let value = edit.value(from.key)?;
                if value.field(field).is_some() {
                    let f = value.float(field);
                    edit.floats(to.key, field, &[f])?;
                }
            }
            for field in ["segments", "bbone_flag", "bbone_prev_type", "bbone_next_type",
                "bbone_prev_flag", "bbone_next_flag", "bbone_mapping_mode", "inherit_scale_mode",
                "color.palette_index", "color.custom.solid", "color.custom.select",
                "color.custom.active"] {
                if !color && field.starts_with("color.") {
                    continue;
                }
                if field.starts_with("color.custom.") {
                    for i in 0..3 {
                        let index = format!("{field}[{i}]");
                        let value = edit.value(from.key)?;
                        if value.field(&index).is_some() {
                            let n = value.int(&index);
                            edit.int(to.key, &index, n)?;
                        }
                    }
                } else {
                    let value = edit.value(from.key)?;
                    if value.field(field).is_some() {
                        let n = value.int(field);
                        edit.int(to.key, field, n)?;
                    }
                }
            }
            for field in ["scale_in", "scale_out"] {
                let value = edit.value(from.key)?;
                if value.field(field).is_some() {
                    let fs = value.floats::<3>(field);
                    edit.floats(to.key, field, &fs)?;
                }
            }
            Ok(())
        })
    }

    pub fn copy_armature_bone_mirror_fields(
        &mut self,
        from: Handle,
        to: Handle,
        color: bool,
    ) -> Result<()> {
        self.writable(to)?;
        self.edit(|edit| {
            for field in [
                "bbone_flag",
                "bbone_prev_type",
                "bbone_next_type",
                "bbone_prev_flag",
                "bbone_next_flag",
                "bbone_mapping_mode",
                "inherit_scale_mode",
            ] {
                let value = edit.value(from.key)?;
                if value.field(field).is_some() {
                    let n = value.int(field);
                    edit.int(to.key, field, n)?;
                }
            }
            if color {
                for field in [
                    "color.palette_index",
                    "color.custom.flag",
                    "color.custom.solid",
                    "color.custom.select",
                    "color.custom.active",
                ] {
                    let value = edit.value(from.key)?;
                    if value.field(field).is_some() {
                        let n = value.int(field);
                        edit.int(to.key, field, n)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Copy the mirrorable end and body values of a bone, negating the X-axis parts.
    pub fn mirror_edit_bone_extra(
        &mut self,
        from: Handle,
        to: Handle,
        head: bool,
        tail: bool,
        body: bool,
    ) -> Result<()> {
        self.writable(to)?;
        self.edit(|edit| {
            if tail {
                for (field, negate) in [
                    ("curveOutX", true),
                    ("curveOutZ", false),
                    ("ease2", false),
                    ("roll2", true),
                ] {
                    let value = edit.value(from.key)?;
                    if value.field(field).is_some() {
                        let f = value.float(field);
                        edit.floats(to.key, field, &[if negate { -f } else { f }])?;
                    }
                }
                let value = edit.value(from.key)?;
                if value.field("scale_out").is_some() {
                    let fs = value.floats::<3>("scale_out");
                    edit.floats(to.key, "scale_out", &fs)?;
                }
            }
            if head {
                for (field, negate) in [
                    ("curveInX", true),
                    ("curveInZ", false),
                    ("ease1", false),
                    ("roll1", true),
                ] {
                    let value = edit.value(from.key)?;
                    if value.field(field).is_some() {
                        let f = value.float(field);
                        edit.floats(to.key, field, &[if negate { -f } else { f }])?;
                    }
                }
                let value = edit.value(from.key)?;
                if value.field("scale_in").is_some() {
                    let fs = value.floats::<3>("scale_in");
                    edit.floats(to.key, "scale_in", &fs)?;
                }
            }
            if body {
                for field in ["dist", "weight", "xwidth", "zwidth"] {
                    let value = edit.value(from.key)?;
                    if value.field(field).is_some() {
                        let f = value.float(field);
                        edit.floats(to.key, field, &[f])?;
                    }
                }
                let value = edit.value(from.key)?;
                if value.field("segments").is_some() {
                    let n = value.int("segments");
                    edit.int(to.key, "segments", n)?;
                }
            }
            Ok(())
        })
    }

    pub fn set_armature_bone_radii(&mut self, bone: Handle, head: f32, tail: f32) -> Result<()> {
        self.writable(bone)?;
        self.edit(|edit| {
            edit.floats(bone.key, "rad_head", &[head])?;
            edit.floats(bone.key, "rad_tail", &[tail])
        })
    }

    /// Remove a bone and its descendant subtree, keeping both bone lists valid.
    pub fn remove_bone(&mut self, armature: Handle, bone: Handle) -> Result<()> {
        if self.value(armature)?.ty() != "bArmature" {
            return Err(ShimError::invalid("expected an armature"));
        }
        self.writable(armature)?;
        if self.value(bone)?.ty() != "Bone" {
            return Err(ShimError::invalid("expected a bone"));
        }
        let all_bones = self.collect_bone_tree(armature)?;
        if !all_bones.iter().any(|handle| handle.key == bone.key) {
            return Err(ShimError::missing("bone is not in this armature"));
        }
        let mut removal = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![bone];
        while let Some(handle) = stack.pop() {
            if !seen.insert(handle.key) {
                continue;
            }
            removal.push(handle);
            for child in self.bone_children(handle)? {
                stack.push(child);
            }
        }
        let removed: HashSet<u64> = removal.iter().map(|bone| bone.old()).collect();
        let active_removed = removed.contains(&self.value(armature)?.ptr("act_bone"));
        let mut members = Vec::new();
        for collection in self.bone_collection_items(armature, "collections_all")? {
            for item in self.value(collection)?.list("bones") {
                if removed.contains(&item.ptr("bone")) {
                    members.push((collection.key, Key::data(armature.old(), item.old())));
                }
            }
        }
        let mut links = Vec::with_capacity(removal.len());
        for &handle in &removal {
            let parent = self.value(handle)?.ptr("parent");
            links.push((handle.key, parent));
        }
        let owner = armature.key.owner;
        let armature_key = armature.key;
        self.transaction(move |engine| {
            engine.edit(move |e| {
                if active_removed {
                    e.ptr(armature_key, "act_bone", 0)?;
                }
                for (collection, member) in members {
                    e.unlink(collection, "bones", member)?;
                    e.delete(member)?;
                }
                for &(bone_key, parent_old) in &links {
                    if parent_old == 0 {
                        e.unlink(armature_key, "bonebase", bone_key)?;
                    } else {
                        let parent_key = Key::data(owner, parent_old);
                        e.unlink(parent_key, "childbase", bone_key)?;
                    }
                }
                for &(bone_key, _) in &links {
                    e.delete(bone_key)?;
                }
                Ok(())
            })?;
            engine.sync_armature_poses(armature)
        })
    }

    /// Armature-space EditBone properties: (arm_head, arm_tail, arm_roll, length, use_connect, parent).
    #[allow(clippy::type_complexity)]
    pub fn edit_bone_info(
        &self,
        bone: Handle,
    ) -> Result<([f32; 3], [f32; 3], f32, f32, bool, Option<Handle>)> {
        let v = self.value(bone)?;
        if v.ty() != "Bone" {
            return Err(ShimError::invalid("expected a bone"));
        }
        let head = v.floats::<3>("arm_head");
        let tail = v.floats::<3>("arm_tail");
        let roll = v.float("arm_roll");
        let length = v.float("length");
        let use_connect = v.int("flag") & (1 << 4) != 0;
        let parent_old = v.ptr("parent");
        let parent = if parent_old == 0 {
            None
        } else {
            Some(self.handle(Key::data(bone.owner(), parent_old))?)
        };
        Ok((head, tail, roll, length, use_connect, parent))
    }

    #[allow(clippy::type_complexity)]
    fn recompute_bone_subtree(
        e: &mut Edit<'_>,
        owner: u64,
        bone_key: Key,
        override_self: Option<([f32; 3], [f32; 3], f32, i64, u64)>,
        parent_state: Option<([f32; 3], [f32; 16], f32)>,
    ) -> Result<()> {
        let state=Self::write_bone_geometry_node(e,owner,bone_key,override_self,parent_state)?;
        for child in e.value(bone_key)?.list("childbase") {
            Self::recompute_bone_subtree(e,owner,Key::data(owner,child.old()),None,Some(state))?;
        }
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    fn write_bone_geometry_node(
        e:&mut Edit<'_>,owner:u64,bone_key:Key,
        override_self:Option<([f32;3],[f32;3],f32,i64,u64)>,
        parent_state:Option<([f32;3],[f32;16],f32)>,
    )->Result<([f32;3],[f32;16],f32)> {
        let (mut arm_head, arm_tail, arm_roll, flag, parent_old) = match override_self {
            Some(s) => s,
            None => {
                let v = e.value(bone_key)?;
                (
                    v.floats::<3>("arm_head"),
                    v.floats::<3>("arm_tail"),
                    v.float("arm_roll"),
                    v.int("flag"),
                    v.ptr("parent"),
                )
            }
        };
        let resolved_parent = match parent_state {
            Some(ps) => Some(ps),
            None if parent_old != 0 => {
                let pv = e.value(Key::data(owner, parent_old))?;
                Some((
                    pv.floats::<3>("arm_tail"),
                    pv.floats::<16>("arm_mat"),
                    pv.float("length"),
                ))
            }
            None => None,
        };
        if let Some((ptail, _, _)) = resolved_parent
            && flag & (1 << 4) != 0
        {
            arm_head = ptail;
        }
        let rest = finalize_bone_rest(arm_head, arm_tail, arm_roll, resolved_parent);
        e.floats(bone_key, "head", &rest.head)?;
        e.floats(bone_key, "tail", &rest.tail)?;
        e.floats(bone_key, "roll", &[rest.roll])?;
        e.floats(bone_key, "arm_head", &arm_head)?;
        e.floats(bone_key, "arm_tail", &arm_tail)?;
        e.floats(bone_key, "arm_roll", &[arm_roll])?;
        e.floats(bone_key, "length", &[rest.length])?;
        e.floats(bone_key, "arm_mat", &rest.arm_mat)?;
        e.floats(bone_key, "bone_mat", &rest.bone_mat)?;
        Ok((arm_tail, rest.arm_mat, rest.length))
    }

    /// Set posed rest geometry in a single depth-first pass, leaving authored radii intact.
    pub fn set_armature_rest_geometries(
        &mut self,armature:Handle,updates:impl IntoIterator<Item=(Handle,[f32;3],[f32;3],f32)>,
    )->Result<()> {
        self.writable(armature)?;
        let entries=updates.into_iter().map(|(bone,head,tail,roll)|{
            finite3(head,"bone head")?;
            finite3(tail,"bone tail")?;
            if !roll.is_finite(){return Err(ShimError::value("non-finite bone roll"));}
            let raw=self.value(bone)?;
            if bone.owner()!=armature.old()||raw.ty()!="Bone" {
                return Err(ShimError::invalid("expected a bone of this armature"));
            }
            Ok((bone.old(),(head,tail,roll,raw.int("flag"),raw.ptr("parent"))))
        }).collect::<Result<HashMap<_,_>>>()?;
        if entries.is_empty(){return Ok(());}
        let bones=self.bones(armature)?;
        self.edit(|e|{
            let mut states=HashMap::with_capacity(entries.len());
            for bone in bones {
                let parent=e.value(bone.key)?.ptr("parent");
                let state=states.get(&parent).copied();
                let entry=entries.get(&bone.old()).copied();
                if entry.is_some()||state.is_some() {
                    states.insert(bone.old(),Self::write_bone_geometry_node(
                        e,armature.old(),bone.key,entry,state)?);
                }
            }
            Ok(())
        })
    }

    pub(super) fn sync_edit_bone_radii(e: &mut Edit<'_>, bone: Key) -> Result<()> {
        let v = e.value(bone)?;
        let parent = v.ptr("parent");
        if parent != 0 && v.int("flag") & (1 << 4) != 0 {
            e.floats(Key::data(bone.owner, parent), "rad_tail", &[v.float("rad_head")])?;
        }
        let mut children = v.list("childbase").filter(|child| child.int("flag") & (1 << 4) != 0);
        if let Some(child) = children.next() {
            let tail = [v.float("rad_tail")];
            for child in std::iter::once(child).chain(children) {
                e.floats(Key::data(bone.owner, child.old()), "rad_head", &tail)?;
            }
        }
        Ok(())
    }

    pub fn set_edit_bone_geometry(
        &mut self,
        bone: Handle,
        arm_head: [f32; 3],
        arm_tail: [f32; 3],
        arm_roll: f32,
    ) -> Result<()> {
        self.write_edit_bone_geometry(bone, arm_head, arm_tail, arm_roll, true)
    }

    pub fn set_edit_bone_rest_geometry(
        &mut self,
        bone: Handle,
        arm_head: [f32; 3],
        arm_tail: [f32; 3],
        arm_roll: f32,
    ) -> Result<()> {
        self.write_edit_bone_geometry(bone, arm_head, arm_tail, arm_roll, false)
    }

    fn write_edit_bone_geometry(
        &mut self,
        bone: Handle,
        arm_head: [f32; 3],
        arm_tail: [f32; 3],
        arm_roll: f32,
        sync_radii: bool,
    ) -> Result<()> {
        finite3(arm_head, "bone head")?;
        finite3(arm_tail, "bone tail")?;
        if !arm_roll.is_finite() {
            return Err(ShimError::value("non-finite bone roll"));
        }
        let (flag, parent_old) = {
            let v = self.value(bone)?;
            if v.ty() != "Bone" {
                return Err(ShimError::invalid("expected a bone"));
            }
            (v.int("flag"), v.ptr("parent"))
        };
        self.writable(bone)?;
        let owner = bone.owner();
        let bone_key = bone.key;
        self.edit(move |e| {
            if sync_radii {
                Self::sync_edit_bone_radii(e, bone_key)?;
            }
            let geometry = (arm_head, arm_tail, arm_roll, flag, parent_old);
            if parent_old != 0 && flag & (1 << 4) != 0 {
                let parent = Key::data(owner, parent_old);
                let v = e.value(parent)?;
                if v.floats::<3>("arm_tail") != arm_head {
                    let parent_geometry = (v.floats("arm_head"), arm_head, v.float("arm_roll"), v.int("flag"), v.ptr("parent"));
                    let state = Self::write_bone_geometry_node(e, owner, parent, Some(parent_geometry), None)?;
                    let mut found = false;
                    for child in v.list("childbase") {
                        let key = Key::data(owner, child.old());
                        let moved = key == bone_key;
                        found |= moved;
                        Self::recompute_bone_subtree(e, owner, key, moved.then_some(geometry), Some(state))?;
                    }
                    // Staged values read the original SDNA, so pass the
                    // updated parent state down instead of re-reading it.
                    return if found { Ok(()) } else { Err(ShimError::invalid("connected bone is not a child of its parent")) };
                }
            }
            Self::recompute_bone_subtree(e, owner, bone_key, Some(geometry), None)
        })
    }

    pub fn set_edit_bone_use_connect(&mut self, bone: Handle, connect: bool) -> Result<()> {
        let (arm_head, arm_tail, arm_roll, old_flag, parent_old) = {
            let v = self.value(bone)?;
            if v.ty() != "Bone" {
                return Err(ShimError::invalid("expected a bone"));
            }
            (
                v.floats::<3>("arm_head"),
                v.floats::<3>("arm_tail"),
                v.float("arm_roll"),
                v.int("flag"),
                v.ptr("parent"),
            )
        };
        self.writable(bone)?;
        let owner = bone.owner();
        let bone_key = bone.key;
        let flag = if connect {
            old_flag | (1 << 4)
        } else {
            old_flag & !(1 << 4)
        };
        self.edit(move |e| {
            e.int(bone_key, "flag", flag)?;
            Self::recompute_bone_subtree(
                e,
                owner,
                bone_key,
                Some((arm_head, arm_tail, arm_roll, flag, parent_old)),
                None,
            )
        })
    }

    pub fn set_edit_bone_parent(&mut self, bone: Handle, parent: Option<Handle>) -> Result<()> {
        let (arm_head, arm_tail, arm_roll, old_flag, old_parent) = {
            let v = self.value(bone)?;
            if v.ty() != "Bone" {
                return Err(ShimError::invalid("expected a bone"));
            }
            (
                v.floats::<3>("arm_head"),
                v.floats::<3>("arm_tail"),
                v.float("arm_roll"),
                v.int("flag"),
                v.ptr("parent"),
            )
        };
        self.writable(bone)?;
        let owner = bone.owner();
        let armature = self.handle(Key::id(owner))?;
        if self.value(armature)?.ty() != "bArmature" {
            return Err(ShimError::invalid("expected an armature owner"));
        }
        if let Some(p) = parent {
            if self.value(p)?.ty() != "Bone" || p.owner() != owner {
                return Err(ShimError::value("parent bone belongs to another armature"));
            }
            let mut cursor = Some(p);
            let mut depth = 0usize;
            while let Some(cur) = cursor {
                if cur.key == bone.key || depth > 4096 {
                    return Err(ShimError::value("bone parent cycle"));
                }
                depth += 1;
                let p_old = self.value(cur)?.ptr("parent");
                cursor = if p_old == 0 {
                    None
                } else {
                    Some(self.handle(Key::data(owner, p_old))?)
                };
            }
        }
        let new_parent = parent.map_or(0, Handle::old);
        if old_parent == new_parent {
            return if new_parent == 0 && old_flag & (1 << 4) != 0 {
                self.set_edit_bone_use_connect(bone, false)
            } else {
                Ok(())
            };
        }
        let flag = if new_parent == 0 {
            old_flag & !(1 << 4)
        } else {
            old_flag
        };
        let bone_key = bone.key;
        let arm_key = armature.key;
        self.edit(move |e| {
            if old_parent == 0 {
                e.unlink(arm_key, "bonebase", bone_key)?;
            } else {
                e.unlink(Key::data(owner, old_parent), "childbase", bone_key)?;
            }
            e.ptr(bone_key, "parent", new_parent)?;
            e.int(bone_key, "flag", flag)?;
            if new_parent == 0 {
                e.push(arm_key, "bonebase", bone_key)?;
            } else {
                e.push(Key::data(owner, new_parent), "childbase", bone_key)?;
            }
            Self::recompute_bone_subtree(
                e,
                owner,
                bone_key,
                Some((arm_head, arm_tail, arm_roll, flag, new_parent)),
                None,
            )
        })?;
        self.sync_armature_poses(armature)
    }

    /// List interface sockets of a `bNodeTree` as `(identifier, name, socket_type, description, is_output)`.
    #[allow(clippy::type_complexity)]
    pub fn tree_interface_sockets(
        &self,
        tree: Handle,
    ) -> Result<Vec<(String, String, String, String, bool)>> {
        let view = self.value(tree)?;
        if view.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        let Some(root) = view
            .field("tree_interface")
            .and_then(|i| i.field("root_panel"))
        else {
            return Ok(Vec::new());
        };
        let count = usize::try_from(root.int("items_num").max(0)).unwrap_or(0);
        let mut out = Vec::new();
        let mut pending: Vec<u64> = root.pointers("items_array").take(count).collect();
        pending.reverse();
        let mut seen = HashSet::new();
        while let Some(addr) = pending.pop() {
            if addr == 0 || !seen.insert(addr) {
                continue;
            }
            let Some(item) = self.document().get(addr) else {
                continue;
            };
            match item.ty() {
                "bNodeTreeInterfacePanel" => {
                    let n = usize::try_from(item.int("items_num").max(0)).unwrap_or(0);
                    let children: Vec<u64> = item.pointers("items_array").take(n).collect();
                    pending.extend(children.into_iter().rev());
                }
                "bNodeTreeInterfaceSocket" => {
                    let cstr = |field: &str| -> String {
                        match item.data(field) {
                            Some(bytes) => {
                                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                                String::from_utf8_lossy(&bytes[..end]).into_owned()
                            }
                            None => item.string(field).to_owned(),
                        }
                    };
                    let flag = item.int("flag");
                    out.push((
                        cstr("identifier"),
                        cstr("name"),
                        cstr("socket_type"),
                        cstr("description"),
                        flag & 2 != 0,
                    ));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    pub fn editor_socket_type_code(idname: &str) -> Option<i64> {
        socket_type_from_idname(idname).ok().map(i64::from)
    }

    /// Add an interface socket to `tree.tree_interface.root_panel` and sync any existing
    /// `NodeGroupInput` / `NodeGroupOutput` nodes in `tree`.
    pub fn tree_interface_new_socket(
        &mut self,
        tree: Handle,
        name: &str,
        in_out: &str,
        socket_type: &str,
        description: &str,
    ) -> Result<(String, String, String, bool)> {
        if self.value(tree)?.ty() != "bNodeTree" {
            return Err(ShimError::invalid("expected a node tree"));
        }
        self.writable(tree)?;
        if name.contains('\0') || description.contains('\0') || socket_type.contains('\0') {
            return Err(ShimError::value("NUL byte in socket metadata"));
        }
        let is_output = match in_out {
            "OUTPUT" => true,
            "INPUT" => false,
            _ => {
                return Err(ShimError::value(format!(
                    "in_out must be 'INPUT' or 'OUTPUT', got '{in_out}'"
                )));
            }
        };
        let sock_code = socket_type_from_idname(socket_type)?;
        let existing = self.tree_interface_sockets(tree)?;
        let mut idx = existing.len();
        let identifier = loop {
            let candidate = format!("Socket_{idx}");
            if !existing.iter().any(|(id, ..)| id == &candidate) {
                break candidate;
            }
            idx += 1;
        };
        let owner = tree.owner();
        let tree_key = tree.key;
        let name_s = name.to_owned();
        let desc_s = description.to_owned();
        let stype_s = socket_type.to_owned();
        let id_s = identifier.clone();
        self.transaction(|engine| {
            engine.edit(move |e| {
                let header = e.file.header();
                let (old_array_ptr, old_addrs, next_uid) = {
                    let view = e.value(tree_key)?;
                    let root = view
                        .field("tree_interface")
                        .and_then(|i| i.field("root_panel"))
                        .ok_or_else(|| {
                            ShimError::unsupported("bNodeTree has no tree_interface.root_panel")
                        })?;
                    let n = usize::try_from(root.int("items_num").max(0)).unwrap_or(0);
                    let addrs: Vec<u64> = root.pointers("items_array").take(n).collect();
                    let ptr = root.ptr("items_array");
                    let uid = view
                        .field("tree_interface")
                        .map_or(0, |i| i.int("next_uid"));
                    (ptr, addrs, uid)
                };
                let cstr_raw = |e: &mut Edit<'_>, text: &str| -> Result<u64> {
                    let mut bytes = Vec::with_capacity(text.len() + 1);
                    bytes.extend_from_slice(text.as_bytes());
                    bytes.push(0);
                    Ok(e.raw(owner, &bytes)?.old)
                };
                let sock = e.add(owner, "bNodeTreeInterfaceSocket", 1)?;
                e.int(sock, "item.item_type", 1)?;
                let value = geometry::interface::new_value(e, owner, sock_code)?;
                e.ptr(sock, "socket_data", value)?;
                let name_ptr = cstr_raw(e, &name_s)?;
                let desc_ptr = cstr_raw(e, &desc_s)?;
                let stype_ptr = cstr_raw(e, &stype_s)?;
                let id_ptr = cstr_raw(e, &id_s)?;
                e.ptr(sock, "name", name_ptr)?;
                e.ptr(sock, "description", desc_ptr)?;
                e.ptr(sock, "socket_type", stype_ptr)?;
                e.ptr(sock, "identifier", id_ptr)?;
                e.int(sock, "flag", if is_output { 2 } else { 1 })?;
                let mut addrs = old_addrs;
                let tree_view = e.value(tree_key)?;
                let position = addrs.iter().position(|&address| tree_view.get(address).is_some_and(|item|
                    item.ty() == "bNodeTreeInterfacePanel"
                        || is_output && item.ty() == "bNodeTreeInterfaceSocket" && item.int("flag") & 2 == 0))
                    .unwrap_or(addrs.len());
                addrs.insert(position, sock.old);
                let mut raw_ptrs = Vec::with_capacity(addrs.len() * header.pointer_size);
                for addr in &addrs {
                    match (header.endian, header.pointer_size) {
                        (ba_blend::Endian::Little, 4) => {
                            raw_ptrs.extend_from_slice(&(*addr as u32).to_le_bytes())
                        }
                        (ba_blend::Endian::Big, 4) => {
                            raw_ptrs.extend_from_slice(&(*addr as u32).to_be_bytes())
                        }
                        (ba_blend::Endian::Little, _) => {
                            raw_ptrs.extend_from_slice(&addr.to_le_bytes())
                        }
                        (ba_blend::Endian::Big, _) => {
                            raw_ptrs.extend_from_slice(&addr.to_be_bytes())
                        }
                    }
                }
                let arr_key = e.raw(owner, &raw_ptrs)?;
                e.ptr(
                    tree_key,
                    "tree_interface.root_panel.items_array",
                    arr_key.old,
                )?;
                e.int(
                    tree_key,
                    "tree_interface.root_panel.items_num",
                    addrs.len() as i64,
                )?;
                if has_field(e, "bNodeTree", "tree_interface.next_uid") {
                    e.int(
                        tree_key,
                        "tree_interface.next_uid",
                        next_uid.saturating_add(1),
                    )?;
                }
                if old_array_ptr != 0 {
                    let _ = e.delete(Key::data(owner, old_array_ptr));
                }
                Ok(())
            })?;
            let target_idname = if is_output {
                "NodeGroupOutput"
            } else {
                "NodeGroupInput"
            };
            let nodes: Vec<Handle> = engine
                .nodes(tree)?
                .into_iter()
                .filter(|&n| {
                    engine
                        .value(n)
                        .is_ok_and(|v| v.string("idname") == target_idname)
                })
                .collect();
            for node in nodes {
                engine.sync_group_node_sockets(node, Some(tree))?;
            }
            Ok(())
        })?;
        Ok((
            identifier,
            name.to_owned(),
            socket_type.to_owned(),
            is_output,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_crud_uses_real_sdna_and_unique_names() {
        let mut engine = NativeEngine::new().unwrap();
        let object = engine.create(Kind::Object, "Cube").unwrap();
        let first = engine
            .create_modifier(object, "SUBSURF", "Subdivision")
            .unwrap();
        let second = engine
            .create_modifier(object, "SUBSURF", "Subdivision")
            .unwrap();
        assert_ne!(first.old(), second.old());

        {
            let value = engine.value(first).unwrap();
            assert_eq!(value.ty(), "SubsurfModifierData");
            assert_eq!(value.string("modifier.name"), "Subdivision");
            assert_eq!(value.int("modifier.type"), 1);
            assert_eq!(value.int("modifier.mode"), 3);
            assert_eq!(value.int("levels"), 1);
            assert_eq!(value.int("renderLevels"), 2);
        }
        {
            let value = engine.value(second).unwrap();
            assert_eq!(value.string("modifier.name"), "Subdivision.001");
        }

        let listed = engine.modifiers(object).unwrap();
        assert_eq!(
            listed.iter().map(|handle| handle.old()).collect::<Vec<_>>(),
            vec![first.old(), second.old()]
        );
        assert_eq!(
            engine
                .find_modifier(object, "Subdivision.001")
                .unwrap()
                .old(),
            second.old()
        );
        assert_eq!(engine.modifier_kind(first).unwrap(), "SUBSURF");

        engine.remove_modifier(object, first).unwrap();
        let listed = engine.modifiers(object).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].old(), second.old());
        assert!(engine.value(first).is_err());
    }

    #[test]
    fn constraint_crud_allocates_and_deletes_typed_data() {
        let mut engine = NativeEngine::new().unwrap();
        let object = engine.create(Kind::Object, "Cube").unwrap();
        let constraint = engine
            .create_constraint(object, "COPY_LOCATION", "Copy Location")
            .unwrap();
        let (data_old, data_handle) = {
            let value = engine.value(constraint).unwrap();
            assert_eq!(value.ty(), "bConstraint");
            assert_eq!(value.string("name"), "Copy Location");
            assert_eq!(value.int("type"), 9);
            assert_eq!(value.int("flag"), 16, "a new constraint is the active one");
            assert_eq!(value.float("enforce"), 1.0);
            assert_eq!(value.float("headtail"), 0.0);
            let data_old = value.ptr("data");
            assert_ne!(data_old, 0);
            let data_handle = engine
                .handle(Key::data(object.key.owner, data_old))
                .unwrap();
            (data_old, data_handle)
        };
        {
            let data = engine.value(data_handle).unwrap();
            assert_eq!(data.ty(), "bLocateLikeConstraint");
            assert_eq!(data.int("flag"), 7);
        }

        let listed = engine.constraints(object).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].old(), constraint.old());
        assert_eq!(
            engine
                .find_constraint(object, "Copy Location")
                .unwrap()
                .old(),
            constraint.old()
        );
        assert_eq!(engine.constraint_kind(constraint).unwrap(), "COPY_LOCATION");

        engine.remove_constraint(object, constraint).unwrap();
        assert!(engine.constraints(object).unwrap().is_empty());
        assert!(engine.value(constraint).is_err());
        assert!(
            engine
                .handle(Key::data(object.key.owner, data_old))
                .is_err()
        );
    }

    #[test]
    fn shader_node_socket_link_crud_and_deep_removal() {
        let mut engine = NativeEngine::new().unwrap();
        let material = engine.create(Kind::Material, "Mat").unwrap();
        engine.remove_node_tree(material).unwrap();
        let tree = engine
            .create_node_tree(material, "Shader Nodetree")
            .unwrap();
        {
            let tree_value = engine.value(tree).unwrap();
            assert_eq!(tree_value.ty(), "bNodeTree");
            assert_eq!(tree_value.string("id.name"), "NTShader Nodetree");
            assert_eq!(tree_value.string("idname"), "ShaderNodeTree");
            assert_eq!(tree_value.int("type"), 0);
            let material_value = engine.value(material).unwrap();
            assert_eq!(material_value.ptr("nodetree"), tree.old());
            assert_eq!(material_value.int("use_nodes"), 1);
        }
        assert_eq!(
            engine.node_tree(material).unwrap().unwrap().old(),
            tree.old()
        );

        let output = engine
            .create_node_at(
                tree,
                "ShaderNodeOutputMaterial",
                "Material Output",
                [200.0, 100.0],
            )
            .unwrap();
        let bsdf = engine
            .create_node_at(
                tree,
                "ShaderNodeBsdfPrincipled",
                "Principled BSDF",
                [-200.0, 100.0],
            )
            .unwrap();
        {
            let value = engine.value(output).unwrap();
            assert_eq!(value.ty(), "bNode");
            assert_eq!(value.string("name"), "Material Output");
            assert_eq!(value.string("idname"), "ShaderNodeOutputMaterial");
            assert_eq!(value.int("type"), 124);
            assert_eq!(value.int("identifier"), 1);
            assert_eq!(value.floats::<2>("location"), [200.0, 100.0]);
            let value = engine.value(bsdf).unwrap();
            assert_eq!(value.int("type"), 193);
            assert_eq!(value.int("identifier"), 2);
        }
        assert_eq!(engine.nodes(tree).unwrap().len(), 2);
        assert_eq!(
            engine.find_node(tree, "Principled BSDF").unwrap().old(),
            bsdf.old()
        );

        let surface = engine
            .create_input_socket(output, "NodeSocketShader", "Surface", "Surface")
            .unwrap();
        let shader_socket = engine
            .create_output_socket(bsdf, "NodeSocketShader", "BSDF", "BSDF")
            .unwrap();
        let base_color = engine
            .create_input_socket(bsdf, "NodeSocketColor", "Base Color", "Base Color")
            .unwrap();
        assert_eq!(engine.inputs(output).unwrap().len(), 1);
        assert_eq!(engine.outputs(bsdf).unwrap().len(), 1);
        assert_eq!(engine.sockets(bsdf).unwrap().len(), 2);
        {
            let value = engine.value(surface).unwrap();
            assert_eq!(value.int("type"), 3);
            assert_eq!(value.int("in_out"), 1);
            assert_eq!(value.int("limit"), 1);
            assert_eq!(value.int("flag"), SOCK_COLLAPSED);
            assert_eq!(value.ptr("default_value"), 0);
            let value = engine.value(shader_socket).unwrap();
            assert_eq!(value.int("in_out"), 2);
            assert_eq!(value.int("limit"), 4095);
        }
        {
            let value = engine.value(base_color).unwrap();
            let default_old = value.ptr("default_value");
            assert_ne!(default_old, 0);
            let default_key = Key::data(material.key.owner, default_old);
            let default = engine.handle(default_key).unwrap();
            let default_value = engine.value(default).unwrap();
            assert_eq!(default_value.ty(), "bNodeSocketValueRGBA");
            assert_eq!(default_value.floats::<4>("value"), [0.0, 0.0, 0.0, 1.0]);
        }
        assert_eq!(
            engine.find_socket(bsdf, "Base Color").unwrap().old(),
            base_color.old()
        );
        engine
            .set_socket_color(base_color, [0.25, 0.5, 0.75, 1.0])
            .unwrap();
        {
            let default_old = engine.value(base_color).unwrap().ptr("default_value");
            let default = engine
                .handle(Key::data(material.key.owner, default_old))
                .unwrap();
            assert_eq!(
                engine.value(default).unwrap().floats::<4>("value"),
                [0.25, 0.5, 0.75, 1.0]
            );
        }

        let link = engine
            .create_link(tree, bsdf, shader_socket, output, surface)
            .unwrap();
        {
            let value = engine.value(link).unwrap();
            assert_eq!(value.ty(), "bNodeLink");
            assert_eq!(value.ptr("fromnode"), bsdf.old());
            assert_eq!(value.ptr("tonode"), output.old());
            assert_eq!(value.ptr("fromsock"), shader_socket.old());
            assert_eq!(value.ptr("tosock"), surface.old());
            assert_eq!(value.int("flag"), 2);
            assert_eq!(value.int("multi_input_socket_index"), 0);
        }
        assert_eq!(engine.links(tree).unwrap().len(), 1);
        {
            let value = engine.value(surface).unwrap();
            assert_eq!(value.int("flag") & SOCK_IS_LINKED, SOCK_IS_LINKED);
            assert_eq!(value.ptr("link"), link.old());
        }
        assert!(
            engine
                .create_link(tree, output, surface, bsdf, shader_socket)
                .is_err()
        );

        engine.remove_link(tree, link).unwrap();
        assert!(engine.links(tree).unwrap().is_empty());
        {
            let value = engine.value(surface).unwrap();
            assert_eq!(value.int("flag") & SOCK_IS_LINKED, 0);
            assert_eq!(value.ptr("link"), 0);
        }
        assert!(engine.value(link).is_err());

        let link = engine
            .create_link(tree, bsdf, shader_socket, output, surface)
            .unwrap();
        engine.remove_socket(tree, output, surface).unwrap();
        assert!(engine.links(tree).unwrap().is_empty());
        assert!(engine.inputs(output).unwrap().is_empty());
        assert!(engine.value(surface).is_err());
        assert!(engine.value(link).is_err());

        let surface2 = engine
            .create_input_socket(output, "NodeSocketShader", "Surface", "Surface")
            .unwrap();
        let shader_socket2 = engine
            .create_output_socket(bsdf, "NodeSocketShader", "BSDF", "BSDF")
            .unwrap();
        assert_eq!(
            engine.value(shader_socket2).unwrap().string("identifier"),
            "BSDF.001"
        );
        let link2 = engine
            .create_link(tree, bsdf, shader_socket2, output, surface2)
            .unwrap();
        engine.remove_node(tree, bsdf).unwrap();
        assert_eq!(engine.nodes(tree).unwrap().len(), 1);
        assert!(engine.links(tree).unwrap().is_empty());
        {
            let value = engine.value(surface2).unwrap();
            assert_eq!(value.int("flag") & SOCK_IS_LINKED, 0);
            assert_eq!(value.ptr("link"), 0);
        }
        assert!(engine.value(bsdf).is_err());
        assert!(engine.value(shader_socket2).is_err());
        assert!(engine.value(link2).is_err());

        engine.remove_node_tree(material).unwrap();
        assert!(engine.node_tree(material).unwrap().is_none());
        assert_eq!(engine.value(material).unwrap().int("use_nodes"), 0);
    }

    #[test]
    fn armature_bone_crud_and_subtree_removal() {
        let mut engine = NativeEngine::new().unwrap();
        let armature = engine.create(Kind::Armature, "Rig").unwrap();
        let root = engine
            .create_bone(armature, "Root", [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], None)
            .unwrap();
        let child = engine
            .create_bone(
                armature,
                "Spine",
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 2.0],
                Some(root),
            )
            .unwrap();
        let grandchild = engine
            .create_bone(
                armature,
                "Spine",
                [0.0, 0.0, 2.0],
                [0.0, 0.0, 3.0],
                Some(child),
            )
            .unwrap();
        {
            let value = engine.value(root).unwrap();
            assert_eq!(value.ty(), "Bone");
            assert_eq!(value.string("name"), "Root");
            assert_eq!(value.floats::<3>("head"), [0.0, 0.0, 0.0]);
            assert_eq!(value.floats::<3>("tail"), [0.0, 0.0, 1.0]);
            assert_eq!(value.float("length"), 1.0);
            assert_eq!(value.ptr("parent"), 0);
        }
        {
            let value = engine.value(child).unwrap();
            assert_eq!(value.string("name"), "Spine");
            assert_eq!(value.ptr("parent"), root.old());
            assert_eq!(value.floats::<3>("arm_head"), [0.0, 0.0, 1.0]);
            assert_eq!(value.floats::<16>("arm_mat")[14], 1.0);
        }
        {
            let value = engine.value(grandchild).unwrap();
            assert_eq!(value.string("name"), "Spine.001");
            assert_eq!(value.ptr("parent"), child.old());
        }
        assert_eq!(
            engine
                .bones(armature)
                .unwrap()
                .iter()
                .map(|handle| handle.old())
                .collect::<Vec<_>>(),
            vec![root.old(), child.old(), grandchild.old()]
        );
        assert_eq!(engine.root_bones(armature).unwrap().len(), 1);
        assert_eq!(engine.bone_children(root).unwrap().len(), 1);
        assert_eq!(
            engine.find_bone(armature, "Spine.001").unwrap().old(),
            grandchild.old()
        );

        engine.remove_bone(armature, root).unwrap();
        assert!(engine.bones(armature).unwrap().is_empty());
        assert!(engine.value(root).is_err());
        assert!(engine.value(child).is_err());
        assert!(engine.value(grandchild).is_err());
    }

    #[test]
    fn vector_socket_writes_match_sdna_field_width() {
        let mut engine = NativeEngine::new().unwrap();
        let material = engine.create(Kind::Material, "Mat").unwrap();
        engine.remove_node_tree(material).unwrap();
        let tree = engine.create_node_tree(material, "Tree").unwrap();
        let node = engine.create_node(tree, "ShaderNodeBump", "Bump").unwrap();
        let sock = engine
            .create_input_socket(node, "NodeSocketVector", "Normal", "Normal")
            .unwrap();
        let default_old = engine.value(sock).unwrap().ptr("default_value");
        let default = engine
            .handle(Key::data(material.key.owner, default_old))
            .unwrap();
        assert_eq!(
            engine
                .value(default)
                .unwrap()
                .field("value")
                .unwrap()
                .bytes()
                .len(),
            16
        );
        {
            let key = default.key;
            engine
                .edit(move |e| e.floats(key, "value", &[0.0, 0.0, 0.0, 0.5]))
                .unwrap();
        }
        engine.set_socket_vector(sock, [1.0, 2.0, 3.0]).unwrap();
        let value = engine.value(default).unwrap();
        assert_eq!(value.floats::<4>("value"), [1.0, 2.0, 3.0, 0.5]);
    }

    #[test]
    fn create_bone_rest_matrices_follow_blender_bone_space() {
        fn close(actual: &[f32], expected: &[f32]) {
            assert_eq!(actual.len(), expected.len());
            for (a, e) in actual.iter().zip(expected) {
                assert!((a - e).abs() < 1e-5, "{actual:?} != {expected:?}");
            }
        }

        let mut engine = NativeEngine::new().unwrap();
        let armature = engine.create(Kind::Armature, "Rig").unwrap();
        let root = engine
            .create_bone(armature, "Root", [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], None)
            .unwrap();
        let spine = engine
            .create_bone(
                armature,
                "Spine",
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 2.0],
                Some(root),
            )
            .unwrap();
        let side = engine
            .create_bone(
                armature,
                "Side",
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 1.0],
                Some(root),
            )
            .unwrap();
        assert!(
            engine
                .create_bone(armature, "Zero", [1.0, 2.0, 3.0], [1.0, 2.0, 3.0], None)
                .is_err()
        );

        {
            let value = engine.value(root).unwrap();
            close(&value.floats::<3>("head"), &[0.0, 0.0, 0.0]);
            close(&value.floats::<3>("tail"), &[0.0, 0.0, 1.0]);
            close(&value.floats::<3>("arm_head"), &[0.0, 0.0, 0.0]);
            close(&value.floats::<3>("arm_tail"), &[0.0, 0.0, 1.0]);
            close(
                &value.floats::<9>("bone_mat"),
                &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0],
            );
            close(
                &value.floats::<16>("arm_mat"),
                &[
                    1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                ],
            );
        }
        {
            let value = engine.value(spine).unwrap();
            close(&value.floats::<3>("head"), &[0.0, 0.0, 0.0]);
            close(&value.floats::<3>("tail"), &[0.0, 1.0, 0.0]);
            assert!(value.float("roll").abs() < 1e-5);
            close(&value.floats::<3>("arm_head"), &[0.0, 0.0, 1.0]);
            close(&value.floats::<3>("arm_tail"), &[0.0, 0.0, 2.0]);
            close(&value.floats::<1>("length"), &[1.0]);
            close(
                &value.floats::<9>("bone_mat"),
                &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            );
            close(
                &value.floats::<16>("arm_mat"),
                &[
                    1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0,
                ],
            );
        }
        {
            let value = engine.value(side).unwrap();
            close(&value.floats::<3>("head"), &[0.0, 0.0, 0.0]);
            close(&value.floats::<3>("tail"), &[1.0, 0.0, 0.0]);
            close(&value.floats::<1>("roll"), &[-std::f32::consts::FRAC_PI_2]);
            close(&value.floats::<3>("arm_head"), &[0.0, 0.0, 1.0]);
            close(&value.floats::<3>("arm_tail"), &[1.0, 0.0, 1.0]);
            close(&value.floats::<1>("length"), &[1.0]);
            close(
                &value.floats::<9>("bone_mat"),
                &[0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            );
            close(
                &value.floats::<16>("arm_mat"),
                &[
                    0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0,
                ],
            );
        }
    }

    #[test]
    fn create_modifier_defaults_match_blender_sdna() {
        let mut engine = NativeEngine::from_bytes(
            &crate::dom::ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
        let cube = engine.find(Kind::Object, "Cube").unwrap();
        engine.create_modifier(cube, "SUBSURF", "Sub").unwrap();
        engine.create_modifier(cube, "BEVEL", "Bev").unwrap();
        let mesh = engine.evaluated_mesh_named("Cube").unwrap();
        assert!(
            mesh.positions.len() > 8,
            "BEVEL defaults must not abort the stack"
        );

        let mirror = engine.create_modifier(cube, "MIRROR", "Mirror").unwrap();
        assert!((engine.value(mirror).unwrap().float("tolerance") - 0.001).abs() < 1e-9);
        let armature = engine
            .create_modifier(cube, "ARMATURE", "Armature")
            .unwrap();
        assert_eq!(engine.value(armature).unwrap().int("deformflag"), 1);
        let array = engine.create_modifier(cube, "ARRAY", "Array").unwrap();
        {
            let value = engine.value(array).unwrap();
            assert_eq!(value.int("offset_type"), 2);
            assert_eq!(value.floats::<3>("scale"), [1.0, 0.0, 0.0]);
            assert!((value.float("length") - 1.0).abs() < 1e-6);
            assert!((value.float("merge_dist") - 0.01).abs() < 1e-6);
        }
        let bevel = engine.find_modifier(cube, "Bev").unwrap();
        {
            let value = engine.value(bevel).unwrap();
            assert_eq!(value.int("mat"), -1);
            assert_eq!(value.int("affect_type"), 1);
            assert!((value.float("profile") - 0.5).abs() < 1e-6);
            assert!((value.float("bevel_angle") - std::f32::consts::FRAC_PI_6).abs() < 1e-6);
        }
        let solidify = engine
            .create_modifier(cube, "SOLIDIFY", "Solidify")
            .unwrap();
        {
            let value = engine.value(solidify).unwrap();
            assert!((value.float("offset") - 0.01).abs() < 1e-6);
            assert!((value.float("offset_fac") + 1.0).abs() < 1e-6);
            assert_eq!(value.int("flag"), 1);
        }
    }

    #[test]
    fn create_constraint_defaults_match_blender_sdna() {
        let mut engine = NativeEngine::new().unwrap();
        let object = engine.create(Kind::Object, "Cube").unwrap();
        let child = engine
            .create_constraint(object, "CHILD_OF", "Child Of")
            .unwrap();
        let data_old = engine.value(child).unwrap().ptr("data");
        let data = engine
            .handle(Key::data(object.key.owner, data_old))
            .unwrap();
        {
            let value = engine.value(data).unwrap();
            assert_eq!(value.ty(), "bChildOfConstraint");
            assert_eq!(
                value.floats::<16>("invmat"),
                [
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                ]
            );
        }
        let scale = engine
            .create_constraint(object, "COPY_SCALE", "Copy Scale")
            .unwrap();
        let data_old = engine.value(scale).unwrap().ptr("data");
        let data = engine
            .handle(Key::data(object.key.owner, data_old))
            .unwrap();
        {
            let value = engine.value(data).unwrap();
            assert_eq!(value.ty(), "bSizeLikeConstraint");
            assert_eq!(value.float("power"), 1.0);
        }
    }

    #[test]
    fn invalid_nested_requests_are_rejected() {
        let mut engine = NativeEngine::new().unwrap();
        let material = engine.create(Kind::Material, "Mat").unwrap();
        let mesh = engine.create(Kind::Mesh, "Mesh").unwrap();
        assert!(engine.create_modifier(material, "SUBSURF", "Bad").is_err());
        assert!(engine.create_modifier(mesh, "NOPE", "Bad").is_err());
        assert!(
            engine
                .create_constraint(mesh, "COPY_LOCATION", "Bad")
                .is_err()
        );
        assert!(
            engine
                .create_node(material, "ShaderNodeMath", "Bad")
                .is_err()
        );
        engine.remove_node_tree(material).unwrap();
        let tree = engine.create_node_tree(material, "Tree").unwrap();
        assert!(engine.create_node_tree(material, "Again").is_err());
        assert!(engine.create_node(tree, "ShaderNodeMath", "").is_err());
        let long_name = "x".repeat(64);
        assert!(
            engine
                .create_node(tree, "ShaderNodeMath", &long_name)
                .is_err()
        );
        let armature = engine.create(Kind::Armature, "Rig").unwrap();
        assert!(
            engine
                .create_bone(armature, "Bad", [f32::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], None,)
                .is_err()
        );
        assert!(engine.remove_bone(armature, material).is_err());
    }
}
