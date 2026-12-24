use super::writer::{ident, list, transform, tuples};
use crate::native_assets_ops::model::{Mesh, Model, Morph, Rig};
use glam::Mat4;
use std::fmt::Write;

pub(super) fn used(model: &Model) -> bool {
    model
        .meshes
        .iter()
        .any(|m| m.rig.is_some() || !m.morphs.is_empty())
}

fn path(index: usize) -> String {
    format!("/World/Armatures/Rig_{index}")
}

fn binding(mesh: &Mesh, index: usize, rig_count: usize) -> Option<usize> {
    mesh.rig
        .or_else(|| (!mesh.morphs.is_empty()).then_some(rig_count + index))
}

fn morph_key(index: usize, name: &str, target: usize) -> String {
    format!("m{index}_{target}_{}", ident(name))
}

fn quoted(out: &mut String, values: impl IntoIterator<Item = String>) {
    list(
        out,
        values
            .into_iter()
            .map(|s| serde_json::to_string(&s).unwrap()),
    );
}

fn matrices(out: &mut String, transforms: &[Mat4]) {
    out.push('[');
    for (i, &m) in transforms.iter().enumerate() {
        if i != 0 {
            out.push_str(", ");
        }
        transform(out, m);
    }
    out.push(']');
}

fn local(rig: &Rig, frame: Option<usize>, rest: bool) -> Vec<Mat4> {
    let skeleton = frame
        .and_then(|i| rig.frames.get(i))
        .copied()
        .unwrap_or(rig.world);
    let basis = |i: usize| {
        let b = &rig.joints[i];
        if rest {
            b.rest
        } else {
            frame
                .and_then(|f| b.frames.get(f))
                .copied()
                .unwrap_or(b.pose)
        }
    };
    rig.joints
        .iter()
        .enumerate()
        .map(|(i, b)| b.parent.map_or(skeleton, basis).inverse() * basis(i))
        .collect()
}

fn animation(
    out: &mut String,
    rig: Option<&Rig>,
    names: &[String],
    morphs: &[(usize, usize, &Morph)],
    frames: Option<(i32, i32)>,
) -> Result<(), String> {
    out.push_str("def SkelAnimation \"Animation\"\n{\nuniform token[] joints = ");
    quoted(out, names.iter().cloned());
    out.push('\n');
    if !morphs.is_empty() {
        out.push_str("uniform token[] blendShapes = ");
        quoted(
            out,
            morphs.iter().map(|&(i, j, m)| morph_key(i, &m.name, j)),
        );
        out.push('\n');
    }
    let make = |frame| -> Result<_, String> {
        let matrices = rig.map_or_else(|| vec![Mat4::IDENTITY], |r| local(r, frame, false));
        let mut translations = Vec::new();
        let mut rotations = Vec::new();
        let mut scales = Vec::new();
        for m in matrices {
            let (s, r, t) = m.to_scale_rotation_translation();
            if !m.is_finite() || !s.is_finite() || !r.is_finite() || !t.is_finite() {
                return Err("UsdSkel cannot encode a non-finite joint pose".into());
            }
            translations.push(t.to_array());
            rotations.push([r.w, r.x, r.y, r.z]);
            scales.push(s.to_array());
        }
        Ok((translations, rotations, scales))
    };
    let write_values = |out: &mut String, frame: Option<usize>, field| -> Result<(), String> {
        let (t, r, s) = make(frame)?;
        match field {
            0 => tuples(out, &t),
            1 => tuples(out, &r),
            2 => tuples(out, &s),
            _ => list(
                out,
                morphs.iter().map(|&(_, _, m)| {
                    frame
                        .and_then(|i| m.weights.get(i).copied())
                        .unwrap_or(m.weight)
                }),
            ),
        }
        Ok(())
    };
    for (field, name) in [
        "float3[] translations",
        "quatf[] rotations",
        "half3[] scales",
        "float[] blendShapeWeights",
    ]
    .into_iter()
    .enumerate()
    {
        if field == 3 && morphs.is_empty() {
            continue;
        }
        if let Some((first, last)) = frames {
            let _ = writeln!(out, "{name}.timeSamples = {{");
            for (i, f) in (first..=last).enumerate() {
                let _ = write!(out, "{f}: ");
                write_values(out, Some(i), field)?;
                out.push_str(",\n");
            }
            out.push_str("}\n");
        } else {
            let _ = write!(out, "{name} = ");
            write_values(out, None, field)?;
            out.push('\n');
        }
    }
    out.push_str("}\n");
    Ok(())
}

pub(super) fn skeletons(out: &mut String, model: &Model) -> Result<(), String> {
    if !used(model) {
        return Ok(());
    }
    out.push_str("def Scope \"Armatures\"\n{\n");
    for (index, rig) in model
        .rigs
        .iter()
        .map(Some)
        .chain(model.meshes.iter().map(|_| None))
        .enumerate()
    {
        let bound: Vec<_> = model
            .meshes
            .iter()
            .enumerate()
            .filter(|(i, m)| binding(m, *i, model.rigs.len()) == Some(index))
            .collect();
        if bound.is_empty() {
            continue;
        }
        let label = rig.map_or_else(
            || format!("{} Shape Keys", bound[0].1.name),
            |r| r.name.clone(),
        );
        let world = rig.map_or_else(|| bound[0].1.matrix(), |r| r.world);
        if !world.is_finite() || world.determinant().abs() < 1e-12 {
            return Err(format!("'{label}': invalid UsdSkel bind transform"));
        }
        let _ = writeln!(
            out,
            "def Skeleton \"Rig_{index}\" (prepend apiSchemas = [\"SkelBindingAPI\"])\n{{"
        );
        let _ = writeln!(
            out,
            "custom string userProperties:blender:object_name = {}",
            serde_json::to_string(&label).unwrap()
        );
        out.push_str(
            "uniform token[] xformOpOrder = [\"xformOp:transform\"]\nmatrix4d xformOp:transform = ",
        );
        transform(out, world);
        out.push('\n');
        if let Some(rig) = rig
            && let Some((first, last)) = model.rig_frames
            && !rig.frames.is_empty()
        {
            out.push_str("matrix4d xformOp:transform.timeSamples = {\n");
            for (f, &w) in (first..=last).zip(&rig.frames) {
                let _ = write!(out, "{f}: ");
                transform(out, w);
                out.push_str(",\n");
            }
            out.push_str("}\n");
        }
        let names = if let Some(rig) = rig {
            let mut names: Vec<String> = Vec::new();
            for (i, b) in rig.joints.iter().enumerate() {
                let name = format!("{}_{}", ident(&b.name), i);
                names.push(if let Some(p) = b.parent {
                    format!("{}/{name}", names[p])
                } else {
                    name
                });
            }
            names
        } else {
            vec!["Root".into()]
        };
        out.push_str("uniform token[] joints = ");
        quoted(out, names.iter().cloned());
        out.push('\n');
        if let Some(rig) = rig {
            out.push_str("uniform token[] jointNames = ");
            quoted(out, rig.joints.iter().map(|b| b.name.clone()));
            out.push('\n');
        }
        out.push_str("uniform matrix4d[] bindTransforms = ");
        let bind = rig.map_or_else(
            || vec![Mat4::IDENTITY],
            |r| r.joints.iter().map(|b| world.inverse() * b.rest).collect(),
        );
        matrices(out, &bind);
        out.push_str("\nuniform matrix4d[] restTransforms = ");
        let rest = rig.map_or_else(|| vec![Mat4::IDENTITY], |r| local(r, None, true));
        matrices(out, &rest);
        let morphs: Vec<_> = bound
            .iter()
            .flat_map(|&(i, m)| m.morphs.iter().enumerate().map(move |(j, m)| (i, j, m)))
            .collect();
        let _ = writeln!(
            out,
            "\nrel skel:animationSource = <{}/Animation>",
            path(index)
        );
        animation(out, rig, &names, &morphs, model.rig_frames)?;
        out.push_str("}\n");
    }
    out.push_str("}\n");
    Ok(())
}

pub(super) fn mesh(out: &mut String, model: &Model, index: usize) -> Result<(), String> {
    let mesh = &model.meshes[index];
    let Some(rig_index) = binding(mesh, index, model.rigs.len()) else {
        return Ok(());
    };
    let skeleton = model.rigs.get(rig_index);
    let geometry = skeleton.map_or(Mat4::IDENTITY, |rig| rig.world.inverse() * mesh.matrix());
    if !geometry.is_finite() {
        return Err(format!(
            "'{}': invalid UsdSkel geometry bind transform",
            mesh.name
        ));
    }
    let _ = writeln!(out, "rel skel:skeleton = <{}>", path(rig_index));
    out.push_str("uniform matrix4d primvars:skel:geomBindTransform = ");
    transform(out, geometry);
    out.push('\n');
    let lanes = mesh.weights.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let _ = write!(out, "int[] primvars:skel:jointIndices = ");
    let weights = mesh.weights.as_slice();
    let influences = mesh.positions.iter().enumerate().flat_map(|(i, _)| {
        (0..lanes).map(move |j| {
            weights
                .get(i)
                .and_then(|row| row.get(j))
                .copied()
                .unwrap_or((
                    0,
                    if j == 0 && (skeleton.is_none() || weights.get(i).is_none_or(Vec::is_empty)) {
                        1.
                    } else {
                        0.
                    },
                ))
        })
    });
    list(out, influences.clone().map(|(i, _)| i));
    let _ = writeln!(out, " (elementSize = {lanes}\ninterpolation = \"vertex\")");
    out.push_str("float[] primvars:skel:jointWeights = ");
    list(out, influences.map(|(_, w)| w));
    let _ = writeln!(out, " (elementSize = {lanes}\ninterpolation = \"vertex\")");
    if !mesh.morphs.is_empty() {
        out.push_str("uniform token[] skel:blendShapes = ");
        quoted(
            out,
            mesh.morphs
                .iter()
                .enumerate()
                .map(|(i, m)| morph_key(index, &m.name, i)),
        );
        out.push('\n');
        out.push_str("rel skel:blendShapeTargets = ");
        list(
            out,
            mesh.morphs
                .iter()
                .enumerate()
                .map(|(i, m)| format!("<{}>", morph_key(index, &m.name, i))),
        );
        out.push('\n');
        for (i, m) in mesh.morphs.iter().enumerate() {
            let _ = writeln!(
                out,
                "def BlendShape \"{}\"\n{{",
                morph_key(index, &m.name, i)
            );
            let _ = writeln!(
                out,
                "custom string userProperties:blender:name = {}",
                serde_json::to_string(&m.name).unwrap()
            );
            out.push_str("uniform int[] pointIndices = ");
            list(out, 0..m.offsets.len());
            out.push_str("\nuniform vector3f[] offsets = ");
            tuples(out, &m.offsets);
            out.push_str("\n}\n");
        }
    }
    Ok(())
}
