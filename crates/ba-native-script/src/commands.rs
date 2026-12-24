use crate::{
    Camera, Document, Draft, Geometry, Light, Material, Object, Transform, boolean, export,
    fallback, topology,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) use ba_shape::only;
pub(crate) use ba_shape::primitives::primitive;
use ba_shape::primitives::{positive as number, primitive_uvs};

impl Document {
    fn device_transform(&mut self, name: &str) -> Option<&mut Transform> {
        match name {
            "Camera" => self.camera.as_mut().map(|c| &mut c.transform),
            "Light" => self.light.as_mut().map(|l| &mut l.transform),
            _ => None,
        }
    }
    fn index(&self, name: &str) -> Result<usize> {
        self.meshes
            .iter()
            .position(|o| o.name == name)
            .with_context(|| format!("unknown object: {name}"))
    }
    fn unique(&self, name: &str) -> Result<String> {
        ensure!(
            !name.is_empty() && name.len() < 64 && !name.contains('\0'),
            "invalid object name"
        );
        let mut candidate = name.to_owned();
        for i in 1..=self.meshes.len() + 2 {
            if !matches!(candidate.as_str(), "Camera" | "Light")
                && !self.meshes.iter().any(|m| m.name == candidate)
            {
                return Ok(candidate);
            }
            candidate = format!("{name}.{i:03}");
        }
        anyhow::bail!("no available name")
    }
    fn join(&mut self, p: &Value) -> Result<Value> {
        let names: Vec<String> = serde_json::from_value(p["objects"].clone())?;
        let first = names.first().context("empty join")?;
        let i = self.index(first)?;
        let active = &self.meshes[i];
        let world = active.transform.matrix();
        if !world.determinant().is_normal() {
            return Err(fallback("singular join transform"));
        }
        let to_local = world.inverse();
        let mut g = Geometry::default();
        let mut seen = std::collections::HashSet::new();
        for name in &names {
            ensure!(seen.insert(name), "duplicate join object");
            let object = &self.meshes[self.index(name)?];
            if object.material != active.material {
                return Err(fallback("join requires multiple material slots"));
            }
            // Blender keeps the active object's basis and pivot. Only the
            // other operands are baked into that basis, not world space.
            let transform = if name == first {
                glam::Mat4::IDENTITY
            } else {
                to_local * object.transform.matrix()
            };
            let determinant = transform.determinant();
            if !determinant.is_normal() {
                return Err(fallback("singular join transform"));
            }
            let offset = u32::try_from(g.positions.len())?;
            ensure!(
                g.positions
                    .len()
                    .checked_add(object.geometry.positions.len())
                    .is_some_and(|len| len <= u32::MAX as usize),
                "join too large"
            );
            ensure!(
                g.indices
                    .len()
                    .checked_add(object.geometry.indices.len())
                    .is_some(),
                "join too large"
            );
            g.positions.extend(
                object
                    .geometry
                    .positions
                    .iter()
                    .map(|v| transform.transform_point3((*v).into()).to_array()),
            );
            g.indices.extend(object.geometry.indices.iter().map(|tri| {
                let mut indices = tri.map(|v| v + offset);
                if determinant < 0. {
                    indices.swap(1, 2);
                }
                indices
            }));
        }
        self.active = Some(first.clone());
        self.meshes[i].geometry = g.into();
        self.meshes
            .retain(|o| o.name == *first || !seen.contains(&o.name));
        Ok(json!({"object":first}))
    }
}

impl Draft {
    pub(crate) fn add(&mut self, name: &str, p: &Value, geometry: impl Into<crate::mesh::Mesh>) -> Result<Value> {
        let name = self.doc.unique(p["name"].as_str().unwrap_or(name))?;
        let object = Object {
            name: name.clone(),
            transform: serde_json::from_value(p.clone())?,
            geometry: geometry.into(),
            material: serde_json::from_value(p["material"].clone())?,
        };
        let result = if p.get("operation").is_some() {
            let result = topology::inspect(&object)?;
            ensure!(
                result["watertight"] == true,
                "mesh.boolean: not watertight at mesh precision"
            );
            result
        } else {
            json!({"object":name,"mesh":name,"vertices":object.geometry.positions.len(),"triangles":object.geometry.indices.len()})
        };
        self.doc.active = Some(name);
        self.doc.meshes.push(object);
        Ok(result)
    }

    pub(crate) fn call(&mut self, cmd: &str, p: &Value) -> Result<Value> {
        let name = || p["object"].as_str().context("object name required");
        match cmd {
            "object.evaluated_mesh" | "object.convert" => return self.studio_call(cmd, p),
            _ if cmd.starts_with("studio.") => return self.studio_call(cmd, p),
            "mesh.inspect" => {
                only(p, &["object", "against", "gap_threshold_mm"])?;
                let doc = crate::studio::evaluated(&self.doc)?;
                let mut report = topology::inspect(&doc.meshes[doc.index(name()?)?])?;
                if p.get("against").is_some() || p.get("gap_threshold_mm").is_some() {
                    let limit = f64::from(number(p, "gap_threshold_mm", 2.)?);
                    let distance =
                        boolean::gap(&|name| doc.mesh(name), &p["object"], &p["against"], limit / 1000.)?
                            * 1000.;
                    report["gap_threshold_mm"] = json!(limit);
                    report["gap_mm"] = if distance < limit {
                        json!(distance)
                    } else {
                        Value::Null
                    };
                    report["near_gap"] = json!(distance > 0. && distance < limit);
                }
                return Ok(report);
            }
            "data.get" | "data.set" => {
                let key = p["key"].as_str().context("missing data key")?;
                let update = cmd == "data.set";
                let value = match (name()?, key) {
                    ("Camera", "lens") => {
                        let c = self.doc.camera.as_mut().context("missing camera")?;
                        if update {
                            c.lens = number(p, "value", c.lens)?;
                        }
                        json!(c.lens)
                    }
                    ("Light", "energy" | "size") => {
                        let l = self.doc.light.as_mut().context("missing light")?;
                        let v = if key == "energy" {
                            &mut l.energy
                        } else {
                            &mut l.size
                        };
                        if update {
                            *v = number(p, "value", *v)?;
                        }
                        json!(*v)
                    }
                    ("Light", "color") => {
                        let l = self.doc.light.as_mut().context("missing light")?;
                        if update {
                            l.color = serde_json::from_value(p["value"].clone())?;
                        }
                        json!(l.color)
                    }
                    _ => return Err(fallback(format!("bpy.context.object.data.{key}"))),
                };
                self.dirty |= update;
                return Ok(value);
            }
            "object.active" => return Ok(json!(self.doc.active)),
            "object.get" => {
                if let Some(t) = self.doc.device_transform(name()?) {
                    return Ok(json!({"name":name()?,"transform":t}));
                }
                let Some(m) = self
                    .doc
                    .meshes
                    .iter()
                    .find(|o| Some(o.name.as_str()) == p["object"].as_str())
                else {
                    return Ok(Value::Null);
                };
                return Ok(json!({"name":m.name,"transform":m.transform,"material":m.material}));
            }
            "session.save" | "export.glb" => return self.output(cmd, p),
            _ => {}
        }
        self.dirty = true;
        match cmd {
            "session.reset" => {
                only(p, &[])?;
                self.doc = Document {
                    revision: self.doc.revision,
                    ..Default::default()
                };
                Ok(json!({"object_count":0}))
            }
            "mesh.boolean" => {
                only(p, &["operation", "base", "cutters", "name"])?;
                match boolean::boolean(&|name| self.doc.mesh(name), p)? {
                    Some(g) => self.add("Boolean", p, g),
                    None => Ok(json!({"object":null})),
                }
            }
            "mesh.from_buffers" => self.add("Mesh", p, topology::from_buffers(p)?),
            "object.join" => self.doc.join(p),
            "object.remove" => {
                only(p, &["object"])?;
                let name = name()?;
                match name {
                    "Camera" if self.doc.camera.is_some() => self.doc.camera = None,
                    "Light" if self.doc.light.is_some() => self.doc.light = None,
                    _ => {
                        self.doc.meshes.remove(self.doc.index(name)?);
                    }
                }
                if self.doc.active.as_deref() == Some(name) {
                    self.doc.active = None;
                }
                Ok(json!({}))
            }
            "object.transform" => {
                only(
                    p,
                    &[
                        "object",
                        "name",
                        "location",
                        "rotation",
                        "rotation_euler",
                        "scale",
                        "material",
                    ],
                )?;
                let mut t = match self.doc.device_transform(name()?) {
                    Some(t) => serde_json::to_value(t)?,
                    None => {
                        serde_json::to_value(&self.doc.meshes[self.doc.index(name()?)?].transform)?
                    }
                };
                for key in ["location", "rotation", "rotation_euler", "scale"] {
                    if let Some(v) = p.get(key) {
                        t[if key == "rotation_euler" {
                            "rotation"
                        } else {
                            key
                        }] = v.clone();
                    }
                }
                let transform = serde_json::from_value(t)?;
                if let Some(t) = self.doc.device_transform(name()?) {
                    only(
                        p,
                        &["object", "location", "rotation", "rotation_euler", "scale"],
                    )?;
                    *t = transform;
                    return Ok(json!({"object":name()?}));
                }
                let i = self.doc.index(name()?)?;
                if let Some(new) = p["name"].as_str()
                    && new != name()?
                {
                    self.doc.meshes[i].name = self.doc.unique(new)?;
                    if self.doc.active.as_deref() == Some(name()?) {
                        self.doc.active = Some(self.doc.meshes[i].name.clone());
                    }
                }
                let o = &mut self.doc.meshes[i];
                o.transform = transform;
                if let Some(v) = p.get("material") {
                    o.material = serde_json::from_value(v.clone())?;
                }
                Ok(json!({"object":o.name}))
            }
            "material.create" => {
                only(
                    p,
                    &[
                        "name",
                        "base_color",
                        "roughness",
                        "metallic",
                        "noise_scale",
                        "bump_strength",
                    ],
                )?;
                let m: Material = serde_json::from_value(p.clone())?;
                ensure!(
                    m.base_color
                        .into_iter()
                        .chain([m.roughness, m.metallic])
                        .all(|x| (0.0..=1.0).contains(&x)),
                    "PBR factors must lie in [0,1]"
                );
                ensure!(
                    !self.doc.materials.iter().any(|v| v.name == m.name),
                    "duplicate material"
                );
                let result = json!({"name":m.name});
                self.doc.materials.push(m);
                Ok(result)
            }
            "camera.add" => {
                only(p, &["location", "rotation", "rotation_euler", "lens"])?;
                if self.doc.camera.is_some() {
                    return Err(fallback("multiple cameras"));
                }
                self.doc.camera = Some(Camera {
                    transform: serde_json::from_value(p.clone())?,
                    lens: number(p, "lens", 50.)?,
                });
                self.doc.active = Some("Camera".into());
                Ok(json!({"object":"Camera"}))
            }
            "light.add" => {
                only(
                    p,
                    &[
                        "type",
                        "location",
                        "rotation",
                        "rotation_euler",
                        "energy",
                        "color",
                        "size",
                    ],
                )?;
                if self.doc.light.is_some() {
                    return Err(fallback("multiple lights"));
                }
                let kind = p["type"].as_str().unwrap_or("POINT").to_uppercase();
                if !matches!(kind.as_str(), "POINT" | "SUN" | "AREA") {
                    return Err(fallback(kind));
                }
                self.doc.light = Some(Light {
                    kind,
                    transform: serde_json::from_value(p.clone())?,
                    energy: number(p, "energy", 1000.)?,
                    size: number(p, "size", 1.)?,
                    color: match p.get("color") {
                        Some(v) => serde_json::from_value(v.clone())?,
                        None => [1.; 3],
                    },
                });
                self.doc.active = Some("Light".into());
                Ok(json!({"object":"Light"}))
            }
            _ => {
                let (name, g) = primitive(cmd, p)?;
                let calc_uvs = p.get("calc_uvs").and_then(Value::as_bool) != Some(false)
                    && p.get("generate_uvs").and_then(Value::as_bool) != Some(false);
                let uvs = if calc_uvs {
                    primitive_uvs(cmd, p, &g)
                } else {
                    None
                };
                let mut result = self.add(name, p, g)?;
                if let Some(uvs) = uvs {
                    result["uv_name"] = json!("UVMap");
                    result["uvs"] = json!(uvs);
                }
                Ok(result)
            }
        }
    }

    fn output(&mut self, cmd: &str, p: &Value) -> Result<Value> {
        only(p, &["path", "overwrite"])?;
        let raw = Path::new(p["path"].as_str().context("path required")?);
        let path = if let Some(root) = self.output_root.as_ref().or(self.root.as_ref()) {
            let target = root.join(raw);
            let parent = target.parent().context("invalid output")?.canonicalize()?;
            ensure!(parent.starts_with(root), "output escapes script root");
            parent.join(target.file_name().context("missing filename")?)
        } else {
            std::path::absolute(raw)?
        };
        let blend = cmd == "session.save";
        let ext = if blend { "blend" } else { "glb" };
        ensure!(
            path.extension()
                .is_some_and(|v| v.eq_ignore_ascii_case(ext)),
            "expected .{ext} path"
        );
        ensure!(
            self.writes.len() < 16 && self.writes.iter().all(|(dest, _, _)| *dest != path),
            "duplicate or excessive outputs"
        );
        if blend {
            let (file, mut report) = export::blend_document(&self.doc)?;
            let bytes = file.into_bytes(ba_blend::Compression::Zstd)?;
            for warning in report["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                self.doc.warn(warning.to_owned());
            }
            report["path"] = json!(path);
            report["bytes"] = json!(bytes.len());
            self.writes.push((path, bytes, p["overwrite"] != false));
            return Ok(report);
        }
        let evaluated = crate::studio::evaluated(&self.doc)?;
        let (data, mut result) = if evaluated.studio["objects"]
            .as_array()
            .is_some_and(|objects| {
                objects
                    .iter()
                    .any(|obj| obj["shape"] == true || obj["studioRig"] == true)
            })
        {
            export::glb_model(&evaluated, &path)?
        } else {
            let data = export::glb(&evaluated)?;
            let result = export::glb_stats(&evaluated, &path, data.len())?;
            (data, result)
        };
        if evaluated.studio["curves"].as_array().is_some_and(|curves| {
            curves.iter().any(|curve| {
                curve["keys"].as_array().is_some_and(|keys| !keys.is_empty())
                    && curve["owner"].as_str().is_some_and(|owner| {
                        crate::studio::named(&evaluated.studio["objects"], owner)
                            .is_some_and(|object| object["linked"] != false)
                    })
            })
        }) {
            result["warnings"] = json!([ba_core::blend_bridge::STATIC_GLB_ANIMATION_WARNING]);
        }
        self.writes.push((path, data, p["overwrite"] != false));
        Ok(result)
    }
}
