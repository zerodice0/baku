//! RNA authoring metadata travels separately from large vertex buffers.
//! The VM owns a private copy; sync at a save, geometry barrier or successful
//! return. Evaluating a pending stack must never bake it into the next frame.
use crate::{
    Camera, Document, Draft, Light, Material, Transform, edit, fallback, images, modifiers, text,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashMap, sync::Arc};

pub(crate) fn named<'a>(records: &'a Value, name: &str) -> Option<&'a Value> {
    records.as_array()?.iter().find(|r| r["name"] == name)
}

pub(crate) fn index(records: &Value) -> HashMap<&str, &Value> {
    let mut index = HashMap::new();
    for record in records.as_array().into_iter().flatten() {
        if let Some(name) = record["name"].as_str() {
            index.entry(name).or_insert(record);
        }
    }
    index
}

mod mesh_edit;

/// The mesh datablock name an object references, defaulting to its own name.
pub(crate) fn mesh_data_name<'a>(record: Option<&'a Value>, name: &'a str) -> &'a str {
    record.and_then(|record| record["data"].as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(name)
}

pub(crate) fn device_count(doc: &Document) -> usize {
    doc.studio["objects"].as_array().map_or_else(
        || usize::from(doc.camera.is_some()) + usize::from(doc.light.is_some()),
        |objects| {
            objects
                .iter()
                .filter(|o| {
                    o["linked"] != false
                        && matches!(o["type"].as_str(), Some("LIGHT" | "CAMERA" | "EMPTY"))
                })
                .count()
        },
    )
}

fn string<'a>(record: &'a Value, key: &str) -> Result<&'a str> {
    record[key]
        .as_str()
        .with_context(|| format!("missing {key}"))
}

fn transform(record: &Value) -> Result<Transform> {
    let t = Transform::deserialize(record)?;
    ensure!(t.matrix().is_finite(), "non-finite transform");
    Ok(t)
}

fn apply_state(doc: &mut Document, mut state: Value) -> Result<()> {
    for key in [
        "meshes",
        "fonts",
        "materials",
        "cameras",
        "lights",
        "images",
        "worlds",
        "collections",
    ] {
        let mut seen = std::collections::HashSet::new();
        for rec in state[key].as_array().context("missing data collection")? {
            let name = string(rec, "name")?;
            ensure!(
                !name.is_empty() && name.len() < 64 && !name.contains('\0') && seen.insert(name),
                "invalid or duplicate {key} name"
            );
            for prop in [
                "size",
                "angle",
                "shadow_soft_size",
                "energy",
                "lens",
                "noise_scale",
                "bump_strength",
                "metallic",
                "roughness",
            ] {
                if let Some(v) = rec[prop].as_f64() {
                    ensure!(
                        (v as f32).is_finite() && v >= 0. && (prop != "lens" || v > 0.),
                        "invalid {key}.{prop}"
                    );
                }
            }
        }
    }
    let objects = state["objects"].as_array().context("missing objects")?;
    if let Some(active) = state["scene"]["camera"].as_str()
        && !objects
            .iter()
            .any(|o| o["name"] == active && o["type"] == "CAMERA" && o["linked"] == true)
    {
        return Err(fallback("scene.camera: unlinked camera"));
    }
    let mut names = std::collections::HashSet::new();
    let mut meshes: HashMap<_, _> = doc.meshes.iter().enumerate()
        .map(|(i, mesh)| (mesh.name.clone(), i)).collect();
    let cameras = index(&state["cameras"]);
    let lights = index(&state["lights"]);
    let mut camera = None;
    let mut light = None;
    for o in objects {
        let name = string(o, "name")?;
        ensure!(
            !name.is_empty() && name.len() < 64 && !name.contains('\0') && names.insert(name),
            "invalid or duplicate object name"
        );
        let t = transform(o)?;
        match string(o, "type")? {
            "MESH" | "FONT" => {
                let material = Option::<String>::deserialize(&o["material"])?;
                let data = o["data"]
                    .as_str()
                    .filter(|data| !data.is_empty())
                    .unwrap_or(name);
                if let Some(&i) = meshes.get(name) {
                    doc.meshes[i].transform = t;
                    doc.meshes[i].material = material;
                } else {
                    let geometry = doc.meshes[*meshes.get(data).context("missing mesh")?].geometry.clone();
                    meshes.insert(name.to_owned(), doc.meshes.len());
                    doc.meshes.push(crate::Object {
                        name: name.to_owned(),
                        transform: t,
                        geometry,
                        material,
                    });
                }
            }
            "EMPTY" => {}
            "CAMERA"
                if o["linked"] != false
                    && (camera.is_none() || state["scene"]["camera"] == name) =>
            {
                let data = cameras.get(string(o, "data")?).context("missing camera")?;
                camera = Some(Camera {
                    transform: t,
                    lens: f32::deserialize(&data["lens"])?,
                });
            }
            "LIGHT" if o["linked"] != false && light.is_none() => {
                let data = lights.get(string(o, "data")?).context("missing light")?;
                let kind = string(data, "type")?;
                let size = match kind {
                    "SUN" => "angle",
                    "POINT" => "shadow_soft_size",
                    "AREA" => "size",
                    _ => return Err(fallback(format!("bpy.data.lights: {kind}"))),
                };
                light = Some(Light {
                    transform: t,
                    kind: kind.into(),
                    color: <[f32; 3]>::deserialize(&data["color"])?,
                    energy: f32::deserialize(&data["energy"])?,
                    size: f32::deserialize(&data[size])?,
                });
            }
            "CAMERA" | "LIGHT" | "ARMATURE" => {}
            other => return Err(fallback(format!("bpy.data.objects: {other}"))),
        }
    }
    let mut materials = Vec::new();
    for raw in state["materials"].as_array().context("missing materials")? {
        let mut mat = Material {
            name: string(raw, "name")?.into(),
            base_color: <[f32; 4]>::deserialize(&raw["diffuse_color"])?,
            metallic: f32::deserialize(&raw["metallic"])?,
            roughness: f32::deserialize(&raw["roughness"])?,
            ..Default::default()
        };
        if let Some(n) = raw["noise_scale"].as_f64() {
            mat.noise_scale = n as f32;
        }
        if let Some(n) = raw["bump_strength"].as_f64() {
            mat.bump_strength = n as f32;
        }
        // Preserve PBR values in export formats which carry only a subset.
        if raw["use_nodes"] == true {
            for node in raw["tree"]["nodes"].as_array().into_iter().flatten() {
                for input in node["inputs"].as_array().into_iter().flatten() {
                    if input["value"].is_null() {
                        continue;
                    }
                    let v = &input["value"];
                    match (node["type"].as_str(), input["name"].as_str()) {
                        (Some("ShaderNodeBsdfPrincipled"), Some("Base Color")) => {
                            mat.base_color = <[f32; 4]>::deserialize(v)?
                        }
                        (Some("ShaderNodeBsdfPrincipled"), Some("Metallic")) => {
                            mat.metallic = f32::deserialize(v)?
                        }
                        (Some("ShaderNodeBsdfPrincipled"), Some("Roughness")) => {
                            mat.roughness = f32::deserialize(v)?
                        }
                        (Some("ShaderNodeTexNoise"), Some("Scale")) => {
                            mat.noise_scale = f32::deserialize(v)?
                        }
                        (Some("ShaderNodeBump"), Some("Strength")) => {
                            mat.bump_strength = f32::deserialize(v)?
                        }
                        _ => {}
                    }
                }
            }
        }
        materials.push(mat);
    }
    // A mesh can keep its name while the original owner becomes single-user.
    fn mesh_record(o: &Value) -> Option<(&str, &str)> {
        if !matches!(o["type"].as_str(), Some("MESH" | "FONT")) { return None; }
        let name = o["name"].as_str()?;
        Some((name, mesh_data_name(Some(o), name)))
    }
    let mut data_sources = HashMap::new();
    for (name, data) in objects.iter().filter_map(mesh_record) {
        if let Some(&index) = meshes.get(name) {
            if name == data {
                data_sources.insert(data, index);
            } else {
                data_sources.entry(data).or_insert(index);
            }
        }
    }
    for (name, data) in objects.iter().filter_map(mesh_record) {
        if let (Some(&source), Some(&target)) = (data_sources.get(data), meshes.get(name))
            && source != target
        {
            doc.meshes[target].geometry = doc.meshes[source].geometry.clone();
        }
    }
    doc.materials = materials;
    doc.camera = camera;
    doc.light = light;
    doc.active = Option::<String>::deserialize(&state["active"])?;
    doc.absorb_bulk(&mut state);
    if doc.studio.as_ref() != &state {
        doc.studio = Arc::new(state);
    }
    Ok(())
}

pub(crate) fn evaluated(doc: &Document) -> Result<Cow<'_, Document>> {
    evaluate(doc, false)
}

pub(crate) fn for_blend(doc: &Document) -> Result<Cow<'_, Document>> {
    evaluate(doc, true)
}

fn evaluate(doc: &Document, keep_stacks: bool) -> Result<Cow<'_, Document>> {
    let mut result = Cow::Borrowed(doc);
    let mut fonts = None;
    for (index, record) in doc.studio["objects"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let name = string(record, "name")?;
        if record["linked"] == false {
            result.to_mut().meshes.retain(|m| m.name != name);
            continue;
        }
        if record["type"] == "FONT" {
            let data = *fonts.get_or_insert_with(|| self::index(&doc.studio["fonts"]))
                .get(string(record, "data")?).context("missing text data")?;
            let mesh = result
                .to_mut()
                .meshes
                .iter_mut()
                .find(|m| m.name == name)
                .context("missing text object")?;
            if data["bevel_depth"].as_f64().is_some_and(|d| d != 0.) {
                return Err(fallback("text.bevel_depth"));
            }
            let mut fields = data.clone();
            if let Some(fields) = fields.as_object_mut() {
                for k in ["name", "resolution_u", "bevel_resolution", "bevel_depth"] {
                    fields.remove(k);
                }
            }
            let input = mesh.geometry.clone();
            mesh.geometry = input.evaluate(true, &fields, || Ok(text::geometry(&fields)?.into()))?;
        }
        if keep_stacks {
            if modifiers::keeps_stack(doc, name) {
                continue;
            }
            result.to_mut().warn(format!("Object '{name}': modifier stack was baked for .blend output"));
        }
        for m in record["modifiers"].as_array().into_iter().flatten() {
            if m["show_viewport"] == false
                || (m["type"] == "BOOLEAN"
                    && m["operand_type"] != "COLLECTION"
                    && m["object"].is_null())
            {
                continue;
            }
            let doc = result.to_mut();
            let mut faces = Value::Null;
            let is_boolean = m["type"] == "BOOLEAN";
            if doc.studio["objects"][index]["faces"].is_null()
                && doc.studio["objects"][index]["uv"].is_null()
                && !is_boolean
                && m["use_object_offset"] != true
                && m["offset_object"].is_null()
                && let Some(i) = doc.meshes.iter().position(|mesh| mesh.name == name)
            {
                let input = doc.meshes[i].geometry.clone();
                doc.meshes[i].geometry = input.evaluate(false, m, || {
                    modifiers::apply(doc, name, m)?;
                    Ok(doc.meshes[i].geometry.clone())
                })?;
            } else if let Some(mut polygons) = crate::polygons::apply(doc, name, m)? {
                faces = polygons["faces"].take();
            } else {
                modifiers::apply(doc, name, m)?;
            }
            let rec = &mut Arc::make_mut(&mut doc.studio)["objects"][index];
            rec["faces"] = faces;
            rec["primitive"] = Value::Null;
            if is_boolean {
                rec["uv"] = Value::Null;
            }
        }
        if keep_stacks && let Some(data) = record["data"].as_str() {
            // Baked data must not alias the authored mesh of another object.
            if doc.studio["objects"].as_array().is_some_and(|objects| {
                objects.iter().enumerate().any(|(i, other)| i != index && other["data"] == data)
            }) {
                let records = &doc.studio["meshes"];
                let mut baked = format!("Baked.{index}");
                while named(records, &baked).is_some() {
                    baked.push('_');
                }
                Arc::make_mut(&mut result.to_mut().studio)["objects"][index]["data"] = json!(baked);
            }
        }
    }
    Ok(result)
}

fn mesh_source<'a>(doc: &'a Document, p: &Value) -> Result<Cow<'a, Document>> {
    if p["original"] == true {
        Ok(Cow::Borrowed(doc))
    } else {
        evaluated(doc)
    }
}

impl Document {
    fn studio_metadata(&self, delta: bool) -> Value {
        let objects = index(&self.studio["objects"]);
        let mesh_data = delta.then(|| index(&self.studio["meshes"]));
        let same_vec = |record: &Value, actual: [f32; 3]| {
            record.as_array().is_some_and(|items| {
                items.len() == 3 && items.iter().zip(actual).all(|(n, x)|
                    n.as_f64().is_some_and(|n| n.to_bits() == f64::from(x).to_bits()))
            })
        };
        let meshes: Vec<_> = self.meshes.iter().filter_map(|m| {
            let object = objects.get(m.name.as_str()).copied();
            let data = mesh_data_name(object, &m.name);
            if mesh_data.as_ref().is_some_and(|meshes| meshes.contains_key(data))
                && let Some(o) = object
                && o["data"] == data
                && o.get("material").is_some_and(|v| match &m.material {
                    Some(name) => v == name,
                    None => v.is_null(),
                })
                && same_vec(&o["location"], m.transform.location)
                && same_vec(&o["rotation"], m.transform.rotation)
                && same_vec(&o["scale"], m.transform.scale)
            {
                return None;
            }
            Some(json!({"name":m.name,"data":data,"material":m.material,"transform":m.transform}))
        }).collect();
        if delta {
            let materials = index(&self.studio["materials"]);
            let missing: Vec<_> = self.materials.iter()
                .filter(|m| !materials.contains_key(m.name.as_str())).collect();
            json!({"meshes":meshes,"materials":missing,"active":self.active})
        } else {
            json!({"meshes":meshes,"materials":self.materials,"active":self.active,"camera":self.camera,"light":self.light})
        }
    }

    fn studio_snapshot(&self) -> Value {
        let mut result = self.studio_metadata(false);
        let mut state = self.studio.as_ref().clone();
        if let Some(fields) = state.as_object_mut() {
            fields.extend(self.bulk.fields().iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        result["state"] = state;
        result
    }

    pub(crate) fn studio_snapshot_text(&self) -> Result<String> {
        #[derive(serde::Serialize)]
        struct Snapshot<'a> {
            #[serde(flatten)]
            metadata: Value,
            state: &'a Value,
        }
        Ok(serde_json::to_string(&Snapshot {
            metadata: self.studio_metadata(self.studio.is_object()),
            state: &self.studio,
        })?)
    }
}

// Unread sections of the initial snapshot still cross the same number model
// as sections that made the round trip through HostValue.
fn snapshot_json(value: &Value) -> Value {
    match value {
        Value::Number(n) => match n.as_f64() {
            Some(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => Value::from(n as i64),
            Some(n) => Value::from(n),
            None => Value::Null,
        },
        Value::Array(items) => Value::Array(items.iter().map(snapshot_json).collect()),
        Value::Object(fields) => Value::Object(fields.iter()
            .map(|(k, v)| (k.clone(), snapshot_json(v))).collect()),
        other => other.clone(),
    }
}

impl Draft {
    pub(crate) fn studio_sync(&mut self, mut state: Value) -> Result<Value> {
        images::sequence_frames(self.root.as_deref(), &mut state)?;
        apply_state(&mut self.doc, state)?;
        self.dirty = true;
        Ok(Value::Null)
    }

    pub(crate) fn studio_sync_sections(
        &mut self,
        base: &Document,
        mut sections: Value,
        replaced: &Value,
        record_names: &Value,
    ) -> Result<Value> {
        let fields = sections.as_object_mut().context("missing studio sections")?;
        let replaced = replaced.as_array().context("missing studio section names")?;
        if let Some(record_names) = record_names.as_array() {
            let Some(Value::Array(records)) = fields.remove("objects") else {
                anyhow::bail!("missing studio object records");
            };
            let mut updates: HashMap<_, _> = record_names.iter().zip(records)
                .filter_map(|(name, record)| name.as_str().map(|name| (name, record)))
                .collect();
            let baseline = base.studio["objects"].as_array().context("missing objects")?;
            let merged = baseline.iter().map(|record| {
                record["name"].as_str().and_then(|name| updates.remove(name))
                    .unwrap_or_else(|| snapshot_json(record))
            }).collect();
            fields.insert("objects".into(), Value::Array(merged));
        }
        for (key, value) in base.studio.as_object().into_iter().flatten().chain(base.bulk.fields()) {
            if !fields.contains_key(key) && !replaced.iter().any(|name| name.as_str() == Some(key.as_str())) {
                fields.insert(key.clone(), snapshot_json(value));
            }
        }
        self.studio_sync(sections)
    }

    pub(crate) fn studio_call(&mut self, cmd: &str, p: &Value) -> Result<Value> {
        match cmd {
            "studio.read" => return Ok(self.doc.studio_snapshot()),
            "studio.image" => return images::load(self.root.as_deref(), string(p, "path")?),
            "studio.sync" => return self.studio_sync(p.clone()),
            "studio.boolean" => {
                let name = string(p, "base")?;
                let mut geometry =
                    crate::boolean::boolean(&|name| self.doc.mesh(name), p)?.unwrap_or_default();
                let ob = self
                    .doc
                    .meshes
                    .iter_mut()
                    .find(|m| m.name == name)
                    .context("missing boolean target")?;
                let basis = ob.transform.matrix();
                ensure!(basis.determinant().is_normal(), "singular boolean target");
                let inverse = basis.inverse();
                for point in &mut geometry.positions {
                    *point = inverse.transform_point3((*point).into()).to_array();
                }
                if basis.determinant() < 0. {
                    for tri in &mut geometry.indices {
                        tri.swap(1, 2);
                    }
                }
                ob.geometry = geometry.into();
            }
            "studio.cube_faces" => return Ok(json!({
                "faces": ba_shape::CUBE_QUADS,
                "uvs": ba_shape::primitives::CUBE_UV_CROSS,
            })),
            "studio.apply" => {
                let name = string(p, "object")?;
                if let Some(result) = crate::polygons::apply(&mut self.doc, name, &p["modifier"])? {
                    self.dirty = true;
                    return Ok(result);
                }
                modifiers::apply(&mut self.doc, name, &p["modifier"])?;
            }
            "object.evaluated_mesh" => return mesh_edit::execute(&mut self.doc, cmd, p),
            "object.convert" => {
                let result = mesh_edit::execute(&mut self.doc, cmd, p)?;
                self.dirty = true;
                return Ok(result);
            }
            "studio.triangles" => {
                let name = string(p, "object")?;
                let evaluated = mesh_source(&self.doc, p)?;
                let mesh = evaluated
                    .meshes
                    .iter()
                    .find(|o| o.name == name)
                    .context("missing mesh")?;
                return Ok(json!(mesh.geometry.indices.len()));
            }
            "studio.stats" => {
                let evaluated = mesh_source(&self.doc, p)?;
                let name = string(p, "object")?;
                let mut result = edit::stats(&evaluated, &json!({"object":name}))?;
                let mesh = evaluated
                    .meshes
                    .iter()
                    .find(|o| o.name == name)
                    .context("missing mesh")?;
                if let Some(faces) = crate::polygons::faces(&evaluated, name)? {
                    result["polygons"] = json!(faces.len());
                    result["edges"] = json!(crate::polygons::edge_count(&faces));
                    return Ok(result);
                }
                let mut edges = std::collections::HashSet::new();
                for &[a, b, c] in &mesh.geometry.indices {
                    for (x, y) in [(a, b), (b, c), (c, a)] {
                        edges.insert((x.min(y), x.max(y)));
                    }
                }
                result["edges"] = json!(edges.len());
                return Ok(result);
            }
            "studio.vertex" => {
                let evaluated = mesh_source(&self.doc, p)?;
                return edit::vertex(&evaluated, &json!({"object":p["object"],"index":p["index"]}));
            }
            "studio.transform_apply"
            | "studio.duplicate"
            | "studio.empty_mesh"
            | "studio.from_pydata" => {
                let result = edit::command(&mut self.doc, cmd, p)?;
                self.dirty = true;
                return Ok(result);
            }
            _ => return Err(fallback(cmd)),
        }
        self.dirty = true;
        Ok(Value::Null)
    }
}

pub(crate) struct Visibility<'a> {
    key: &'static str,
    reachable: Option<std::collections::HashSet<&'a str>>,
}

impl<'a> Visibility<'a> {
    pub(crate) fn new(studio: &'a Value, key: &'static str) -> Self {
        let reachable = studio["collections"].as_array().map(|collections| {
            let mut children = HashMap::<_, Vec<_>>::new();
            let mut first = HashMap::new();
            for r in collections {
                if let Some(name) = r["name"].as_str() {
                    first.entry(name).or_insert(r);
                    children.entry(name).or_default().extend(
                        r["children"].as_array().into_iter().flatten().filter_map(Value::as_str),
                    );
                }
            }
            let mut pending = vec!["Collection"];
            let mut reachable = std::collections::HashSet::new();
            while let Some(name) = pending.pop() {
                if !first.get(name).is_some_and(|r| r[key] == true)
                    && reachable.insert(name)
                    && let Some(children) = children.get(name)
                {
                    pending.extend(children.iter().copied());
                }
            }
            reachable
        });
        Self { key, reachable }
    }

    pub(crate) fn hidden(&self, record: &Value) -> bool {
        record[self.key] == true || self.reachable.as_ref().is_some_and(|reachable| {
            record["collections"].as_array().is_some_and(|names| {
                !names.is_empty() && !names.iter().filter_map(Value::as_str).any(|name| reachable.contains(name))
            })
        })
    }
}

pub(crate) fn visibility(file: &mut ba_blend::Blend<'_>, studio: &Value) -> Result<()> {
    let mut edits = Vec::new();
    let objects = index(&studio["objects"]);
    let viewport = Visibility::new(studio, "hide_viewport");
    let render = Visibility::new(studio, "hide_render");
    for ob in file.ids("OB") {
        let Some(&record) = objects.get(ob.id_name()) else {
            continue;
        };
        let flags = u32::from(viewport.hidden(record))
            | (u32::from(render.hidden(record)) << 2)
            | (u32::from(record["hide_camera"] == true) << 3);
        if flags != 0 {
            let f = ob
                .field("visibility_flag")
                .or_else(|| ob.field("restrictflag"))
                .context("visibility flag")?;
            ensure!(
                matches!(f.bytes().len(), 1 | 2 | 4),
                "unexpected visibility flags"
            );
            edits.push((ob.old(), f.offset(), f.bytes().len(), flags));
        }
    }
    for (old, start, len, flags) in edits {
        file.data_mut(old)?[start..start + len].copy_from_slice(&flags.to_le_bytes()[..len]);
    }
    Ok(())
}

/// Default planar UVs are corner attributes, not per-vertex data. Preserve
/// the winding of both triangles even after an object transform is baked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Uv {
    None,
    Shape,
    Plane,
}

impl Uv {
    pub(crate) fn mode(record: Option<&Value>, mesh: &crate::mesh::Mesh) -> Self {
        if record.is_some_and(|r| r["shape"] == true) {
            Self::Shape
        } else if record.is_some_and(|r| r["isDecal"] == true || r["primitive"] == "plane")
            && mesh.positions.len() == 4
            && mesh.indices.len() == 2
        {
            Self::Plane
        } else {
            Self::None
        }
    }

    pub(crate) fn get(self, mesh: &crate::mesh::Mesh) -> &[[f32; 2]] {
        match self {
            Self::None => &[],
            Self::Shape => mesh.derived().uv[0].get_or_init(|| crate::shape::uv(mesh)),
            Self::Plane => mesh.derived().uv[1].get_or_init(|| {
                let corners = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]];
                mesh.indices.iter().flatten().map(|&i| corners[i as usize]).collect()
            }),
        }
    }
}
