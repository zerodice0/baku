use super::{Handle, Key, NativeEngine, Record, Result, ShimError, Value, json, number, vector};

const RELATION_FROM_HEAD: i64 = 1 << 5;

fn camera_sensor(camera: Record<'_>, name: &str) -> f32 {
    if name == "angle_y" || name == "angle" && camera.int("sensor_fit") == 2 {
        camera.float("sensor_y")
    } else {
        camera.float("sensor_x")
    }
}

pub(super) fn get(e: &NativeEngine, h: Handle, v: Record<'_>, path: &str) -> Result<Option<Value>> {
    Ok(Some(match (v.ty(), path) {
        ("Camera", "angle" | "angle_x" | "angle_y") => {
            json!(2.0 * ((camera_sensor(v, path) / 2.0) / v.float("lens")).atan())
        }
        ("bArmature", "relation_line_position") => {
            json!(if v.int("flag") & RELATION_FROM_HEAD != 0 {
                "HEAD"
            } else {
                "TAIL"
            })
        }
        ("bArmature", "is_editmode") => json!(v.ptr("edbo") != 0),
        ("Mesh" | "Curve" | "MetaBall" | "Lattice", "is_editmode") => {
            json!(e.items(super::Kind::Object).into_iter().any(|object| {
                e.value(object)
                    .is_ok_and(|ob| ob.ptr("data") == h.old() && ob.int("mode") & 1 != 0)
            }))
        }
        ("bPoseChannel", "rotation_axis_angle") => {
            let [x, y, z] = v.floats::<3>("rotAxis");
            json!([v.float("rotAngle"), x, y, z])
        }
        ("Curve" | "MetaBall", "texspace_location" | "texspace_size") => {
            let (loc, size) = if v.ty() == "Curve" {
                super::super::apimesh::curve_texspace(v)
            } else {
                (v.floats("loc"), v.floats("size"))
            };
            json!(if path == "texspace_location" {
                loc
            } else {
                size
            })
        }
        ("Curve", "active_textbox") if v.int("type") == 4 => json!(v.int("actbox")),
        ("Curve", "has_selection") if v.int("type") == 4 => {
            json!(
                v.follow("editfont")
                    .is_some_and(|edit| edit.ptr("selboxes") != 0)
            )
        }
        (
            "Curve",
            "is_select_bold" | "is_select_italic" | "is_select_underline" | "is_select_smallcaps",
        ) if v.int("type") == 4 => {
            let flag = match path {
                "is_select_bold" => 1,
                "is_select_italic" => 2,
                "is_select_underline" => 4,
                _ => 16,
            };
            json!(
                v.follow("editfont")
                    .is_some_and(|edit| edit.int("select_char_info_flag") & flag != 0)
            )
        }
        ("Object", "use_dynamic_topology_sculpting") => {
            // Blender rebuilds the sculpt session when opening a saved sculpt-mode mesh
            // with ME_SCULPT_DYNAMIC_TOPOLOGY. No runtime pointer is serialized.
            json!(
                v.int("mode") & 2 != 0
                    && v.follow("data").is_some_and(
                        |mesh| mesh.ty() == "Mesh" && mesh.int("flag") & (1 << 10) != 0
                    )
            )
        }
        ("bConstraint", "is_override_data") => json!(v.int("flag") & (1 << 11) == 0),
        ("bConstraint", "joint_bindings")
            if let Some(data) = v.follow("data").filter(|d| d.ty() == "bSplineIKConstraint") =>
        {
            let bytes = spline_ik_bytes(data)?;
            let endian = v.header().endian;
            json!(
                bytes
                    .chunks_exact(4)
                    .map(|b| f32::from_bits(endian.u32(b.try_into().unwrap())))
                    .collect::<Vec<_>>()
            )
        }
        ("bConstraint", "use_offset")
            if let Some(data) = v
                .follow("data")
                .filter(|d| d.ty() == "bRotateLikeConstraint") =>
        {
            json!(data.int("mix_mode") != 0)
        }
        ("Mesh", "use_mirror_x" | "use_mirror_y" | "use_mirror_z") => {
            json!(v.int("symmetry") & mirror_bit(path) != 0)
        }
        ("Object", "use_mesh_mirror_x" | "use_mesh_mirror_y" | "use_mesh_mirror_z") => {
            json!(
                v.follow("data").is_some_and(
                    |me| me.ty() == "Mesh" && me.int("symmetry") & mirror_bit(path) != 0
                )
            )
        }
        _ => return Ok(None),
    }))
}

fn spline_ik_bytes(data: Record<'_>) -> Result<&[u8]> {
    let count = usize::try_from(data.int("numpoints"))
        .ok()
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| ShimError::invalid("invalid spline IK binding count"))?;
    data.data("points")
        .unwrap_or_default()
        .get(..count)
        .ok_or_else(|| ShimError::invalid("truncated spline IK bindings"))
}

fn mirror_bit(path: &str) -> i64 {
    match path.as_bytes().last() {
        Some(b'x') => 1,
        Some(b'y') => 2,
        _ => 4,
    }
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let v = e.value(h)?;
    match (v.ty(), path) {
        ("Camera", "angle" | "angle_x" | "angle_y") => {
            let degrees = |x: f64| x.to_radians() as f32;
            let angle = (number(value)? as f32).clamp(degrees(0.367), degrees(172.847));
            let lens = (camera_sensor(v, path) / 2.0) / (angle * 0.5).tan();
            e.edit(|e| e.floats(h.key, "lens", &[lens]))?;
        }
        ("Curve" | "MetaBall", "texspace_location" | "texspace_size") => {
            if v.int("texflag") & 1 != 0 {
                return Err(ShimError::read_only(path));
            }
            let value = vector(value, 3)?;
            let field = if path == "texspace_size" {
                "size"
            } else {
                "loc"
            };
            e.edit(|e| e.floats(h.key, field, &value))?;
        }
        ("Curve", "active_textbox") if v.int("type") == 4 => {
            let index = value
                .as_i64()
                .ok_or_else(|| ShimError::value("expected an integer"))?
                .clamp(0, (v.int("totbox") - 1).max(0));
            e.edit(|e| e.int(h.key, "actbox", index))?;
        }
        ("Curve", "bevel_mode") => {
            let mode = match value.as_str() {
                Some("ROUND") => 0,
                Some("OBJECT") => 1,
                Some("PROFILE") => 2,
                _ => return Err(ShimError::value("expected ROUND, OBJECT or PROFILE")),
            };
            e.api_curve_set_bevel_mode(h, mode)?;
            if mode != 0 {
                e.warn_stored_rna(h, path)?;
            }
        }
        ("Camera", "custom_mode") => {
            let mode = match value.as_str() {
                Some("INTERNAL") => 0,
                Some("EXTERNAL") => 1,
                _ => return Err(ShimError::value("expected INTERNAL or EXTERNAL")),
            };
            e.camera_custom_mode_set(h, mode)?;
        }
        ("bArmature", "relation_line_position") => {
            let flag = match value.as_str() {
                Some("HEAD") => v.int("flag") | RELATION_FROM_HEAD,
                Some("TAIL") => v.int("flag") & !RELATION_FROM_HEAD,
                _ => return Err(ShimError::value("expected HEAD or TAIL")),
            };
            e.edit(|e| e.int(h.key, "flag", flag))?;
        }
        ("bPoseChannel", "rotation_axis_angle") => {
            let a = vector(value, 4)?;
            e.edit(|e| {
                e.floats(h.key, "rotAngle", &a[..1])?;
                e.floats(h.key, "rotAxis", &a[1..])
            })?;
        }
        ("bConstraint", "use_offset")
            if let Some(data) = v
                .follow("data")
                .filter(|d| d.ty() == "bRotateLikeConstraint") =>
        {
            let enabled = value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected a boolean"))?;
            if enabled != (data.int("mix_mode") != 0) {
                let key = Key::data(h.owner(), data.old());
                e.edit(|e| e.int(key, "mix_mode", i64::from(enabled)))?;
            }
        }
        ("bConstraint", "joint_bindings")
            if let Some(data) = v.follow("data").filter(|d| d.ty() == "bSplineIKConstraint") =>
        {
            let count = spline_ik_bytes(data)?.len() / 4;
            let values = vector(value, count)?;
            if count != 0 {
                let key = Key::data(h.owner(), data.ptr("points"));
                let endian = v.header().endian;
                e.edit(|e| {
                    for (dst, value) in e.bytes_mut(key)?.chunks_exact_mut(4).zip(values) {
                        dst.copy_from_slice(&match endian {
                            ba_blend::Endian::Little => value.to_le_bytes(),
                            ba_blend::Endian::Big => value.to_be_bytes(),
                        });
                    }
                    Ok(())
                })?;
            }
        }
        ("Mesh", "use_mirror_x" | "use_mirror_y" | "use_mirror_z") => {
            let bit = mirror_bit(path);
            let enabled = value.as_bool().ok_or_else(|| ShimError::value("expected a boolean"))?;
            let flags = (v.int("symmetry") & !bit) | (i64::from(enabled) * bit);
            e.edit(|e| e.int(h.key, "symmetry", flags))?;
        }
        ("Object", "use_mesh_mirror_x" | "use_mesh_mirror_y" | "use_mesh_mirror_z") => {
            let Some(mesh) = v.follow("data").filter(|data| data.ty() == "Mesh") else {
                return Ok(true);
            };
            let bit = mirror_bit(path);
            if bit != 1 && v.int("mode") == 8 && mesh.int("editflag") & (1 << 0) != 0 {
                return Err(ShimError::read_only(path));
            }
            let enabled = value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected a boolean"))?;
            let key = Key::id(mesh.old());
            let flag = (mesh.int("symmetry") & !bit) | (i64::from(enabled) * bit);
            e.writable(e.handle(key)?)?;
            e.edit(|e| e.int(key, "symmetry", flag))?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
