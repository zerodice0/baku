use crate::{Document, studio};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};

pub(super) fn execute(doc: &mut Document, cmd: &str, p: &Value) -> Result<Value> {
    let name = p["object"].as_str().context("expected an object name")?;
    let eval = p["evaluated"].as_bool().unwrap_or(false);
    match cmd {
        "object.evaluated_mesh" => {
            if let Some(o) = studio::named(&doc.studio["objects"], name)
                && !matches!(o["type"].as_str(), Some("MESH" | "FONT"))
            {
                return Ok(Value::Null);
            }
            let source = if eval
                || studio::named(&doc.studio["objects"], name).is_some_and(|o| o["type"] == "FONT")
            {
                studio::evaluated(doc)?
            } else {
                std::borrow::Cow::Borrowed(&*doc)
            };
            let mesh = source
                .meshes
                .iter()
                .find(|m| m.name == name)
                .context("missing mesh object")?;
            let faces = polygons(&source, name)?;
            let mut seen = BTreeSet::new();
            let mut edges = Vec::new();
            for face in &faces {
                for (&a, &b) in face.iter().zip(face.iter().cycle().skip(1)) {
                    if seen.insert([a.min(b), a.max(b)]) {
                        edges.push([a, b]);
                    }
                }
            }
            let record = studio::named(&source.studio["objects"], name);
            let data_name = studio::mesh_data_name(record, name);
            Ok(
                json!({"name":data_name,"positions":mesh.geometry.positions,"edges":edges,"faces":faces,
                "materials":mesh.material.iter().collect::<Vec<_>>(),"smooth":record.is_some_and(|r| r["smooth"]==true)}),
            )
        }
        "object.convert" => {
            let target = p["target"].as_str().unwrap_or("MESH");
            if target != "MESH" {
                return Err(crate::fallback(format!("object.convert: {target}")));
            }
            let result = p["result"].as_str().unwrap_or(name);
            let source = studio::evaluated(doc)?;
            let mut mesh = source
                .meshes
                .iter()
                .find(|m| m.name == name)
                .context("missing mesh object")?
                .clone();
            let faces = polygons(&source, name)?;
            let mut record = studio::named(&source.studio["objects"], name)
                .cloned()
                .context("missing object record")?;
            ensure!(
                matches!(record["type"].as_str(), Some("MESH" | "FONT")),
                "conversion needs a mesh or font object"
            );
            let data = p["data"].as_str().unwrap_or(result);
            let studio = Arc::make_mut(&mut doc.studio);
            record["name"] = json!(result);
            record["data"] = json!(data);
            record["type"] = json!("MESH");
            record["faces"] = json!(faces);
            record["primitive"] = Value::Null;
            record["modifiers"] = json!([]);
            let objects = studio["objects"]
                .as_array_mut()
                .context("missing object records")?;
            if result == name {
                *objects
                    .iter_mut()
                    .find(|r| r["name"] == name)
                    .context("missing source object")? = record.clone();
                doc.meshes
                    .iter_mut()
                    .find(|m| m.name == name)
                    .context("missing source geometry")?
                    .geometry = mesh.geometry;
            } else {
                ensure!(
                    objects.iter().all(|r| r["name"] != result),
                    "conversion object name is already in use"
                );
                mesh.name = result.into();
                doc.meshes.push(mesh);
                objects.push(record.clone());
            }
            let meshes = studio["meshes"]
                .as_array_mut()
                .context("missing mesh records")?;
            if meshes.iter().all(|m| m["name"] != data) {
                meshes.push(json!({"name":data}));
            }
            Ok(record)
        }
        _ => bail!("unknown direct mesh operation '{cmd}'"),
    }
}

fn polygons(doc: &Document, name: &str) -> Result<Vec<Vec<u32>>> {
    if let Some(faces) = crate::polygons::faces(doc, name)? {
        return Ok(faces);
    }
    let mesh = doc
        .meshes
        .iter()
        .find(|m| m.name == name)
        .context("missing mesh object")?;
    Ok(mesh.geometry.indices.iter().map(|t| t.to_vec()).collect())
}
