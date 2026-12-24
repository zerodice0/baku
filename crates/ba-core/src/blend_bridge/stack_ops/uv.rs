use super::{bone_world, face_normal, group, weight, world};
use crate::blend_bridge::eval::{charge, nodes_mesh::NodesContext};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{Float2Attribute, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use glam::{Mat4, Vec2, Vec3, Vec4};
use std::sync::Arc;

fn active_uv(mesh: &Mesh) -> &str {
    mesh.uv_maps
        .iter()
        .find(|l| Arc::ptr_eq(&l.values, &mesh.uvs))
        .or_else(|| mesh.uv_maps.iter().find(|l| l.values == mesh.uvs))
        .or_else(|| mesh.uv_maps.first())
        .map_or("", |l| l.name.as_str())
}

fn set_uv(mesh: &Mesh, name: &str, data: Vec<[f32; 2]>) -> Mesh {
    let mut output = mesh.clone();
    let uv = Float2Attribute {
        name: name.into(),
        domain: MeshDomain::Corner,
        values: data.into(),
    };
    let active = active_uv(mesh);
    if active.is_empty() || name == active {
        output.uvs = uv.values.clone();
    }
    for layers in [&mut output.uv_maps, &mut output.float2_attributes] {
        if let Some(layer) = layers
            .iter_mut()
            .find(|l| l.name == name && l.domain == MeshDomain::Corner)
        {
            layer.values = uv.values.clone();
        } else {
            layers.push(uv.clone());
        }
    }
    output
}

pub(super) fn warp(
    file: &Blend<'_>,
    _: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    nodes: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing UV Warp settings")?;
    let name = raw.string("uvlayer_name");
    let active = active_uv(mesh);
    let name = if mesh.uv_map(name).is_some() {
        name
    } else {
        active
    };
    let values = mesh
        .uv_map(name)
        .map_or(mesh.uvs.as_ref(), |l| l.values.as_ref());
    if values.is_empty() {
        return Ok(mesh.clone());
    }
    charge(budget, mesh.corner_verts.len())?;
    let center = Vec2::from(raw.floats::<2>("center"));
    let offset = Vec2::from(raw.floats::<2>("offset"));
    let scale = Vec2::from(raw.floats::<2>("scale"));
    let rotation = raw.float("rotation");
    let (src, dst) = (raw.ptr("object_src"), raw.ptr("object_dst"));
    let axis_u = usize::try_from(raw.int("axis_u"))?;
    let axis_v = usize::try_from(raw.int("axis_v"))?;
    ensure!(
        axis_u < 3 && axis_v < 3 && axis_u != axis_v,
        "invalid UV Warp axes"
    );
    let object_warp = if src != 0 && dst != 0 {
        Some(
            bone_world(file, nodes, dst, raw.string("bone_dst"))?.inverse()
                * bone_world(file, nodes, src, raw.string("bone_src"))?,
        )
    } else {
        None
    };
    ensure!(
        center.is_finite()
            && offset.is_finite()
            && scale.is_finite()
            && rotation.is_finite()
            && object_warp.is_none_or(|m| m.is_finite()),
        "invalid UV Warp transform"
    );
    let group = group(mesh, raw.string("vgroup_name")).filter(|_| !mesh.weights.is_empty());
    let invert = raw.int("flag") & 1 != 0;
    let rot = Vec2::from_angle(rotation);
    let output = values
        .iter()
        .zip(&mesh.corner_verts)
        .map(|(&uv, &v)| {
            let uv = Vec2::from(uv);
            let mut q = rot.rotate(uv + offset - center) * scale + center;
            if let Some(matrix) = object_warp {
                let mut p = Vec3::ZERO;
                p[axis_u] = q.x - center.x;
                p[axis_v] = q.y - center.y;
                let p = matrix.transform_point3(p);
                q = Vec2::new(p[axis_u], p[axis_v]) + center;
            }
            let w = group.map_or(1., |g| {
                let w = weight(mesh, v as usize, g);
                if invert { 1. - w } else { w }
            });
            uv.lerp(q, w).to_array()
        })
        .collect();
    Ok(set_uv(mesh, name, output))
}

struct Projector {
    inverse: Mat4,
    normal: Vec3,
    image: Vec2,
    shift: Vec2,
    perspective: bool,
}

impl Projector {
    fn project(&self, p: Vec3) -> Result<[f32; 2]> {
        let p = self.inverse.transform_point3(p);
        let z = if self.perspective { -p.z } else { 1. };
        ensure!(
            z.abs() > 1e-12,
            "UV Project point lies on the perspective plane"
        );
        Ok((p.truncate() / z / self.image - self.shift + Vec2::splat(0.5)).to_array())
    }
}

fn camera(file: &Blend<'_>, old: u64, aspect: Vec2, scale: Vec2, p: &mut Projector) -> Result<()> {
    let raw = file
        .get(old)
        .and_then(|o| o.follow("data"))
        .context("missing UV camera projector")?;
    let kind = raw.int("type");
    ensure!(
        kind == 0 || kind == 1,
        "panoramic and custom UV Project cameras are unsupported"
    );
    p.perspective = kind == 0;
    let fit = raw.int("sensor_fit");
    let horizontal = fit == 1 || fit == 0 && aspect.x >= aspect.y;
    let image_ratio = Vec2::new(1., aspect.y / aspect.x);
    let size = if kind == 1 {
        raw.float("ortho_scale")
    } else {
        raw.float(if fit == 2 { "sensor_y" } else { "sensor_x" }) / raw.float("lens")
    };
    let viewfac = if horizontal { 1. } else { image_ratio.y };
    p.image = image_ratio * scale * (size / viewfac);
    p.shift = Vec2::from_array([raw.float("shiftx"), raw.float("shifty")]) * viewfac / image_ratio;
    ensure!(
        p.image.is_finite() && p.image.min_element() > 0. && p.shift.is_finite(),
        "invalid UV Project camera settings"
    );
    Ok(())
}

pub(super) fn project(
    file: &Blend<'_>,
    object: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    nodes: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing UV Project settings")?;
    let mut projectors = Vec::new();
    let aspect = Vec2::new(raw.float("aspectx"), raw.float("aspecty"));
    let scale = Vec2::new(raw.float("scalex"), raw.float("scaley"));
    let aspect = Vec2::from_array(aspect.to_array().map(|a| if a == 0. { 1. } else { a }));
    let scale = Vec2::from_array(scale.to_array().map(|a| if a == 0. { 1. } else { a }));
    let proj = raw
        .field("projectors")
        .context("missing UV Project projector array")?;
    let count = if raw.field("projectors_num").is_some() {
        raw.int("projectors_num")
    } else {
        raw.int("num_projectors")
    };
    for i in 0..count.clamp(0, 10) as usize {
        let id = proj.at(i).map_or(0, |v| v.ptr(""));
        if id == 0 {
            continue;
        }
        let world = world(file, nodes, id)?;
        let inverse = world.inverse();
        ensure!(inverse.is_finite(), "invalid UV projector transform");
        let mut p = Projector {
            inverse,
            normal: (world * Vec4::Z).truncate(),
            image: Vec2::splat(2.),
            shift: Vec2::ZERO,
            perspective: false,
        };
        if file.get(id).is_some_and(|v| v.int("type") == 11) {
            camera(file, id, aspect, scale, &mut p)?;
        }
        projectors.push(p);
    }
    if projectors.is_empty() {
        return Ok(mesh.clone());
    }
    charge(budget, mesh.corner_verts.len() + mesh.positions.len())?;
    let world = world(file, nodes, object.old)?;
    let world_coords: Vec<_> = mesh
        .positions
        .iter()
        .map(|&p| world.transform_point3(p.into()))
        .collect();
    let mut output = Vec::with_capacity(mesh.corner_verts.len());
    for f in 0..mesh.face_count() {
        let face = mesh.face_verts(f).context("invalid UV Project face")?;
        let normal = face_normal(mesh, face);
        let projector = projectors
            .iter()
            .reduce(|a, b| {
                if b.normal.dot(normal) > a.normal.dot(normal) {
                    b
                } else {
                    a
                }
            })
            .unwrap();
        for &v in face {
            output.push(projector.project(world_coords[v as usize])?);
        }
    }
    let name = raw.string("uvlayer_name");
    let name = if !name.is_empty() {
        name
    } else {
        let a = active_uv(mesh);
        if a.is_empty() { "Float2" } else { a }
    };
    ensure!(
        !mesh
            .float2_attributes
            .iter()
            .any(|u| u.name == name && u.domain != MeshDomain::Corner),
        "UV Project layer name collides with an attribute"
    );
    Ok(set_uv(mesh, name, output))
}
