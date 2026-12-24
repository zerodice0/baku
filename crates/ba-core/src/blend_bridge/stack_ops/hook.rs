use super::{ORIGINAL_POINT, bone_world, group, original_index, weight, world};
use crate::blend_bridge::eval::{charge, nodes_mesh::NodesContext};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    hair::curve,
    mesh::{CustomNormals, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use glam::{Mat3, Mat4, Vec3};

pub(super) fn apply(
    file: &Blend<'_>,
    object: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    nodes: &NodesContext<'_>,
    budget: &mut usize,
    authored: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing hook settings")?;
    let target = raw.ptr("object");
    let force = raw.float("force");
    if target == 0 || force == 0. || mesh.positions.is_empty() {
        return Ok(mesh.clone());
    }
    let group = group(mesh, raw.string("name")).filter(|_| !mesh.weights.is_empty());
    let flags = raw.int("flag");
    let original = mesh.colors.iter().find(|c| {
        c.name == ORIGINAL_POINT
            && c.domain == MeshDomain::Point
            && c.values.len() == mesh.positions.len()
    });
    let index_set = if raw.ptr("indexar") == 0 {
        if group.is_none() {
            return Ok(mesh.clone());
        }
        None
    } else {
        ensure!(
            authored || original.is_some(),
            "missing original vertex indices for Hook"
        );
        let field = if raw.field("indexar_num").is_some() {
            "indexar_num"
        } else {
            "totindex"
        };
        let count = usize::try_from(raw.int(field))?;
        let mut bytes = raw
            .data("indexar")
            .context("missing hook indices")?
            .as_chunks::<4>()
            .0
            .iter();
        ensure!(bytes.len() >= count, "short hook index array");
        let endian = raw.header().endian;
        Some(
            bytes
                .by_ref()
                .take(count)
                .map(|b| endian.u32(*b))
                .collect::<std::collections::HashSet<_>>(),
        )
    };
    charge(budget, mesh.positions.len())?;
    let owner = world(file, nodes, object.old)?;
    let bind = Mat4::from_cols_array(&raw.floats("parentinv"));
    let matrix = owner.inverse() * bone_world(file, nodes, target, raw.string("subtarget"))? * bind;
    ensure!(
        matrix.is_finite() && force.is_finite(),
        "invalid Hook transform"
    );
    let radius = raw.float("falloff");
    let falloff = raw.int("falloff_type");
    ensure!(
        (0..=8).contains(&falloff) && radius.is_finite(),
        "invalid Hook falloff"
    );
    let distance_space = if flags & 1 != 0 {
        Mat3::from_mat4(bind)
    } else {
        Mat3::IDENTITY
    };
    let center = distance_space * Vec3::from(raw.floats::<3>("cent"));
    let curve = if radius > 0. && falloff == 1 {
        raw.follow("curfalloff")
            .map(|c| curve::read(c).context("invalid Hook falloff curve"))
            .transpose()?
    } else {
        None
    };
    let mut result = mesh.clone();
    let mut normal_xform = result.custom_normals.as_ref().and_then(|n| {
        matches!(
            n,
            CustomNormals::Float(MeshDomain::Point | MeshDomain::Corner, _)
        )
        .then(|| vec![Mat3::IDENTITY; mesh.positions.len()])
    });
    let linear = Mat3::from_mat4(matrix);
    for (i, p) in result.positions.iter_mut().enumerate() {
        if let Some(indices) = &index_set {
            let id = if let Some(c) = original {
                original_index(c.values[i])?
            } else {
                Some(i as u32)
            };
            if id.is_none_or(|id| !indices.contains(&id)) {
                continue;
            }
        }
        let co = Vec3::from(*p);
        let mut f = force;
        if falloff != 0 && radius > 0. {
            let distance2 = (distance_space * co).distance_squared(center);
            if distance2 > radius * radius {
                continue;
            }
            let t = 1. - distance2.sqrt() / radius;
            f *= match falloff {
                1 => curve.as_ref().map_or(t, |curve| curve.eval(t)),
                2 => t * t,
                3 => t * t * (3. - 2. * t),
                4 => t.sqrt(),
                5 => t,
                6 => 1.,
                7 => (2. * t - t * t).max(0.).sqrt(),
                8 => 1. - distance2 / (radius * radius),
                _ => unreachable!(),
            };
        }
        if let Some(g) = group {
            let w = weight(mesh, i, g);
            f *= if flags & 2 == 0 { w } else { 1. - w };
        }
        if f != 0. {
            *p = co.lerp(matrix.transform_point3(co), f).to_array();
            if let Some(transforms) = &mut normal_xform {
                let blended = Mat3::IDENTITY * (1. - f) + linear * f;
                if blended.determinant().abs() > 1e-20 {
                    transforms[i] = blended.inverse().transpose();
                }
            }
        }
    }
    result.normals.clear();
    if let (Some(transforms), Some(CustomNormals::Float(domain, normals))) =
        (normal_xform, &mut result.custom_normals)
    {
        for (i, n) in normals.iter_mut().enumerate() {
            let point = if *domain == MeshDomain::Corner {
                result.corner_verts[i] as usize
            } else {
                i
            };
            *n = (transforms[point] * Vec3::from(*n))
                .normalize_or_zero()
                .to_array();
        }
    }
    Ok(result)
}
