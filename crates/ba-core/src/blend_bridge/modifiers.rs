//! Decode only the render settings represented by ba-geonodes-gpu.
//! Unsupported options abort this object's stack rather than applying a prefix.
use ba_blend::{
    Blend,
    scene::{ModifierSummary, Object},
};
use ba_geonodes_gpu::{
    Array, Bevel, Direction, Displace, Mirror, Modifier, Solidify, Subsurf, Texture,
};
use glam::{Mat4, Vec3};

#[path = "modifier_geometry.rs"]
mod modifier_geometry;
pub(super) use modifier_geometry::{bounds_size, mirror_axis_matrix};
use modifier_geometry::{fit_length_count, object_offset_matrix};

#[derive(Clone, Debug)]
pub(super) struct Wave {
    pub flag: i64,
    pub startx: f32,
    pub starty: f32,
    pub height: f32,
    pub width: f32,
    pub narrow: f32,
    pub speed: f32,
    pub damp: f32,
    pub falloff: f32,
    pub timeoffs: f32,
    pub lifetime: f32,
    pub defgrp_name: String,
    pub objectcenter: u64,
}

pub(super) fn decode_wave(v: ba_blend::Value<'_>) -> Option<Wave> {
    if v.ty() != "WaveModifierData" {
        return None;
    }
    let flag = v.int("flag");
    let values = [
        v.float("startx"),
        v.float("starty"),
        v.float("height"),
        v.float("width"),
        v.float("narrow"),
        v.float("speed"),
        v.float("damp"),
        v.float("falloff"),
        v.float("timeoffs"),
        v.float("lifetime"),
    ];
    if !values.iter().all(|value| value.is_finite()) {
        return None;
    }
    Some(Wave {
        flag,
        startx: values[0],
        starty: values[1],
        height: values[2],
        width: values[3],
        narrow: values[4],
        speed: values[5],
        damp: values[6],
        falloff: values[7],
        timeoffs: values[8],
        lifetime: values[9],
        defgrp_name: v.string("defgrp_name").to_owned(),
        objectcenter: v.ptr("objectcenter"),
    })
}

#[allow(dead_code)]
pub(super) fn decode(
    file: &Blend<'_>,
    owner: &Object,
    mesh: &ba_blend::mesh::Mesh,
    m: &ModifierSummary,
) -> Option<Modifier> {
    decode_checked(file, owner, mesh, m).ok()
}

pub(super) fn decode_checked(
    file: &Blend<'_>,
    owner: &Object,
    mesh: &ba_blend::mesh::Mesh,
    m: &ModifierSummary,
) -> Result<Modifier, String> {
    let Some(v) = file.get(m.old) else {
        return Err(format!("{} is unsupported", m.kind));
    };
    let ty = v.ty();
    let flags = if m.kind == "ARRAY" {
        v.int("flags")
    } else {
        v.int("flag")
    };
    match ty {
        "SubsurfModifierData" => {
            if !(matches!(v.int("subdivType"), 0 | 1)
                && matches!(v.int("boundary_smooth"), 0 | 1))
            {
                return Err(
                    "SubsurfModifierData subdivision type or boundary mode is unsupported"
                        .to_string(),
                );
            }
            let mut levels = match file.evaluation() {
                ba_blend::scene::InstanceMode::Viewport => m.levels,
                ba_blend::scene::InstanceMode::Render => m.render_levels,
            }
            .ok_or_else(|| "SubsurfModifierData subdivision levels are missing".to_string())?;
            if let Some(cap) = super::simplify_subdiv_cap(file) {
                levels = levels.min(cap);
            }
            Ok(Modifier::Subsurf(Subsurf {
                levels,
                simple: m.simple,
            }))
        }
        "ArrayModifierData" => {
            let (constant, relative, offset_ptr) = array_offsets(v).ok_or_else(|| {
                "ArrayModifierData fit or offset configuration is unsupported"
                    .to_string()
            })?;
            let object = if offset_ptr != 0 {
                let owner_world = file.object_world(owner.old).ok_or_else(|| {
                    "ArrayModifierData owner transform is unavailable".to_string()
                })?;
                let offset_world = file.object_world(offset_ptr).ok_or_else(|| {
                    "ArrayModifierData offset object transform is unavailable".to_string()
                })?;
                object_offset_matrix(
                    Mat4::from_cols_array_2d(&owner_world),
                    Mat4::from_cols_array_2d(&offset_world),
                )
                .ok_or_else(|| "ArrayModifierData offset transform is unsupported".to_string())?
            } else {
                Mat4::IDENTITY
            };
            let fit_type = v.int("fit_type");
            let count = if fit_type == 0 {
                m.count.ok_or_else(|| "ArrayModifierData count is missing".to_string())?
            } else {
                let size = bounds_size(mesh)
                    .ok_or_else(|| "ArrayModifierData fit bounds are unsupported".to_string())?;
                let mut length = v.float("length");
                if fit_type == 2 {
                    let curve = v.ptr("curve_ob");
                    if curve != 0 {
                        let object = file.get(curve)
                            .ok_or_else(|| "ArrayModifierData curve object is unavailable".to_string())?;
                        let empty = object.list("modifiers").next().is_none()
                            && object.follow("data").is_some_and(|data| {
                                data.ty() == "Curve" && data.list("nurb").next().is_none()
                            });
                        if !empty {
                            let matrix = Mat4::from_cols_array_2d(&file.object_world(curve)
                                .ok_or_else(|| "ArrayModifierData curve transform is unavailable".to_string())?);
                            let path = ba_blend::curves::DeformPath::read(file, curve)
                                .ok_or_else(|| "ArrayModifierData fit curve is unsupported".to_string())?;
                            let scale = matrix.transform_vector3(Vec3::splat(1. / 3f32.sqrt())).length();
                            length = path.length() * scale;
                        }
                    }
                }
                fit_length_count(
                    length,
                    constant + relative * size,
                    object,
                    mesh.positions.len(),
                )
                .ok_or_else(|| "ArrayModifierData fit length is unsupported".to_string())?
            };
            Ok(Modifier::Array(Array {
                count,
                constant,
                relative,
                object,
                merge: (flags & 1 != 0).then(|| v.float("merge_dist")),
            }))
        }
        "MirrorModifierData" => {
            let axes = m
                .axes
                .ok_or_else(|| "MirrorModifierData axes are missing".to_string())?;
            let merge = (flags & 128 == 0).then(|| v.float("tolerance"));
            Ok(Modifier::Mirror(Mirror {
                axes,
                bisect: false,
                merge,
            }))
        }
        "SolidifyModifierData" => {
            if v.int("mode") != 0 || flags & !(15 | 32 | 64 | 128) != 0 {
                return Err("SolidifyModifierData mode or shell flags are unsupported".to_string());
            }
            let thickness = m
                .thickness
                .ok_or_else(|| "SolidifyModifierData thickness is missing".to_string())?;
            Ok(Modifier::Solidify(Solidify {
                thickness,
                offset: v.float("offset_fac"),
                rim: flags & 1 != 0,
            }))
        }
        "BevelModifierData" => {
            if !(v.int("val_flags") == 0
                && v.int("profile_type") == 0
                && matches!(v.int("lim_flags"), 0 | 8 | 16)
                && (v.int("mat") < 0 || (v.int("lim_flags") == 8 && v.int("affect_type") != 0))
                && v.int("miter_inner") == 0
                && matches!(v.int("miter_outer"), 0 | 2)
                && v.int("vmesh_method") == 0
                // DNA stores the harden bit in a signed short. It affects
                // the generated loop normals, not the selected edges.
                && (v.int("flags") as u16) & !(4 | (1 << 13) | (1 << 15)) == 0
                && (0.0..=1.0).contains(&v.float("profile"))
                && matches!(m.segments, Some(1..=1000)))
            {
                return Err("BevelModifierData option is unsupported".to_string());
            }
            let width = m
                .width
                .ok_or_else(|| "BevelModifierData width is missing".to_string())?;
            let segments = m
                .segments
                .ok_or_else(|| "BevelModifierData segments are missing".to_string())?;
            Ok(Modifier::Bevel(
                if v.field("affect_type").is_some() && v.int("affect_type") == 0 {
                    Bevel::vertices(width, segments)
                } else {
                    Bevel::edges(width, segments)
                },
            ))
        }
        "DisplaceModifierData" => {
            let direction = local_displace_direction(v)
                .ok_or_else(|| "DisplaceModifierData option is unsupported".to_string())?;
            let texture = if v.ptr("texture") == 0 {
                Texture::Height {
                    size: [1, 1],
                    pixels: vec![1.],
                }
            } else {
                let raw = v.follow("texture").ok_or_else(|| {
                    "DisplaceModifierData texture is unavailable".to_string()
                })?;
                texture(raw)
                    .ok_or_else(|| "DisplaceModifierData option is unsupported".to_string())?
            };
            Ok(Modifier::Displace(Displace {
                direction,
                texture,
                strength: v.float("strength"),
                midlevel: v.float("midlevel"),
            }))
        }
        _ => Err(format!("{ty} is unsupported")),
    }
}

pub(super) fn has_deform_weights(file: &Blend<'_>, mesh: &ba_blend::mesh::Mesh) -> ba_blend::Result<bool> {
    if mesh.weights.iter().any(|row| !row.is_empty()) {
        return Ok(true);
    }
    file.get(mesh.old).filter(|raw| raw.ty() == "Mesh")
        .map_or(Ok(false), |raw| ba_blend::mesh::has_deform_weights(file, raw))
}

fn array_offsets(raw: ba_blend::Value<'_>) -> Option<(Vec3, Vec3, u64)> {
    let mode = raw.int("offset_type");
    if !matches!(raw.int("fit_type"), 0..=2) || mode & !7 != 0 {
        return None;
    }
    let offset = |bit, field| {
        if mode & bit != 0 { Vec3::from(raw.floats::<3>(field)) } else { Vec3::ZERO }
    };
    Some((offset(1, "offset"), offset(2, "scale"), if mode & 4 != 0 { raw.ptr("offset_ob") } else { 0 }))
}

#[derive(Clone, Copy)]
pub(super) struct MirrorUv {
    flags: i64,
    center_offset: [f32; 2],
    copy_offset: [f32; 2],
}

impl MirrorUv {
    pub(super) fn new(raw: ba_blend::Value<'_>) -> Option<Self> {
        let flags = raw.int("flag");
        let copy_offset = raw.floats::<2>("uv_offset_copy");
        (flags & 6 != 0 || copy_offset != [0.; 2]).then(|| Self {
            flags,
            center_offset: raw.floats::<2>("uv_offset"),
            copy_offset,
        })
    }

    pub(super) fn transform(self, uv: &mut [[f32; 2]]) {
        for corner in uv {
            for (axis, value) in corner.iter_mut().enumerate() {
                if self.flags & (2 << axis) != 0 {
                    *value = if self.flags & (1 << 14) == 0 {
                        1. - *value
                    } else {
                        value.ceil() - *value % 1.
                    } + self.center_offset[axis];
                }
                *value += self.copy_offset[axis];
            }
        }
    }
}

/// The subset of modifier settings with a direct, independent column plan.
pub(crate) enum DirectModifier {
    /// Already evaluated point positions of a deformation that keeps the
    /// stored topology.
    Positions(Vec<[f32; 3]>),
    Displace(Option<Vec3>),
    Array(Array),
    Mirror(Mat4),
}

pub(crate) fn direct_modifier(raw: ba_blend::Value<'_>) -> Option<DirectModifier> {
    match raw.ty() {
        "DisplaceModifierData" => constant_axis_displace(raw).map(DirectModifier::Displace),
        "ArrayModifierData" if raw.int("fit_type") == 0 && raw.int("flags") & 1 == 0
            && raw.ptr("start_cap") == 0 && raw.ptr("end_cap") == 0 => {
            let (constant, relative, offset) = array_offsets(raw)?;
            if offset != 0 || raw.field("count").is_none() || raw.floats::<2>("uv_offset") != [0.; 2] {
                return None;
            }
            let count = raw.int("count").clamp(0, u32::MAX as i64) as u32;
            Some(DirectModifier::Array(Array { count, constant, relative, object: Mat4::IDENTITY, merge: None }))
        }
        "MirrorModifierData" if raw.ptr("mirror_ob") == 0
            && raw.int("flag") & (7 << 8) == 0 && MirrorUv::new(raw).is_none() => {
            let flags = raw.int("flag");
            if flags & 128 == 0 {
                return None;
            }
            let axes = (flags >> 3) & 7;
            let axis = match axes {
                1 => 0,
                2 => 1,
                4 => 2,
                _ => return None,
            };
            mirror_axis_matrix(Mat4::IDENTITY, Mat4::IDENTITY, axis).map(DirectModifier::Mirror)
        }
        _ => None,
    }
}

fn local_displace_direction(raw: ba_blend::Value<'_>) -> Option<Direction> {
    if raw.int("texmapping") != 0 || raw.int("space") != 0 || !raw.string("defgrp_name").is_empty() {
        return None;
    }
    Some(match raw.int("direction") {
        0 => Direction::X,
        1 => Direction::Y,
        2 => Direction::Z,
        3 => Direction::Normal,
        _ => return None,
    })
}

// `Some(None)` denotes the evaluator's zero-strength pass-through, including
// unchanged sign bits. A local, textureless axis operation needs no cage data.
fn constant_axis_displace(raw: ba_blend::Value<'_>) -> Option<Option<Vec3>> {
    if raw.ptr("texture") != 0 {
        return None;
    }
    let axis = match local_displace_direction(raw)? {
        Direction::X => glam::Vec3::X,
        Direction::Y => glam::Vec3::Y,
        Direction::Z => glam::Vec3::Z,
        Direction::Normal => return None,
    };
    let strength = raw.float("strength");
    let midlevel = raw.float("midlevel");
    if !strength.is_finite() || !midlevel.is_finite() {
        return None;
    }
    if strength == 0. {
        return Some(None);
    }
    let shift = axis * (strength * (1. - midlevel));
    shift.is_finite().then_some(Some(shift))
}

// Only local-space procedural inputs with a matching scalar field are
// representable. Image maps require a separate sampling and UV domain.
fn texture(tex: ba_blend::Value<'_>) -> Option<Texture> {
    if tex.ty() != "Tex"
        || tex.int("use_nodes") != 0
        || tex.int("flag") & 1 != 0
        || ["bright", "contrast", "saturation"]
            .iter()
            .any(|name| tex.float(name) != 1.)
    {
        return None;
    }
    let scale = tex.float("noisesize").recip();
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    match tex.int("type") {
        1 if tex.int("noisetype") == 0 && (0..=30).contains(&tex.int("noisedepth")) => {
            Some(Texture::Noise {
                scale,
                detail: tex.int("noisedepth") as u32,
                roughness: 0.5,
            })
        }
        12 if tex.int("vn_distm") == 0
            && tex.int("vn_coltype") == 0
            && tex.float("vn_w1") == 1.
            && ["vn_w2", "vn_w3", "vn_w4"]
                .iter()
                .all(|key| tex.float(key) == 0.) =>
        {
            Some(Texture::Voronoi { scale })
        }
        _ => None,
    }
}
