//! Blender's glTF add-on stores variant names on the scene and the slot mappings
//! on each mesh. Pointer properties keep alternate materials alive on save.

use super::model::VariantMapping;
use ba_core::dom::{Handle, NativeEngine, RegisteredProperty as Prop, Result, ShimError};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

const NAMES: &str = "gltf2_KHR_materials_variants_variants";
const MAPPINGS: &str = "gltf2_variant_mesh_data";
const DEFAULTS: &str = "gltf2_variant_default_materials";
const SLOT: &str = "material_slot_index";
const INDEX: &str = "variant_idx";

fn scene_names(engine: &NativeEngine, scene: Handle) -> Result<Vec<String>> {
    Ok(engine.system_idprop_get(scene, NAMES)?
        .and_then(|value| match value { Value::Array(rows) => Some(rows), _ => None })
        .into_iter().flatten()
        .map(|mut row| match row["name"].take() { Value::String(name) => name, _ => String::new() })
        .collect())
}

fn integer(value: usize) -> Result<i32> {
    i32::try_from(value).map_err(|_| ShimError::range("glTF variant or material slot index overflow"))
}

/// Map imported indices to the destination scene without invalidating meshes
/// already using that scene's variant list.
pub(super) fn register_scene(engine: &mut NativeEngine, imported: &[String]) -> Result<Vec<i32>> {
    if imported.is_empty() {
        return Ok(Vec::new());
    }
    let scene = engine.active_scene()?;
    let mut names = scene_names(engine, scene)?;
    let count = names.len();
    let indices = imported.iter().map(|name| {
        let index = names.iter().position(|entry| entry == name).unwrap_or_else(|| {
            names.push(name.clone());
            names.len() - 1
        });
        integer(index)
    }).collect::<Result<Vec<_>>>()?;
    if names.len() != count {
        let rows = names.iter().enumerate().map(|(index, name)| {
            Ok(vec![(INDEX, Prop::Int(integer(index)?)), ("name", Prop::Text(name))])
        }).collect::<Result<Vec<_>>>()?;
        engine.system_idprops_set(scene, &[(NAMES, Prop::Collection(rows))])?;
    }
    Ok(indices)
}

pub(super) fn store_mesh(
    engine: &mut NativeEngine, mesh: Handle, mappings: &[VariantMapping], indices: &[i32],
    slots: &[Option<Handle>], materials: &[Handle],
) -> Result<()> {
    if mappings.is_empty() {
        return Ok(());
    }
    let mut mapped_slots = BTreeSet::new();
    let mut rows = Vec::with_capacity(mappings.len());
    for mapping in mappings {
        mapped_slots.insert(mapping.slot);
        let material = mapping.material.map(|index| materials[index]);
        let variants = mapping.variants.iter().map(|&index| {
            vec![("variant", Prop::Group(vec![(INDEX, Prop::Int(indices[index]))]))]
        }).collect();
        rows.push(vec![
            (SLOT, Prop::Int(integer(mapping.slot)?)),
            ("material", Prop::Id(material)),
            ("variants", Prop::Collection(variants)),
        ]);
    }
    let defaults = mapped_slots.into_iter().map(|slot| {
        Ok(vec![(SLOT, Prop::Int(integer(slot)?)), ("default_material", Prop::Id(slots[slot]))])
    }).collect::<Result<Vec<_>>>()?;
    engine.system_idprops_set(mesh, &[
        (DEFAULTS, Prop::Collection(defaults)), (MAPPINGS, Prop::Collection(rows)),
    ])
}

/// Resolve material pointers to the names used by the glTF material writer.
pub(super) fn read_mesh(
    engine: &NativeEngine, mesh: Handle, names: &mut Option<Vec<String>>,
) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    let Some(Value::Array(rows)) = engine.system_idprop_get(mesh, MAPPINGS)? else {
        return Ok(out);
    };
    if names.is_none() {
        *names = Some(scene_names(engine, engine.active_scene()?)?);
    }
    let names = names.as_deref().unwrap_or_default();
    let slot_count = engine.value(mesh)?.int("totcol").max(0) as usize;
    for row in &rows {
        let Some(slot) = row[SLOT].as_u64().and_then(|v| usize::try_from(v).ok()).filter(|&v| v < slot_count) else {
            continue;
        };
        for reference in row["variants"].as_array().into_iter().flatten() {
            let Some(name) = reference["variant"][INDEX].as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| names.get(index)) else { continue; };
            let slots = out.entry(name).or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut().expect("variant slots are an array");
            if slots.len() <= slot {
                slots.resize(slot + 1, Value::Null);
            }
            slots[slot] = row["material"].clone();
        }
    }
    Ok(out)
}
