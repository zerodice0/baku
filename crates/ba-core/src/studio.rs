//! Project the studio writer's closed authoring subset into script data.
//! The host verifies a full SDNA round-trip before publishing the draft.
use crate::{SceneStore, blend_bridge};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    scene::{LightType, ObjectType},
};
use serde_json::{Value, json};
use std::{collections::HashMap, fs::File, path::Path, sync::Arc};

pub const IMPORT_SCRIPT: &str = r#"
ba.session.reset();
for (const material of params.materials) ba.material.create(material);
for (const item of params.objects) {
    if(item.mesh) {
        ba.mesh.from_buffers(item.mesh);
        if(item.uvs) C.object.data.uv_layers.new({name:"UVMap",do_init:false}).uv.foreach_set("vector",item.uvs.flat());
    }
    else if(item.camera) ba.camera.add(item.camera);
    else ba.light.add(item.light);
    ba.object.transform(item.transform);
}
"#;

const EQUIVALENCE_LIMIT: usize = 2 << 30;

pub struct Source(Arc<Blend<'static>>);

impl Source {
    pub fn settings(&self) -> Result<Value> {
        blend_bridge::studio_settings(&self.0)
    }

    /// `raw` is a freshly validated studio export after patching settings.
    pub fn equivalent(&self, raw: &[u8]) -> Result<bool> {
        if self.0.as_bytes().len() > EQUIVALENCE_LIMIT || raw.len() > EQUIVALENCE_LIMIT {
            return Err(ba_blend::Error::Invalid("decompression limit exceeded").into());
        }
        Ok(self.0.as_bytes() == raw)
    }
}

pub fn import(path: &Path) -> Result<(Value, Source)> {
    let mut store = SceneStore::new(ba_scene_graph::Scene::default().build()?);
    let loaded = blend_bridge::load_blend_to_store(path, &mut store)?;
    let source = Source(loaded.sidecar.into_blend());
    drop(store);
    let blend = &source.0;
    let mut materials = vec![];
    for mat in blend.materials() {
        let tree = mat.node_tree.context("missing material nodes")?;
        let input = |node: &str, field: &str| -> Result<f32> {
            Ok(tree
                .nodes
                .iter()
                .find(|n| n.idname == node)
                .and_then(|n| n.input(field))
                .context("missing studio socket")?
                .float())
        };
        let bsdf = tree
            .principled()
            .and_then(|n| n.principled())
            .context("missing Principled BSDF")?;
        materials.push(
            json!({"name":mat.name,"base_color":[mat.r,mat.g,mat.b,mat.a],
            "roughness":mat.roughness,"metallic":mat.metallic,
            "emission_color":&bsdf.emission_color[..3],"emission_strength":bsdf.emission_strength,
            "transmission":bsdf.transmission_weight,
            "noise_scale":input("ShaderNodeTexNoise","Scale")?,
            "bump_strength":input("ShaderNodeBump","Strength")?}),
        );
    }
    let meshes = blend
        .meshes()
        .map(|m| m.map(|m| (m.old, m)))
        .collect::<ba_blend::Result<HashMap<_, _>>>()?;
    let mut lights = None;
    let mut cameras = None;
    let mut objects = vec![];
    for object in blend.objects() {
        if matches!(object.ty, ObjectType::Camera | ObjectType::Light)
            && object.hide_render
            && object.hide_viewport
            && object.hide_select
        {
            continue;
        }
        let mut item = json!({"transform":{"object":object.name,"location":object.loc,"rotation":object.rot,"scale":object.scale}});
        match object.ty {
            ObjectType::Mesh => {
                let m = meshes.get(&object.data).context("missing mesh")?;
                let mut all_triangles = true;
                for w in m.face_offsets.windows(2) {
                    ensure!(
                        w[0] >= 0
                            && w[1] >= w[0].saturating_add(3)
                            && (w[1] as usize) <= m.corner_verts.len(),
                        "degenerate polygon"
                    );
                    all_triangles &= w[1] - w[0] == 3;
                }
                let has_binding = blend
                    .get(m.old)
                    .context("missing mesh block")?
                    .array("attribute_storage.dna_attributes")
                    .any(|attr| attr.string("name") == "material_index");
                let material = m
                    .material_indices
                    .first()
                    .filter(|_| has_binding)
                    .and_then(|i| object.material_slots.get(*i as usize))
                    .map(|s| &s.name);
                if let Some(uv) = m.uv_map("UVMap").filter(|_| m.uv_maps.len() == 1) {
                    item["uvs"] = json!(&*uv.values);
                }
                if all_triangles {
                    item["mesh"] = json!({"name":object.name,"positions":m.positions,"indices":m.corner_verts,"material":material});
                } else {
                    let faces: Vec<&[i32]> = m
                        .face_offsets
                        .windows(2)
                        .map(|w| &m.corner_verts[w[0] as usize..w[1] as usize])
                        .collect();
                    item["mesh"] = json!({"name":object.name,"positions":m.positions,"faces":faces,"material":material});
                }
            }
            ObjectType::Light => {
                let lamp = lights
                    .get_or_insert_with(|| blend.lights().map(|l| (l.old, l)).collect::<HashMap<_, _>>())
                    .get(&object.data)
                    .context("missing lamp")?;
                let size = match lamp.ty {
                    LightType::Area => lamp.area_size_x,
                    LightType::Sun => lamp.sun_angle,
                    _ => lamp.radius,
                };
                item["light"] = json!({"type":lamp.ty.as_str(),"size":size,"color":lamp.rgb,"energy":lamp.energy});
            }
            ObjectType::Camera => {
                let camera = cameras
                    .get_or_insert_with(|| blend.cameras().map(|c| (c.old, c)).collect::<HashMap<_, _>>())
                    .get(&object.data)
                    .context("missing camera")?;
                item["camera"] = json!({"lens":camera.lens});
            }
            _ => anyhow::bail!("unsupported object {}", object.name),
        }
        objects.push(item);
    }
    Ok((json!({"materials":materials,"objects":objects}), source))
}

pub fn equivalent(a: &Path, b: &Path) -> Result<bool> {
    let load = |p: &Path| Blend::from_reader(File::open(p)?, EQUIVALENCE_LIMIT);
    Ok(load(a)?.as_bytes() == load(b)?.as_bytes())
}
