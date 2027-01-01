use super::{
    UsdAttr, UsdInterpolation, UsdMeshFrame, UsdMeshPrim, UsdValue, build_mesh, normalize_path,
    select_prim, with_stage,
};
use openusd::{
    tf::Token,
    usd::{InterpolationType, Prim, PrimPredicate, Stage, TimeCode},
    vt::Value,
};
use std::path::Path;

/// Sample object-local geometry from the same composed stage used by asset import.
pub fn read_composed_mesh_local(
    bytes: Vec<u8>,
    origin: &Path,
    load: &impl Fn(&str) -> Result<Vec<u8>, String>,
    object_path: &str,
    time: f64,
    interpolate: bool,
    scale: f32,
) -> Result<UsdMeshFrame, String> {
    read_composed_cache_mesh(bytes, origin, load, object_path, time, &super::MeshSeqReadOptions {
        interpolate, scale, ..Default::default()
    })
}

pub fn read_composed_cache_mesh(
    bytes: Vec<u8>,
    origin: &Path,
    load: &impl Fn(&str) -> Result<Vec<u8>, String>,
    object_path: &str,
    time: f64,
    opts: &super::MeshSeqReadOptions<'_>,
) -> Result<UsdMeshFrame, String> {
    with_stage(bytes, origin, load, |stage, _| {
        let prim = find_mesh(stage, object_path)?;
        let t = TimeCode::new(time);
        let topology_varying = !fixed_topology(&prim, t)?;
        if !opts.interpolate || topology_varying {
            stage.set_interpolation(InterpolationType::Held);
        }
        let mut sampled = UsdMeshPrim {
            path: prim.path().to_string(),
            ..Default::default()
        };
        for attr in prim.authored_attributes().map_err(|e| e.to_string())? {
            let name = attr.name();
            let base = name.strip_suffix(":indices").unwrap_or(name);
            let primvar = base.strip_prefix("primvars:");
            let velocity = opts.read_velocity && match opts.velocity_name {
                "" | ".velocities" | "velocities" => matches!(base, "velocities" | "primvars:v" | "primvars:velocity"),
                velocity => base == velocity || primvar == Some(velocity),
            };
            let geometry = matches!(base, "points" | "faceVertexIndices" | "faceVertexCounts"
                | "normals" | "primvars:normals" | "cornerIndices" | "cornerSharpnesses")
                || (opts.read_poly && matches!(base, "creaseIndices" | "creaseLengths" | "creaseSharpnesses"));
            let named = primvar.is_some_and(|layer| {
                (opts.read_uv || opts.read_color || opts.read_attributes)
                    && opts.attribute_names.is_none_or(|names| names.contains(&layer))
            });
            if !(geometry || velocity || named) { continue; }
            let Some(value) = attr
                .get_at::<Value>(t)
                .map_err(|e| format!("{}.{name}: {e}", prim.path()))?
            else {
                continue;
            };
            let ty = attr.type_name().map_err(|e| e.to_string())?;
            let Some(value) = array(value, ty.as_ref().map_or("", |t| t.as_str())) else {
                continue;
            };
            let interpolation = attr
                .metadata::<Token>("interpolation")
                .map_err(|e| e.to_string())?
                .map(|s| UsdInterpolation::from_str(s.as_str()));
            sampled.attrs.insert(
                name.to_owned(),
                UsdAttr {
                    default: Some(value),
                    interpolation,
                    ..Default::default()
                },
            );
        }
        if prim
            .attribute("orientation")
            .get_at::<Token>(t)
            .map_err(|e| e.to_string())?
            .is_some_and(|v| v.as_str() == "leftHanded")
        {
            reverse_winding(&mut sampled)?;
        }
        let mut frame = build_mesh(&sampled, None, time, opts)?;
        frame.topology_varying = topology_varying;
        Ok(frame)
    })
}

fn reverse_winding(mesh: &mut UsdMeshPrim) -> Result<(), String> {
    let counts = mesh
        .attrs
        .remove("faceVertexCounts")
        .ok_or("missing left-handed face counts")?;
    if let Some(UsdValue::Int(counts)) = &counts.default {
        let total = counts
            .iter()
            .try_fold(0usize, |n, &c| n.checked_add(usize::try_from(c).ok()?))
            .ok_or("invalid left-handed USD face counts")?;
        let varyings: Vec<_> = mesh
            .attrs
            .iter()
            .filter(|(_, a)| a.interpolation == Some(UsdInterpolation::FaceVarying))
            .map(|(name, _)| name.clone())
            .collect();
        let mut targets = vec!["faceVertexIndices".to_string()];
        for name in varyings {
            let indices = format!("{name}:indices");
            targets.push(if mesh.attrs.contains_key(&indices) {
                indices
            } else {
                name
            });
        }
        for name in targets {
            let Some(attr) = mesh
                .attrs
                .get_mut(&name)
                .and_then(|attr| attr.default.as_mut())
            else {
                continue;
            };
            if attr.len() != total {
                continue;
            }
            let mut start = 0;
            for &count in counts {
                let stop = start + count as usize;
                match attr {
                    UsdValue::Bool(v) => v[start..stop].reverse(),
                    UsdValue::Int(v) => v[start..stop].reverse(),
                    UsdValue::Float(v) => v[start..stop].reverse(),
                    UsdValue::Vec2(v) | UsdValue::TexCoord2(v) => v[start..stop].reverse(),
                    UsdValue::Vec3(v) | UsdValue::Color3(v) => v[start..stop].reverse(),
                    UsdValue::Vec4(v) | UsdValue::Color4(v) => v[start..stop].reverse(),
                }
                start = stop;
            }
        }
    }
    mesh.attrs.insert("faceVertexCounts".into(), counts);
    Ok(())
}

fn find_mesh(stage: &Stage, path: &str) -> Result<Prim, String> {
    let wanted = normalize_path(path);
    let mesh = |p: &Prim| {
        p.type_name()
            .is_ok_and(|ty| ty.is_some_and(|s| s.as_str() == "Mesh"))
    };
    if !wanted.is_empty()
        && let Ok(prim) = stage.prim(wanted.as_str())
        && mesh(&prim)
    {
        return Ok(prim);
    }
    let mut matches = Vec::new();
    stage
        .traverse(PrimPredicate::DEFAULT, |path| {
            if let Ok(prim) = stage.prim(path.clone())
                && mesh(&prim)
            {
                matches.push(UsdMeshPrim {
                    path: path.to_string(),
                    ..Default::default()
                });
            }
        })
        .map_err(|e| e.to_string())?;
    let selected = (!matches.is_empty())
        .then(|| select_prim(&matches, &wanted))
        .flatten()
        .ok_or_else(|| format!("object_path '{path}' not found in the composed USD stage"))?;
    stage
        .prim(selected.path.as_str())
        .map_err(|e| e.to_string())
}

fn fixed_topology(p: &Prim, t: TimeCode) -> Result<bool, String> {
    let range = p
        .attribute("points")
        .bracketing_time_samples(t)
        .map_err(|e| e.to_string())?;
    let Some((lo, hi)) = range.filter(|(a, b)| a != b) else {
        return Ok(true);
    };
    for key in ["faceVertexCounts", "faceVertexIndices"] {
        let attr = p.attribute(key);
        if attr
            .get_at::<Vec<i32>>(TimeCode::new(lo))
            .map_err(|e| e.to_string())?
            != attr
                .get_at::<Vec<i32>>(TimeCode::new(hi))
                .map_err(|e| e.to_string())?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn array(value: Value, ty: &str) -> Option<UsdValue> {
    let vec2 = |v| {
        if ty.starts_with("texCoord2") {
            UsdValue::TexCoord2(v)
        } else {
            UsdValue::Vec2(v)
        }
    };
    let vec3 = |v| {
        if ty.starts_with("color3") {
            UsdValue::Color3(v)
        } else {
            UsdValue::Vec3(v)
        }
    };
    let vec4 = |v| {
        if ty.starts_with("color4") {
            UsdValue::Color4(v)
        } else {
            UsdValue::Vec4(v)
        }
    };
    Some(match value {
        Value::Bool(v) => UsdValue::Bool(vec![v]),
        Value::Int(v) => UsdValue::Int(vec![v]),
        Value::Float(v) => UsdValue::Float(vec![v]),
        Value::Double(v) => UsdValue::Float(vec![v as f32]),
        Value::Half(v) => UsdValue::Float(vec![v.to_f32()]),
        Value::Vec2f(v) => vec2(vec![[v.x, v.y]]),
        Value::Vec3f(v) => vec3(vec![[v.x, v.y, v.z]]),
        Value::Vec4f(v) => vec4(vec![[v.x, v.y, v.z, v.w]]),
        Value::BoolVec(v) => UsdValue::Bool(v),
        Value::IntVec(v) => UsdValue::Int(v),
        Value::FloatVec(v) => UsdValue::Float(v),
        Value::DoubleVec(v) => UsdValue::Float(v.into_iter().map(|x| x as f32).collect()),
        Value::HalfVec(v) => UsdValue::Float(v.into_iter().map(|x| x.to_f32()).collect()),
        Value::Vec2fVec(v) => vec2(v.into_iter().map(|x| [x.x, x.y]).collect()),
        Value::Vec3fVec(v) => vec3(v.into_iter().map(|x| [x.x, x.y, x.z]).collect()),
        Value::Vec4fVec(v) => vec4(v.into_iter().map(|x| [x.x, x.y, x.z, x.w]).collect()),
        Value::Vec2dVec(v) => vec2(v.into_iter().map(|x| [x.x as f32, x.y as f32]).collect()),
        Value::Vec3dVec(v) => vec3(
            v.into_iter()
                .map(|x| [x.x as f32, x.y as f32, x.z as f32])
                .collect(),
        ),
        Value::Vec4dVec(v) => vec4(
            v.into_iter()
                .map(|x| [x.x as f32, x.y as f32, x.z as f32, x.w as f32])
                .collect(),
        ),
        Value::Vec2hVec(v) => vec2(
            v.into_iter()
                .map(|x| [x.x.to_f32(), x.y.to_f32()])
                .collect(),
        ),
        Value::Vec3hVec(v) => vec3(
            v.into_iter()
                .map(|x| [x.x.to_f32(), x.y.to_f32(), x.z.to_f32()])
                .collect(),
        ),
        Value::Vec4hVec(v) => vec4(
            v.into_iter()
                .map(|x| [x.x.to_f32(), x.y.to_f32(), x.z.to_f32(), x.w.to_f32()])
                .collect(),
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_alembic_composed_usd_preserves_sampled_transform_free_geometry() {
        // Parallel to the independent Blender 5.3.1 sample: time 3 gives z=.5.
        let root = b"#usda 1.0\n( upAxis = \"Y\" )\ndef \"Ref\" ( references = @anim.usda@</Moving> ) {}\n";
        let layer = br#"#usda 1.0
def Mesh "Moving" {
    uniform token orientation = "leftHanded"
    int[] faceVertexCounts = [3]
    int[] faceVertexIndices = [0, 1, 2]
    point3f[] points.timeSamples = {
        1: [(0,0,0), (1,0,0), (0,1,0)],
        5: [(0,0,1), (1,0,1), (0,1,1)]
    }
    texCoord2f[] primvars:st = [(0,0), (1,0), (0,1)] (interpolation = "faceVarying")
    int[] primvars:st:indices = [0, 1, 2]
}
"#;
        let got = read_composed_mesh_local(
            root.to_vec(),
            Path::new("root.usda"),
            &|path| {
                if path == "anim.usda" {
                    Ok(layer.to_vec())
                } else {
                    Err(path.to_owned())
                }
            },
            "/Ref",
            3.,
            true,
            2.,
        )
        .unwrap();
        assert_eq!(got.mesh.positions[2], [0., 2., 1.]);
        assert_eq!(got.mesh.corner_verts, [2, 1, 0]);
        assert_eq!(got.mesh.uvs.as_slice(), [[0., 1.], [1., 0.], [0., 0.]]);
    }
}
