//! Legacy texture coordinates and vertex-group-masked displacement.
use super::{nodes_mesh::NodesContext, particles::{LegacyTexture, LegacyTextureValue}};
use ba_blend::{Blend, Value, mesh::Mesh};
use glam::{Mat3, Mat4, Vec3};

const DIR_X: i64 = 0;
const DIR_Y: i64 = 1;
const DIR_Z: i64 = 2;
const DIR_NORMAL: i64 = 3;
const DIR_RGB: i64 = 4;
pub(super) const DIR_CUSTOM_NORMAL: i64 = 5;

const MAP_LOCAL: i64 = 0;
const MAP_GLOBAL: i64 = 1;
const MAP_OBJECT: i64 = 2;
const MAP_UV: i64 = 3;

const INVERT_VGROUP: i64 = 1 << 0;

fn world(file: &Blend<'_>, nodes: &NodesContext<'_>, old: u64) -> Option<Mat4> {
    nodes.worlds.get(&old).copied()
        .or_else(|| file.object_world(old).map(|matrix| Mat4::from_cols_array_2d(&matrix)))
}

enum Mapping {
    Local,
    Transform(Mat4),
    Uv(Vec<Option<[f32; 2]>>),
}

pub(super) struct MappedTexture {
    texture: LegacyTexture,
    mapping: Mapping,
}

impl MappedTexture {
    pub(super) fn new(
        file: &Blend<'_>, raw: Value<'_>, mesh: &Mesh, object: u64, nodes: &NodesContext<'_>,
    ) -> Option<Self> {
        let tex = raw.follow("texture")?;
        let color = tex.int("type") == 8 || (tex.int("type") == 1 && tex.int("stype") == 1);
        if color && ["rfac", "gfac", "bfac", "saturation"].iter().any(|key| tex.float(key) != 1.) {
            return None;
        }
        let texture = LegacyTexture::from_tex(tex, nodes.simzone_dir)?;
        let mapping = match raw.int("texmapping") {
            MAP_LOCAL => Mapping::Local,
            MAP_GLOBAL => Mapping::Transform(world(file, nodes, object)?),
            MAP_OBJECT => {
                let target = raw.ptr("map_object");
                if target == 0 {
                    Mapping::Local
                } else {
                    let bone = raw.string("map_bone");
                    let mut transform = world(file, nodes, target)?;
                    if !bone.is_empty()
                        && let Some(pose) = nodes.poses.get(&target)
                        && let Some(&(matrix, _)) = pose.bones.get(bone)
                    {
                        transform = pose.world * matrix;
                    }
                    let transform = transform.inverse() * world(file, nodes, object)?;
                    if !transform.is_finite() { return None; }
                    Mapping::Transform(transform)
                }
            }
            MAP_UV => {
                let name = raw.string("uvlayer_name");
                let active = file.get(mesh.old).map(|source| source.string("active_uv_map_attribute"));
                let values = mesh.uv_maps.iter().find(|map| map.name == name)
                    .or_else(|| mesh.uv_maps.iter().find(|map| Some(map.name.as_str()) == active))
                    .map(|map| map.values.as_ref())
                    .unwrap_or(mesh.uvs.as_ref());
                if values.is_empty() {
                    Mapping::Local
                } else {
                    if values.len() != mesh.corner_verts.len() { return None; }
                    let mut vertex_uvs = vec![None; mesh.positions.len()];
                    for (&vertex, &uv) in mesh.corner_verts.iter().zip(values) {
                        vertex_uvs.get_mut(vertex as usize)?.get_or_insert(uv);
                    }
                    Mapping::Uv(vertex_uvs)
                }
            }
            _ => return None,
        };
        Some(Self { texture, mapping })
    }

    pub(super) fn at(&self, index: usize, position: Vec3) -> (f32, Vec3) {
        let point = match &self.mapping {
            Mapping::Local => position,
            Mapping::Transform(matrix) => matrix.transform_point3(position),
            Mapping::Uv(values) => values[index].map_or(Vec3::ZERO, |[u, v]| {
                Vec3::new(u * 2. - 1., v * 2. - 1., 0.)
            }),
        };
        let sample = self.texture.at(point);
        let intensity = sample.scalar();
        let rgb = match sample {
            LegacyTextureValue::Scalar(_) => Vec3::splat(intensity),
            LegacyTextureValue::Rgb(rgb) => rgb,
        };
        (intensity, rgb)
    }
}

pub(super) fn apply(
    file: &Blend<'_>, object: u64, old: u64, mesh: &Mesh, nodes: &NodesContext<'_>,
) -> Option<Mesh> {
    let raw = file.get(old).filter(|v| v.ty() == "DisplaceModifierData")?;
    let direction = raw.int("direction");
    let space = raw.int("space");
    let textured = raw.ptr("texture") != 0;
    let strength_orig = raw.float("strength");
    let midlevel = raw.float("midlevel");
    if !strength_orig.is_finite() || !midlevel.is_finite() {
        return None;
    }
    let verts_num = mesh.positions.len();
    if verts_num == 0 || strength_orig == 0.0 || (!textured && direction == DIR_RGB) {
        return Some(mesh.clone());
    }
    let axis = match direction {
        DIR_X => Some(Vec3::X),
        DIR_Y => Some(Vec3::Y),
        DIR_Z => Some(Vec3::Z),
        DIR_NORMAL | DIR_CUSTOM_NORMAL | DIR_RGB => None,
        _ => return None,
    };
    let global = match space {
        1 if axis.is_some() || direction == DIR_RGB => {
            Some(Mat3::from_mat4(world(file, nodes, object)?).transpose())
        }
        0 | 1 => None,
        _ => return None,
    };
    let axis = axis.map(|axis| global.map_or(axis, |matrix| matrix * axis));
    let group_name = raw.string("defgrp_name");
    let group_idx = mesh.vertex_groups.iter()
        .position(|g| g == group_name)
        .and_then(|i| u32::try_from(i).ok());
    if group_idx.is_some() && !super::modifiers::has_deform_weights(file, mesh).ok()? {
        return Some(mesh.clone());
    }
    let texture = if textured {
        Some(MappedTexture::new(file, raw, mesh, object, nodes)?)
    } else {
        None
    };

    let vert_normals: Option<Vec<[f32; 3]>> = if direction == DIR_CUSTOM_NORMAL {
        Some(super::weighted_geometry::vertex_normals(mesh)?)
    } else if direction == DIR_NORMAL {
        if mesh.normals.len() == verts_num {
            Some(mesh.normals.to_vec())
        } else {
            let mut smooth = mesh.clone();
            smooth.sharp_face.clear();
            smooth.sharp_edge.clear();
            smooth.custom_normals = None;
            let lowered = super::geometry::lower(&smooth, vec![[1; 16]]).ok()?;
            if lowered.normals.len() != verts_num {
                return None;
            }
            Some(lowered.normals.into_vec())
        }
    } else {
        None
    };

    let invert_vg = raw.int("flag") & INVERT_VGROUP != 0;
    let mut out = mesh.clone();
    out.normals.clear();

    for (i, pos_slot) in out.positions.iter_mut().enumerate() {
        let mut weight = 1.0f32;
        if let Some(g) = group_idx {
            let raw_w = mesh
                .weights
                .get(i)
                .and_then(|l| l.iter().find(|&&(idx, _)| idx == g).map(|&(_, w)| w))
                .unwrap_or(0.0);
            weight = if invert_vg { 1.0 - raw_w } else { raw_w };
            if weight == 0.0 {
                continue;
            }
        }
        let position = Vec3::from(*pos_slot);
        let (intensity, rgb) = texture.as_ref().map_or((1., Vec3::ONE), |tex| tex.at(i, position));
        let strength = strength_orig * weight;
        let movement = if direction == DIR_RGB {
            let delta = rgb - Vec3::splat(midlevel);
            global.map_or(delta, |matrix| matrix * delta) * strength
        } else {
            let delta = ((intensity - midlevel) * strength).clamp(-10000., 10000.);
            let dir = match axis {
                Some(axis) => axis,
                None => Vec3::from(vert_normals.as_ref()?[i]),
            };
            dir * delta
        };
        let next_p = position + movement;
        if !next_p.is_finite() {
            return None;
        }
        *pos_slot = next_p.to_array();
    }
    Some(out)
}
