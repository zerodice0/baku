//! Write the supported authored modifier records into a .blend checkpoint.
use crate::{Document, studio::named};
use anyhow::Result;
use ba_blend::Blend;
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Field {
    Property(&'static str),
    Object(&'static str),
    Collection(&'static str),
    Pin,
    Metadata,
}

fn field(kind: &str, key: &str) -> Option<Field> {
    use Field::*;
    Some(match key {
        "type" | "name" | "is_active" | "rna_type" | "execution_time" | "persistent_uid"
        | "is_override_data" => Metadata,
        "show_render" => Property("show_render"),
        "show_viewport" => Property("show_viewport"),
        "use_pin_to_last" => Pin,
        _ => match kind {
            "ARRAY" => match key {
                "count" => Property("count"),
                "fit_type" => Property("fit_type"),
                "fit_length" => Property("fit_length"),
                "curve" => Object("curve_object"),
                "use_relative_offset" => Property("use_relative_offset"),
                "relative_offset_displace" => Property("relative_offset_displace"),
                "use_constant_offset" => Property("use_constant_offset"),
                "constant_offset_displace" => Property("constant_offset_displace"),
                "use_object_offset" => Property("use_object_offset"),
                "offset_object" => Object("offset_object"),
                "use_merge_vertices" => Property("use_merge_vertices"),
                "use_merge_vertices_cap" => Property("use_merge_vertices_cap"),
                "merge_threshold" => Property("merge_threshold"),
                _ => return None,
            },
            "MIRROR" => match key {
                "use_axis" => Property("use_axis"),
                "use_bisect_axis" => Property("use_bisect_axis"),
                "use_bisect_flip_axis" => Property("use_bisect_flip_axis"),
                "use_clip" => Property("use_clip"),
                "use_mirror_merge" => Property("use_mirror_merge"),
                "merge_threshold" => Property("merge_threshold"),
                "mirror_object" => Object("mirror_object"),
                "use_mirror_u" => Property("use_mirror_u"),
                "use_mirror_v" => Property("use_mirror_v"),
                "use_mirror_vertex_groups" => Property("use_mirror_vertex_groups"),
                _ => return None,
            },
            "BOOLEAN" => match key {
                "operation" => Property("operation"),
                "solver" => Property("solver"),
                "operand_type" => Property("operand_type"),
                "object" => Object("object"),
                "collection" => Collection("collection"),
                "use_self" => Property("use_self"),
                "use_hole_tolerant" => Property("use_hole_tolerant"),
                "double_threshold" => Property("double_threshold"),
                "material_mode" => Property("material_mode"),
                _ => return None,
            },
            "SUBSURF" => match key {
                "levels" => Property("levels"),
                "render_levels" => Property("render_levels"),
                "subdivision_type" => Property("subdivision_type"),
                _ => return None,
            },
            "SOLIDIFY" => match key {
                "thickness" => Property("thickness"),
                "offset" => Property("offset"),
                "use_rim" => Property("use_rim"),
                "use_rim_only" => Property("use_rim_only"),
                "use_even_offset" => Property("use_even_offset"),
                "use_quality_normals" => Property("use_quality_normals"),
                "use_flat_faces" => Property("use_flat_faces"),
                "material_offset" => Property("material_offset"),
                "material_offset_rim" => Property("material_offset_rim"),
                _ => return None,
            },
            "BEVEL" => match key {
                "width" => Property("width"),
                "segments" => Property("segments"),
                "affect" => Property("affect"),
                "limit_method" => Property("limit_method"),
                "angle_limit" => Property("angle_limit"),
                "use_clamp_overlap" => Property("use_clamp_overlap"),
                "offset_type" => Property("offset_type"),
                "profile" => Property("profile"),
                "material" => Property("material"),
                "loop_slide" => Property("loop_slide"),
                "harden_normals" => Property("harden_normals"),
                _ => return None,
            },
            "DISPLACE" => match key {
                "strength" => Property("strength"),
                "mid_level" => Property("mid_level"),
                "direction" => Property("direction"),
                "space" => Property("space"),
                _ => return None,
            },
            "TRIANGULATE" => match key {
                "quad_method" => Property("quad_method"),
                "ngon_method" => Property("ngon_method"),
                "min_vertices" => Property("min_vertices"),
                "keep_custom_normals" => Property("keep_custom_normals"),
                _ => return None,
            },
            _ => return None,
        },
    })
}

fn serializable(record: &Value) -> bool {
    let Some(kind) = record["type"].as_str() else {
        return false;
    };
    matches!(
        kind,
        "ARRAY"
            | "MIRROR"
            | "SUBSURF"
            | "SOLIDIFY"
            | "BEVEL"
            | "DISPLACE"
            | "TRIANGULATE"
            | "BOOLEAN"
    ) && record["name"].as_str().is_some()
        && record
            .as_object()
            .is_some_and(|props| props.keys().all(|key| field(kind, key).is_some()))
}

fn stack_for<'a>(doc: &'a Document, object: &str) -> &'a [Value] {
    named(&doc.studio["objects"], object)
        .and_then(|record| record["modifiers"].as_array())
        .map_or(&[], Vec::as_slice)
}

pub(crate) fn keeps_stack(doc: &Document, object: &str) -> bool {
    stack_for(doc, object).iter().all(serializable)
}

fn author_record(engine: &mut NativeEngine, object: Handle, m: &Value) -> DomResult<Handle> {
    let kind = m["type"].as_str().unwrap_or_default();
    let modifier = engine.add_object_modifier(object, kind, m["name"].as_str())?;
    for (key, value) in m.as_object().into_iter().flatten() {
        match field(kind, key) {
            Some(Field::Metadata | Field::Pin) => {}
            Some(Field::Property(path)) => {
                let value = match (kind, key.as_str(), value.as_str()) {
                    ("BOOLEAN", "solver", Some("FAST")) => json!("FLOAT"),
                    ("TRIANGULATE", "quad_method", Some("ALTERNATE")) => json!("FIXED_ALTERNATE"),
                    ("TRIANGULATE", "quad_method", Some("SHORT_EDGE")) => {
                        json!("SHORTEST_DIAGONAL")
                    }
                    ("TRIANGULATE", "quad_method", Some("LONG_EDGE")) => json!("LONGEST_DIAGONAL"),
                    ("TRIANGULATE", "ngon_method", Some("EAR_CLIP")) => json!("CLIP"),
                    _ => match value
                        .as_f64()
                        .filter(|n| n.fract() == 0. && n.abs() < 9.0e15)
                    {
                        Some(n) => json!(n as i64),
                        None => value.clone(),
                    },
                };
                engine.set_json(modifier, path, value)?;
            }
            Some(Field::Object(path) | Field::Collection(path)) => {
                let kind = if matches!(field(kind, key), Some(Field::Collection(_))) {
                    Kind::Collection
                } else {
                    Kind::Object
                };
                let target = value
                    .as_str()
                    .map(|name| engine.find(kind, name))
                    .transpose()?;
                engine.set_ptr(modifier, path, target)?;
            }
            None => return Err(ShimError::unsupported(format!("cannot save {kind}.{key}"))),
        }
    }
    Ok(modifier)
}

pub(crate) fn write_stacks(file: Blend<'static>, doc: &Document) -> Result<Blend<'static>> {
    let records: Vec<_> = doc.studio["objects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|record| {
            let name = record["name"].as_str()?;
            let stack = record["modifiers"].as_array()?;
            (!stack.is_empty() && record["linked"] != false && stack.iter().all(serializable))
                .then_some((name, stack))
        })
        .collect();
    if records.is_empty() {
        return Ok(file);
    }
    let mut engine = NativeEngine::from_bytes(file.as_bytes())?;
    drop(file);
    engine.with_deferred_eval(|engine| {
        for (name, stack) in records {
            let object = engine.find(Kind::Object, name)?;
            let mut active = None;
            let mut pinned = Vec::new();
            for m in stack {
                let modifier = author_record(engine, object, m)?;
                if m["is_active"] == true {
                    active = Some(modifier);
                }
                if m["use_pin_to_last"] == true {
                    pinned.push(modifier);
                }
            }
            for modifier in pinned.into_iter().rev() {
                engine.set_modifier_pin_last(modifier, true)?;
            }
            if stack.iter().any(|m| m.get("is_active").is_some()) {
                engine.set_active_modifier(object, active)?;
            }
        }
        Ok(())
    })?;
    Ok(Blend::from_raw(engine.exact_save().to_vec())?)
}
