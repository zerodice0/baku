use super::{
    geometry::tuples,
    reader::{at, token},
    xform,
};
use crate::native_assets_ops::model::{
    BoneMotion, Joint, Model, MorphMotion, MorphTarget, Skin, rows, take_frames,
};
use glam::{DMat4, Mat4, Quat, Vec3};
use openusd::{
    sdf,
    tf::Token,
    usd::{Prim, TimeCode},
    vt::Value,
};
use std::collections::HashMap;

fn tokens(prim: &Prim, key: &str, time: TimeCode) -> Result<Vec<String>, String> {
    Ok(match at(prim, key, time)? {
        Some(Value::TokenVec(v)) => v.into_iter().map(|t| t.as_str().to_owned()).collect(),
        Some(Value::StringVec(v)) => v,
        _ => Vec::new(),
    })
}

fn targets(prim: &Prim, key: &str, inherited: bool) -> Result<Vec<sdf::Path>, String> {
    let mut p = Some(prim.clone());
    while let Some(owner) = p {
        let rel = owner.relationship(key);
        let targets = rel.forwarded_targets().map_err(|e| e.to_string())?;
        if !targets.is_empty() || !inherited {
            return Ok(targets);
        }
        p = owner.parent().filter(|p| !p.path().is_abs_root());
    }
    Ok(Vec::new())
}

fn matrices(prim: &Prim, key: &str, time: TimeCode, units: f64) -> Result<Vec<Mat4>, String> {
    let values = match at(prim, key, time)? {
        Some(Value::Matrix4dVec(v)) => v
            .into_iter()
            .map(|m| DMat4::from_cols_array(&m.0))
            .collect(),
        Some(Value::Matrix4d(m)) => vec![DMat4::from_cols_array(&m.0)],
        _ => Vec::new(),
    };
    values
        .into_iter()
        .map(|m| {
            let m = xform::convert(m, units, DMat4::IDENTITY, false);
            if m.is_finite() {
                Ok(m)
            } else {
                Err(format!("{}.{}: invalid transform", prim.path(), key))
            }
        })
        .collect()
}

fn world(prim: &Prim, time: TimeCode, metres: f64, axis: DMat4) -> Result<Mat4, String> {
    let mut chain = Vec::new();
    let mut item = Some(prim.clone());
    while let Some(p) = item {
        if chain.len() == 1024 {
            return Err("USD skeleton hierarchy exceeds the supported depth".into());
        }
        let (m, reset) = xform::local(&p, time)?;
        chain.push(m);
        item = if reset {
            None
        } else {
            p.parent().filter(|p| !p.path().is_abs_root())
        };
    }
    Ok(chain
        .into_iter()
        .rev()
        .enumerate()
        .fold(Mat4::IDENTITY, |out, (i, m)| {
            out * xform::convert(m, metres, axis, i == 0)
        }))
}

fn pose(prim: &Prim, time: TimeCode, metres: f64, count: usize) -> Result<Vec<Mat4>, String> {
    let values = |key| -> Result<_, String> { Ok(at(prim, key, time)?.and_then(tuples)) };
    let trs = values("translations")?;
    let scales = values("scales")?;
    let rotations = match at(prim, "rotations", time)? {
        Some(Value::QuatfVec(v)) => v
            .into_iter()
            .map(|r| Quat::from_xyzw(r.x, r.y, r.z, r.w))
            .collect::<Vec<_>>(),
        Some(Value::QuatdVec(v)) => v
            .into_iter()
            .map(|r| Quat::from_xyzw(r.x as f32, r.y as f32, r.z as f32, r.w as f32))
            .collect(),
        _ => Vec::new(),
    };
    if trs
        .as_ref()
        .is_some_and(|(w, v)| *w != 3 || v.len() != 3 * count)
        || scales
            .as_ref()
            .is_some_and(|(w, v)| *w != 3 || v.len() != 3 * count)
        || !rotations.is_empty() && rotations.len() != count
    {
        return Err(format!(
            "{}: UsdSkel animation arrays do not match joints",
            prim.path()
        ));
    }
    (0..count)
        .map(|i| {
            let v = |values: &Option<(usize, Vec<f32>)>, def| {
                values
                    .as_ref()
                    .map_or(def, |(_, v)| Vec3::from_slice(&v[3 * i..3 * i + 3]))
            };
            let t = v(&trs, Vec3::ZERO) * metres as f32;
            let s = v(&scales, Vec3::ONE);
            let r = rotations.get(i).copied().unwrap_or(Quat::IDENTITY);
            if !r.is_finite() || r.length_squared() < 1e-12 || !s.is_finite() || !t.is_finite() {
                return Err(format!("{}: invalid UsdSkel joint pose", prim.path()));
            }
            Ok(Mat4::from_scale_rotation_translation(s, r.normalize(), t))
        })
        .collect()
}

fn frames(prim: &Prim, keys: &[&str], rate: f64) -> Result<Vec<f32>, String> {
    let mut times = Vec::new();
    for key in keys {
        let attr = prim.attribute(*key);
        let count = attr.num_time_samples().map_err(|e| e.to_string())?;
        if times.len().saturating_add(count) > 100_000 {
            return Err(format!(
                "{}: too many UsdSkel animation samples",
                prim.path()
            ));
        }
        times.extend(
            attr.time_sample_times()
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|t| t * rate),
        );
    }
    if times.is_empty() {
        return Ok(Vec::new());
    }
    let first = times.iter().copied().fold(f64::INFINITY, f64::min);
    let last = times.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    take_frames(first, last, times.into_iter())
}

fn take(model: &mut Model, prim: &Prim, frames: Vec<f32>) -> usize {
    let i = model.animations.len();
    model
        .animations
        .push(prim.path().name().unwrap_or("USD Animation").into());
    model.import_frames.push(frames);
    i
}

struct Entry {
    index: usize,
    names: Vec<String>,
    anim: Option<Prim>,
}

pub(super) struct Reader<'a> {
    pub time: TimeCode,
    pub units: f64,
    pub axis: DMat4,
    pub rate: f64,
    pub model: &'a mut Model,
    skins: &'a mut HashMap<sdf::Path, Entry>,
}

#[derive(Default)]
pub(super) struct State(HashMap<sdf::Path, Entry>);

impl State {
    pub(super) fn bind(
        &mut self,
        prim: &Prim,
        index: usize,
        time: TimeCode,
        units: f64,
        axis: DMat4,
        rate: f64,
        model: &mut Model,
    ) -> Result<Option<Mat4>, String> {
        Reader {
            time,
            units,
            axis,
            rate,
            model,
            skins: &mut self.0,
        }
        .bind(prim, index)
    }
}

impl Reader<'_> {
    fn skeleton(&mut self, prim: &Prim) -> Result<Entry, String> {
        let names = tokens(prim, "joints", self.time)?;
        if names.is_empty() || names.len() > 65_535 {
            return Err(format!("{}: invalid UsdSkel joint count", prim.path()));
        }
        let ids: HashMap<_, _> = names
            .iter()
            .enumerate()
            .map(|(i, s)| (s.as_str(), i))
            .collect();
        if ids.len() != names.len() {
            return Err(format!("{}: duplicate UsdSkel joint path", prim.path()));
        }
        let parents = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let parent = name.rsplit_once('/').and_then(|(p, _)| ids.get(p).copied());
                if parent.is_some_and(|p| p >= i) {
                    Err(format!(
                        "{}: UsdSkel parents must precede children",
                        prim.path()
                    ))
                } else {
                    Ok(parent)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let rest = matrices(prim, "restTransforms", self.time, self.units)?;
        let mut bind = matrices(prim, "bindTransforms", self.time, self.units)?;
        if bind.is_empty() && rest.len() == names.len() {
            for (i, m) in rest.iter().enumerate() {
                bind.push(parents[i].map_or(Mat4::IDENTITY, |p| bind[p]) * *m);
            }
        }
        if bind.len() != names.len()
            || !rest.is_empty() && rest.len() != names.len()
            || bind.iter().any(|m| m.determinant().abs() < 1e-12)
        {
            return Err(format!(
                "{}: invalid UsdSkel rest or bind transforms",
                prim.path()
            ));
        }
        let mut locals: Vec<_> = if rest.is_empty() {
            bind.iter()
                .enumerate()
                .map(|(i, m)| parents[i].map_or(Mat4::IDENTITY, |p| bind[p].inverse()) * *m)
                .collect()
        } else {
            rest
        };
        let anim = targets(prim, "skel:animationSource", true)?
            .into_iter()
            .next()
            .map(|p| prim.stage().prim(p).map_err(|e| e.to_string()))
            .transpose()?;
        let mapping = if let Some(anim) = &anim {
            tokens(anim, "joints", self.time)?
                .iter()
                .map(|name| ids.get(name.as_str()).copied())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if let Some(anim) = &anim {
            for (m, index) in pose(anim, self.time, self.units, mapping.len())?
                .into_iter()
                .zip(&mapping)
            {
                if let Some(i) = *index {
                    locals[i] = m;
                }
            }
        }
        let names_display = tokens(prim, "jointNames", self.time)?;
        let mut lengths = vec![0.1f32; names.len()];
        for (i, p) in parents.iter().enumerate() {
            if let Some(p) = *p {
                lengths[p] = (bind[i].w_axis - bind[p].w_axis)
                    .truncate()
                    .length()
                    .max(0.001);
            }
        }
        let joints = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                Joint::from_rest(
                    names_display
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| name.rsplit('/').next().unwrap_or(name).into()),
                    parents[i],
                    bind[i],
                    lengths[i],
                    locals[i],
                )
            })
            .collect();
        let index = self.model.skins.len();
        self.model.skins.push(Skin {
            name: prim.path().name().unwrap_or("Skeleton").into(),
            joints,
            transform: world(prim, self.time, self.units, self.axis)?,
            parent: None,
            motions: Vec::new(),
        });
        if let Some(anim) = &anim {
            let frames = frames(anim, &["translations", "rotations", "scales"], self.rate)?;
            if !mapping.is_empty() && !frames.is_empty() {
                if frames.len().saturating_mul(mapping.len()) > 1_000_000 {
                    return Err(format!(
                        "{}: too many UsdSkel joint frame values",
                        anim.path()
                    ));
                }
                let mut samples: Vec<_> = mapping
                    .iter()
                    .map(|_| Vec::with_capacity(frames.len()))
                    .collect();
                for &frame in &frames {
                    for (i, m) in pose(
                        anim,
                        TimeCode::new(f64::from(frame) / self.rate),
                        self.units,
                        mapping.len(),
                    )?
                    .into_iter()
                    .enumerate()
                    {
                        samples[i].push(rows(m));
                    }
                }
                let first_frame = frames[0].floor() as i32;
                let animation = take(self.model, anim, frames);
                for (joint, transforms) in mapping.into_iter().zip(samples) {
                    if let Some(joint) = joint {
                        self.model.bone_motions.push(BoneMotion {
                            animation,
                            skin: index,
                            joint,
                            first_frame,
                            transforms,
                        });
                    }
                }
            }
        }
        Ok(Entry { index, names, anim })
    }

    fn bind(&mut self, prim: &Prim, mesh_index: usize) -> Result<Option<Mat4>, String> {
        let skeleton = targets(prim, "skel:skeleton", true)?.into_iter().next();
        if let Some(path) = &skeleton
            && !self.skins.contains_key(path)
        {
            let skel = prim.stage().prim(path.clone()).map_err(|e| e.to_string())?;
            let entry = self.skeleton(&skel)?;
            self.skins.insert(path.clone(), entry);
        }
        let skel = skeleton.as_ref().and_then(|path| self.skins.get(path));
        let mut local = None;
        if let Some(skel) = skel {
            let joint_attr = prim.attribute("primvars:skel:jointIndices");
            let weight_attr = prim.attribute("primvars:skel:jointWeights");
            let indices = joint_attr
                .get_at::<Vec<i32>>(self.time)
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let weights = weight_attr
                .get_at::<Vec<f32>>(self.time)
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let count = self.model.meshes[mesh_index].positions.len();
            if !indices.is_empty() || !weights.is_empty() {
                let lanes = joint_attr
                    .metadata::<i32>("elementSize")
                    .map_err(|e| e.to_string())?
                    .unwrap_or(1)
                    .max(1) as usize;
                let interpolation = joint_attr
                    .metadata::<Token>("interpolation")
                    .map_err(|e| e.to_string())?;
                let constant = interpolation
                    .as_ref()
                    .is_some_and(|t| t.as_str() == "constant");
                if indices.len() != weights.len()
                    || indices.len() != lanes.saturating_mul(if constant { 1 } else { count })
                    || lanes > 256
                {
                    return Err(format!(
                        "{}: invalid UsdSkel joint index/weight dimensions",
                        prim.path()
                    ));
                }
                let names = tokens(prim, "skel:joints", self.time)?;
                let map: Vec<_> = if names.is_empty() {
                    (0..skel.names.len()).map(Some).collect()
                } else {
                    names
                        .iter()
                        .map(|n| skel.names.iter().position(|s| s == n))
                        .collect()
                };
                let mut influences = Vec::with_capacity(count);
                for vertex in 0..count {
                    let base = if constant { 0 } else { vertex * lanes };
                    let mut rows = Vec::new();
                    for i in base..base + lanes {
                        let w = weights[i];
                        if !w.is_finite() || w < 0. {
                            return Err(format!("{}: invalid UsdSkel joint weight", prim.path()));
                        }
                        if w == 0. {
                            continue;
                        }
                        let joint = usize::try_from(indices[i])
                            .ok()
                            .and_then(|j| map.get(j).copied().flatten())
                            .ok_or_else(|| {
                                format!("{}: invalid UsdSkel joint index", prim.path())
                            })?;
                        if let Some(p) = rows
                            .iter_mut()
                            .find(|p: &&mut (u32, f32)| p.0 == joint as u32)
                        {
                            p.1 += w;
                        } else {
                            rows.push((joint as u32, w));
                        }
                    }
                    let sum: f32 = rows.iter().map(|p| p.1).sum();
                    if sum > 0. {
                        for (_, w) in &mut rows {
                            *w /= sum;
                        }
                    }
                    influences.push(rows);
                }
                let mesh = &mut self.model.meshes[mesh_index];
                mesh.weights = influences;
                mesh.skin = Some(skel.index);
                local = Some(
                    matrices(
                        prim,
                        "primvars:skel:geomBindTransform",
                        self.time,
                        self.units,
                    )?
                    .into_iter()
                    .next()
                    .unwrap_or(Mat4::IDENTITY),
                );
            }
        }
        let bound = targets(prim, "skel:blendShapeTargets", false)?;
        let names = tokens(prim, "skel:blendShapes", self.time)?;
        if !bound.is_empty() {
            if bound.len() != names.len() {
                return Err(format!(
                    "{}: UsdSkel blend shape names and paths disagree",
                    prim.path()
                ));
            }
            let anim = skel.and_then(|entry| entry.anim.clone()).or(targets(
                prim,
                "skel:animationSource",
                true,
            )?
            .into_iter()
            .next()
            .map(|p| prim.stage().prim(p).map_err(|e| e.to_string()))
            .transpose()?);
            self.morphs(prim, mesh_index, &names, bound, anim.as_ref())?;
        }
        if let Some(method) = token(prim, "primvars:skel:skinningMethod", self.time)?
            && method != "classicLinear"
        {
            self.model.warnings.push(format!(
                "{}: UsdSkel method '{method}' evaluated as linear skinning",
                prim.path()
            ));
        }
        Ok(local)
    }

    fn morphs(
        &mut self,
        prim: &Prim,
        index: usize,
        names: &[String],
        paths: Vec<sdf::Path>,
        anim: Option<&Prim>,
    ) -> Result<(), String> {
        let n = self.model.meshes[index].positions.len();
        if n.saturating_mul(names.len()) > 32_000_000 {
            return Err(format!(
                "{}: too many UsdSkel blend shape offsets",
                prim.path()
            ));
        }
        let anim_names = anim
            .map(|a| tokens(a, "blendShapes", self.time))
            .transpose()?
            .unwrap_or_default();
        let defaults = anim
            .map(|a| {
                a.attribute("blendShapeWeights")
                    .get_at::<Vec<f32>>(self.time)
                    .map_err(|e| e.to_string())
            })
            .transpose()?
            .flatten()
            .unwrap_or_default();
        let mut mapping = Vec::new();
        for (name, path) in names.iter().zip(paths) {
            let shape = prim.stage().prim(path).map_err(|e| e.to_string())?;
            let offsets = at(&shape, "offsets", self.time)?
                .and_then(tuples)
                .filter(|(w, _)| *w == 3)
                .ok_or_else(|| format!("{}: invalid blend shape offsets", shape.path()))?
                .1;
            let points = shape
                .attribute("pointIndices")
                .get_at::<Vec<i32>>(self.time)
                .map_err(|e| e.to_string())?;
            let mut deltas = vec![[0.; 3]; n];
            if offsets.len() / 3 != points.as_ref().map_or(n, Vec::len) {
                return Err(format!(
                    "{}: blend shape point count mismatch",
                    shape.path()
                ));
            }
            for (i, p) in offsets.chunks_exact(3).enumerate() {
                let v = points.as_ref().map_or(i, |ids| ids[i] as usize);
                *deltas.get_mut(v).ok_or_else(|| {
                    format!("{}: blend shape point index out of range", shape.path())
                })? = [
                    p[0] * self.units as f32,
                    p[1] * self.units as f32,
                    p[2] * self.units as f32,
                ];
            }
            let a = anim_names.iter().position(|v| v == name);
            mapping.push(a);
            self.model.meshes[index].morph_targets.push(MorphTarget {
                name: token(&shape, "userProperties:blender:name", self.time)?
                    .unwrap_or_else(|| name.clone()),
                deltas,
                default_weight: a.and_then(|i| defaults.get(i).copied()).unwrap_or(0.),
            });
            let inbetweens = shape
                .authored_attributes_in_namespace("inbetweens")
                .map_err(|e| e.to_string())?;
            if !inbetweens.is_empty() {
                let names: Vec<_> = inbetweens.iter().map(|a| a.name()).collect();
                self.model.warnings.push(format!(
                    "{}: UsdSkel blend shape '{name}' ({}) ignores {} on import, like Blender",
                    prim.path(),
                    shape.path(),
                    names.join(", ")
                ));
            }
        }
        if let Some(anim) = anim {
            let frames = frames(anim, &["blendShapeWeights"], self.rate)?;
            if !frames.is_empty() && mapping.iter().any(Option::is_some) {
                if frames.len().saturating_mul(mapping.len()) > 1_000_000 {
                    return Err(format!("{}: too many blend shape weights", anim.path()));
                }
                let mut samples: Vec<Vec<f32>> = mapping
                    .iter()
                    .map(|_| Vec::with_capacity(frames.len()))
                    .collect();
                for &frame in &frames {
                    let w = anim
                        .attribute("blendShapeWeights")
                        .get_at::<Vec<f32>>(TimeCode::new(f64::from(frame) / self.rate))
                        .map_err(|e| e.to_string())?
                        .unwrap_or_default();
                    for (i, &j) in mapping.iter().enumerate() {
                        if let Some(j) = j {
                            samples[i].push(w.get(j).copied().unwrap_or(0.));
                        }
                    }
                }
                let first_frame = frames[0].floor() as i32;
                let animation = take(self.model, anim, frames);
                for (target, weights) in samples.into_iter().enumerate() {
                    if !weights.is_empty() {
                        self.model.morph_motions.push(MorphMotion {
                            animation,
                            mesh: index,
                            target,
                            first_frame,
                            weights,
                        });
                    }
                }
            }
        }
        Ok(())
    }
}
