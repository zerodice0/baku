//! Keep the Blender dependency closure alongside the editable shape projection.
//! The projection serves geometry tools; the closure is authoritative for
//! authored data that has no equivalent in the shape kernel.
use super::import::{ImportPlacement, import_name, resolve_confined};
use crate::{Document, Draft, Geometry, Object, Transform, mesh::Mesh, studio};
use anyhow::{Context, Result, ensure};
use ba_blend::{Blend, Compression, Value as Record, linker, scene::ObjectType, writer::Scene};
use ba_core::dom::{Handle, Kind, NativeEngine};
use base64::{Engine, engine::general_purpose::STANDARD};
use glam::{Mat4, Vec3};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    sync::Arc,
};

const PAYLOADS: &str = "__shape_imports";
const MAX_BLEND_BYTES: usize = 2 << 30;

fn roots(file: &Blend<'_>) -> Result<(Vec<u64>, Vec<u64>)> {
    let active = file.ids("GLOB").next().map_or(0, |g| g.ptr("curscene"));
    let scene = file
        .get(active)
        .or_else(|| file.ids("SC").next())
        .context("import has no scene")?;
    let master = scene
        .follow("master_collection")
        .context("import has no master collection")?;
    Ok((
        members(master, "children", "collection"),
        members(master, "gobject", "ob"),
    ))
}

fn members(owner: Record<'_>, list: &str, field: &str) -> Vec<u64> {
    owner
        .list(list)
        .map(|r| r.ptr(field))
        .filter(|&old| old != 0)
        .collect()
}

fn set_text(file: &mut Blend<'_>, old: u64, field: &str, text: &str) -> Result<()> {
    let record = file.get(old).context("missing import record")?;
    let field = record.field(field).context("missing import text field")?;
    let (offset, len) = (field.offset(), field.bytes().len());
    ensure!(
        text.len() < len && !text.contains('\0'),
        "invalid import ID/path"
    );
    let dst = &mut file.data_mut(old)?[offset..offset + len];
    dst.fill(0);
    dst[..text.len()].copy_from_slice(text.as_bytes());
    Ok(())
}

fn safe_images(
    draft: &Draft,
    source: &Path,
    image_file: &mut Blend<'static>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mut external = Vec::new();
    for image in image_file.images().collect::<Vec<_>>() {
        let record = image_file.get(image.old).unwrap();
        let field = if record.field("filepath").is_some() {
            "filepath"
        } else {
            "name"
        };
        if image.packed_bytes(image_file).is_some() || image.path.is_empty() {
            continue;
        }
        // Do not let the engine open a path until it has passed the import
        // policy. Packing a validated file also makes subsequent saves portable.
        set_text(image_file, image.old, field, "")?;
        if image.source != 1 {
            warnings.push(format!(
                "image '{}': external sequence, movie or tiled image data dropped",
                image.name
            ));
            continue;
        }
        let file = Path::new(image.path.strip_prefix("//").unwrap_or(&image.path));
        let absolute = source
            .parent()
            .context("import path has no parent")?
            .join(file);
        let data = resolve_confined(draft, absolute.to_str().context("non-UTF-8 image path")?)
            .and_then(|p| Ok((fs::read(&p)?, p)));
        match data {
            Ok((bytes, path)) => external.push((image.name, path, bytes)),
            Err(error) => warnings.push(format!(
                "image '{}': external image dropped ({error})",
                image.name
            )),
        }
    }
    // File-backed ID types other than images are not shape resources.
    for (code, fields) in [
        ("CF", &["filepath"][..]),
        ("VF", &["filepath", "name"][..]),
        ("VO", &["filepath"][..]),
        ("MC", &["filepath", "name"][..]),
        ("SO", &["filepath", "name"][..]),
    ] {
        let mut clear = Vec::new();
        for v in image_file.ids(code) {
            if let Some(&field) = fields.iter().find(|&&key| v.field(key).is_some()) {
                let path = v.string(field);
                if !path.is_empty() && path != "<builtin>" {
                    clear.push((v.old(), field));
                    warnings.push(format!(
                        "{} '{}': external file reference dropped",
                        v.ty(),
                        v.id_name()
                    ));
                }
            }
        }
        for (old, field) in clear {
            set_text(image_file, old, field, "")?;
        }
    }
    if !external.is_empty() {
        let mut engine = NativeEngine::from_bytes(image_file.as_bytes())?;
        engine.transaction(|e| {
            for (name, path, bytes) in &external {
                let image = e.find(Kind::Image, name)?;
                e.set_image_filepath(image, &path.to_string_lossy())?;
                e.set_image_packed_bytes(image, bytes)?;
            }
            Ok(())
        })?;
        *image_file = Blend::from_raw(engine.document().as_bytes().to_vec())?;
    }
    Ok(())
}

fn fan(corners: &[i32], flip: bool) -> impl Iterator<Item = [u32; 3]> + '_ {
    let count = corners.len();
    (1..count.saturating_sub(1)).map(move |i| {
        let (b, c) = if flip {
            (count - i, count - i - 1)
        } else {
            (i, i + 1)
        };
        [corners[0] as u32, corners[b] as u32, corners[c] as u32]
    })
}

fn mesh_projection(mesh: &ba_blend::mesh::Mesh, matrix: Mat4) -> Result<(Mesh, Value)> {
    let positions = mesh
        .positions
        .iter()
        .map(|&p| matrix.transform_point3(Vec3::from_array(p)).to_array())
        .collect::<Vec<_>>();
    ensure!(
        positions.iter().flatten().all(|p| p.is_finite()),
        "non-finite import geometry"
    );
    let flip = matrix.determinant() < 0.;
    let mut indices = Vec::new();
    let mut faces = mesh
        .face_offsets
        .windows(2)
        .any(|face| face[1].saturating_sub(face[0]) != 3)
        .then(|| Vec::with_capacity(mesh.face_count()));
    let has_uv = mesh.uvs.len() == mesh.corner_verts.len() && !mesh.uvs.is_empty();
    let mut uv = Vec::with_capacity(if has_uv { mesh.uvs.len() } else { 0 });
    for i in 0..mesh.face_count() {
        let corners = mesh.face_verts(i).context("invalid import face range")?;
        ensure!(
            corners.len() >= 3
                && corners
                    .iter()
                    .all(|&v| v >= 0 && (v as usize) < positions.len()),
            "invalid import polygon"
        );
        let start = mesh.face_offsets[i] as usize;
        if has_uv {
            let start = &mesh.uvs[start..start + corners.len()];
            if flip {
                uv.push(start[0]);
                uv.extend(start[1..].iter().rev().copied());
            } else {
                uv.extend_from_slice(start);
            }
        }
        indices.extend(fan(corners, flip));
        if let Some(faces) = &mut faces {
            let mut face: Vec<_> = corners.iter().map(|&v| v as u32).collect();
            if flip {
                face[1..].reverse();
            }
            faces.push(face);
        }
    }
    let mut record = json!({"faces": faces});
    if has_uv {
        record["uv"] = json!(uv);
    }
    Ok((Geometry { positions, indices }.into(), record))
}

fn material_preview(material: &ba_blend::material::Material, name: &str, owner: &str) -> Value {
    let mut record = json!({"name": name, "diffuse_color": [material.r, material.g, material.b, material.a],
        "roughness": material.roughness, "metallic": material.metallic, "use_nodes": false, "shape_import_preview": owner});
    if let Some(bsdf) = material
        .node_tree
        .as_ref()
        .and_then(|tree| tree.principled())
        .and_then(|node| node.principled())
    {
        record["diffuse_color"] = json!(bsdf.base_color);
        record["metallic"] = json!(bsdf.metallic);
        record["roughness"] = json!(bsdf.roughness);
        record["emission_color"] = json!(&bsdf.emission_color[..3]);
        record["emission_strength"] = json!(bsdf.emission_strength);
        record["transmission"] = json!(bsdf.transmission_weight);
    }
    record
}

pub(super) fn import(
    draft: &mut Draft,
    path: &Path,
    p: &Value,
    placement: ImportPlacement,
) -> Result<Value> {
    let source = Blend::from_reader(fs::File::open(path)?, MAX_BLEND_BYTES)?;
    let (top, direct) = roots(&source)?;
    let mut selection = top.clone();
    selection.extend_from_slice(&direct);
    let mut warnings = Vec::new();
    let mut parts = Vec::new();
    if selection.is_empty() {
        return Ok(
            json!({"ok":true, "path":path, "format":"blend", "count":0, "parts":parts, "warnings":warnings}),
        );
    }
    let base = Scene::default().encode_shared_document(&[], &[])?;
    let merged = linker::merge(
        &base,
        &source,
        &path.to_string_lossy(),
        &selection,
        linker::Mode::Append,
    )
    .context("cannot append Blender import dependency closure")?;
    let mut file = Blend::from_raw(merged.bytes)?;
    safe_images(draft, path, &mut file, &mut warnings)?;
    let (archive_top, archive_direct) = merged.roots.split_at(top.len());
    let mut archive_collections = Vec::new();
    let mut stack: Vec<_> = archive_top.iter().rev().copied().collect();
    let mut seen = HashSet::new();
    let mut scene_objects: HashSet<_> = archive_direct.iter().copied().collect();
    let mut membership = HashMap::<u64, Vec<u64>>::new();
    while let Some(old) = stack.pop() {
        if !seen.insert(old) {
            continue;
        }
        let collection = file.get(old).context("missing imported collection")?;
        let children = members(collection, "children", "collection");
        stack.extend(children.iter().rev().copied());
        for object in members(collection, "gobject", "ob") {
            scene_objects.insert(object);
            membership.entry(object).or_default().push(old);
        }
        archive_collections.push((collection, children));
    }
    let prefix = p["prefix"].as_str().unwrap_or_default();
    let replace = p["replace"] == true;
    let studio_state = draft.doc.studio.as_ref();
    let previous = &studio_state["shapeImports"];
    let origin = path.to_string_lossy();
    let former = previous.as_array().into_iter().flatten().find(|g| {
        replace && g["source"].as_str() == Some(origin.as_ref()) && g["prefix"] == prefix
    });
    let existing = studio::index(&studio_state["objects"]);
    let mut object_names: HashSet<_> = existing.keys().map(|s| s.to_string()).collect();
    object_names.extend(
        previous
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| !former.is_some_and(|old| std::ptr::eq(*g, old)))
            .flat_map(|g| g["objects"].as_array().into_iter().flatten())
            .filter_map(|o| o["name"].as_str())
            .map(str::to_owned),
    );
    object_names.extend(draft.doc.meshes.iter().map(|o| o.name.clone()));
    object_names.extend(["Camera".into(), "Light".into()]);
    let old_collections = former
        .into_iter()
        .flat_map(|g| g["collections"].as_array().into_iter().flatten())
        .filter_map(|c| c["name"].as_str())
        .collect::<HashSet<_>>();
    let used_default = previous
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| g["collections"].as_array().into_iter().flatten())
        .any(|c| c["name"] == "Collection");
    let mut used_collections: HashSet<_> = studio_state["collections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["name"].as_str())
        .filter(|&s| !old_collections.contains(s) && (s != "Collection" || used_default))
        .map(str::to_owned)
        .collect();
    let mut collection_names = HashMap::new();
    for (collection, _) in &archive_collections {
        let name = import_name(prefix, collection.id_name(), &mut used_collections, false);
        collection_names.insert(collection.old(), name);
    }
    let collections: Vec<_> = archive_collections.iter().map(|(collection, children)| {
        json!({"name": collection_names[&collection.old()], "old": collection.old(),
            "children": children.iter().filter_map(|old| collection_names.get(old)).collect::<Vec<_>>()})
    }).collect();
    let mut import_ids: HashSet<_> = previous
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str())
        .map(str::to_owned)
        .collect();
    let id = former.and_then(|g| g["id"].as_str()).map_or_else(
        || import_name("", "Import", &mut import_ids, false),
        str::to_owned,
    );
    let mut used_materials: HashSet<_> = studio_state["materials"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| former.is_none() || r["shape_import_preview"] != id)
        .filter_map(|m| m["name"].as_str())
        .map(str::to_owned)
        .collect();
    let mut material_names = HashMap::new();
    let mut materials = Vec::new();
    let mut previews = Vec::new();
    let mut assigned = Vec::new();
    let mut meshes = HashMap::new();
    let material_data: HashMap<_, _> = file.materials().map(|m| (m.old, m)).collect();
    // Include dependency objects even if not directly in a source collection;
    // a parent or armature must not take the name of a projected shape.
    let base_objects: HashSet<_> = base.ids("OB").map(|o| o.old()).collect();
    let mut handed_out = HashSet::new();
    for object in file.objects().filter(|o| !base_objects.contains(&o.old)) {
        let proposed = import_name(prefix, &object.name, &mut HashSet::new(), true);
        let can_replace = replace
            && object.ty == ObjectType::Mesh
            && !handed_out.contains(&proposed)
            && draft.doc.meshes.iter().any(|o| o.name == proposed)
            && (!existing.contains_key(proposed.as_str())
                || existing[proposed.as_str()]["type"] == "MESH");
        let name = import_name(prefix, &object.name, &mut object_names, can_replace);
        handed_out.insert(name.clone());
        let mesh = if object.ty == ObjectType::Mesh && scene_objects.contains(&object.old) {
            let mesh = match meshes.entry(object.data) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(file.mesh(object.data).with_context(|| {
                        format!("missing or invalid source mesh '{}'", object.name)
                    })?)
                }
            };
            if mesh.positions.is_empty() || mesh.face_count() == 0 {
                warnings.push(format!("'{}': loose geometry is saved in Blender but omitted from the shape projection", object.name));
                None
            } else {
                Some(mesh)
            }
        } else {
            None
        };
        assigned.push(json!({"name":name, "old":object.old, "mesh":mesh.is_some()}));
        let Some(mesh) = mesh else { continue };
        let matrix = placement.matrix() * Mat4::from_cols_array_2d(&object.matrix_world);
        let (geometry, mut metadata) = mesh_projection(mesh, matrix)?;
        let slots: Vec<_> = object
            .material_slots
            .iter()
            .map(|slot| {
                let source = material_data.get(&slot.material)?;
                let name = material_names.entry(slot.material).or_insert_with(|| {
                    let name = import_name(prefix, &source.name, &mut used_materials, false);
                    materials.push(material_preview(source, &name, &id));
                    name
                });
                Some(name.clone())
            })
            .collect();
        let material = slots.first().cloned().flatten();
        let names = membership
            .get(&object.old)
            .into_iter()
            .flatten()
            .filter_map(|old| collection_names.get(old))
            .collect::<Vec<_>>();
        metadata["collections"] = json!(names);
        metadata["material"] = json!(material);
        metadata["material_slots"] = json!(slots);
        metadata["face_materials"] = json!(mesh.material_indices);
        metadata["hide_viewport"] = json!(object.hide_viewport);
        metadata["hide_render"] = json!(object.hide_render);
        metadata["shape_import"] = json!({"id":id,"old":object.old,"geometry":geometry.hash()});
        parts.push(json!({"name":name,"vertices":geometry.positions.len(),"triangles":geometry.indices.len(),"record":metadata}));
        previews.push(Object {
            name,
            geometry,
            transform: Transform::default(),
            material,
        });
    }
    let compressed = file.into_bytes(Compression::Zstd)?;
    let archive = blake3::hash(&compressed).to_hex().to_string();
    let payloads = Arc::make_mut(&mut draft.doc.bulk)
        .fields_mut()
        .entry(PAYLOADS.to_owned())
        .or_insert_with(|| json!({}));
    let payloads = payloads
        .as_object_mut()
        .context("invalid import archive table")?;
    payloads
        .entry(archive.clone())
        .or_insert_with(|| json!(STANDARD.encode(&compressed)));
    for item in previews {
        if let Some(existing) = draft.doc.meshes.iter_mut().find(|o| o.name == item.name) {
            *existing = item;
        } else {
            draft.doc.meshes.push(item);
        }
    }
    if let Some(name) = parts.last().and_then(|part| part["name"].as_str()) {
        draft.doc.active = Some(name.to_owned());
    }
    for warning in &warnings {
        draft.doc.warn(warning.clone());
    }
    draft.dirty = true;
    Ok(
        json!({"ok":true,"path":path,"format":"blend","count":parts.len(),"parts":parts,"warnings":warnings,
        "metadata":{"id":id,"archive":archive,"source":origin,"prefix":prefix,
            "objects":assigned,"collections":collections,"roots":archive_top,
            "direct":archive_direct,"scale":placement.scale,"at":placement.at},"materials":materials}),
    )
}

pub(crate) fn is_rich(doc: &Document) -> bool {
    doc.studio["shapeImports"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
}

fn payload<'a>(doc: &'a Document, id: &str) -> Result<&'a str> {
    doc.bulk
        .fields()
        .get(PAYLOADS)
        .and_then(|p| p[id].as_str())
        .context("missing Blender import archive")
}

fn address(value: &Value) -> Result<u64> {
    value.as_u64().context("invalid shape import address")
}

fn find_handle(engine: &NativeEngine, kind: Kind, old: u64) -> Result<Handle> {
    let name = engine
        .document()
        .get(old)
        .context("missing appended ID")?
        .id_name();
    Ok(engine.find(kind, name)?)
}

fn update_geometry(
    engine: &mut NativeEngine,
    handle: Handle,
    object: &Object,
    record: &Value,
    preview_basis: Mat4,
) -> Result<()> {
    let old = <[u8; 32] as serde::Deserialize>::deserialize(&record["shape_import"]["geometry"])?;
    if object.geometry.hash() == old {
        return Ok(());
    }
    ensure!(
        preview_basis.determinant().is_normal(),
        "cannot edit imported mesh '{}' with singular source transform",
        object.name
    );
    let inverse = preview_basis.inverse();
    let mut mesh = engine
        .ptr(handle, "data")?
        .context("missing appended mesh data")?;
    if engine.value(mesh)?.int("id.us") > 1 {
        mesh = engine.copy_id(mesh)?;
        engine.set_ptr(handle, "data", Some(mesh))?;
    }
    let source = engine.mesh_read(mesh)?;
    let flip = preview_basis.determinant() < 0.;
    let same_topology = (0..source.face_count())
        .filter_map(|i| source.face_verts(i))
        .flat_map(|corners| fan(corners, flip))
        .eq(object.geometry.indices.iter().copied());
    if !same_topology {
        let retained = [
            (!source.uv_maps.is_empty(), "UV maps"),
            (!source.colors.is_empty(), "color attributes"),
            (
                source.custom_normals.is_some()
                    || source.sharp_edge.contains(&true)
                    || source.sharp_face.contains(&true),
                "authored normals",
            ),
            (!source.weights.is_empty(), "vertex weights"),
            (engine.value(mesh)?.ptr("key") != 0, "shape keys"),
            (
                source.material_indices.iter().any(|&i| i != 0),
                "per-face material assignments",
            ),
            (
                !engine.mesh_generic_attributes(mesh)?.is_empty(),
                "mesh attributes",
            ),
        ];
        let incompatible: Vec<_> = retained
            .into_iter()
            .filter_map(|(present, name)| present.then_some(name))
            .collect();
        ensure!(
            incompatible.is_empty(),
            "topology edit of '{}' would discard imported {}; replace the part explicitly to remove them",
            object.name,
            incompatible.join(", ")
        );
    }
    let mut update = ba_core::dom::mesh::MeshGeometry {
        positions: object
            .geometry
            .positions
            .iter()
            .map(|&p| inverse.transform_point3(p.into()).to_array())
            .collect(),
        edges: source.edges.into_vec(),
        face_offsets: source.face_offsets.into_vec(),
        corner_verts: source.corner_verts.into_vec(),
        uvs: source.uvs.to_vec(),
        material_indices: source.material_indices.into_vec(),
        sharp_face: source.sharp_face.into_vec(),
        sharp_edge: source.sharp_edge.into_vec(),
    };
    if !same_topology {
        update.edges.clear();
        update.face_offsets.clear();
        update.face_offsets.push(0);
        update.corner_verts.clear();
        update.material_indices.clear();
        update.sharp_face.clear();
        update.sharp_edge.clear();
        for &[a, mut b, mut c] in &object.geometry.indices {
            if flip {
                std::mem::swap(&mut b, &mut c);
            }
            for vertex in [a, b, c] {
                update.corner_verts.push(i32::try_from(vertex)?);
            }
            update
                .face_offsets
                .push(i32::try_from(update.corner_verts.len())?);
        }
    }
    Ok(engine.mesh_replace(mesh, &update)?)
}

pub(crate) fn restore(mut file: Blend<'static>, doc: &Document) -> Result<Blend<'static>> {
    let mut live = HashMap::new();
    for record in doc.studio["objects"].as_array().into_iter().flatten() {
        let source = &record["shape_import"];
        if let (Some(group), Some(old), Some(name)) = (
            source["id"].as_str(),
            source["old"].as_u64(),
            record["name"].as_str(),
        ) {
            live.insert((group, old), (name, record));
        }
    }
    let live_objects: HashMap<_, _> = doc.meshes.iter().map(|o| (o.name.as_str(), o)).collect();
    let mut reserved: HashSet<_> = file.ids("OB").map(|o| o.id_name().to_owned()).collect();
    reserved.extend(live_objects.keys().map(|&name| name.to_owned()));
    for group in doc.studio["shapeImports"].as_array().into_iter().flatten() {
        let id = group["id"].as_str().context("missing import group ID")?;
        let object_defs = group["objects"]
            .as_array()
            .context("missing import objects")?;
        if object_defs.iter().any(|o| o["mesh"] == true)
            && !object_defs.iter().any(|o| {
                o["old"]
                    .as_u64()
                    .is_some_and(|old| live.contains_key(&(id, old)))
            })
        {
            continue;
        }
        let key = group["archive"]
            .as_str()
            .context("missing import archive ID")?;
        let bytes = STANDARD.decode(payload(doc, key)?)?;
        let source = Blend::from_reader(bytes.as_slice(), MAX_BLEND_BYTES)?;
        let collection_defs = group["collections"]
            .as_array()
            .context("missing import collections")?;
        let ids = collection_defs
            .iter()
            .chain(object_defs)
            .map(|v| address(&v["old"]))
            .collect::<Result<Vec<_>>>()?;
        let linked = linker::merge(&file, &source, key, &ids, linker::Mode::Append)
            .with_context(|| format!("restore Blender import '{id}'"))?;
        let addresses: HashMap<_, _> = ids.into_iter().zip(linked.roots).collect();
        let mut merged = Blend::from_raw(linked.bytes)?;
        let mut used_collections: HashSet<_> =
            file.ids("GR").map(|c| c.id_name().to_owned()).collect();
        for r in collection_defs {
            let old = address(&r["old"])?;
            let name = import_name(
                "",
                r["name"].as_str().context("missing collection name")?,
                &mut used_collections,
                false,
            );
            set_text(
                &mut merged,
                addresses[&old],
                "id.name",
                &format!("GR{name}"),
            )?;
        }
        let mut removed = HashSet::new();
        for r in object_defs {
            let old = address(&r["old"])?;
            let name = match live.get(&(id, old)) {
                Some(&(name, _)) => name.to_owned(),
                None => {
                    if r["mesh"] == true {
                        removed.insert(old);
                    }
                    import_name(
                        "",
                        r["name"].as_str().context("missing imported object name")?,
                        &mut reserved,
                        false,
                    )
                }
            };
            set_text(
                &mut merged,
                addresses[&old],
                "id.name",
                &format!("OB{name}"),
            )?;
        }
        let world: HashMap<_, _> = source
            .objects()
            .map(|o| (o.old, Mat4::from_cols_array_2d(&o.matrix_world)))
            .collect();
        let placement = ImportPlacement {
            scale: serde::Deserialize::deserialize(&group["scale"])?,
            at: serde::Deserialize::deserialize(&group["at"])?,
        };
        let mut engine = NativeEngine::from_bytes(merged.as_bytes())?;
        let master = engine
            .ptr(engine.active_scene()?, "master_collection")?
            .context("missing target master collection")?;
        let mut handles = HashMap::new();
        // Perform address lookup after all renames, before any ID can be deleted.
        for (&old, &new) in &addresses {
            let kind = if source.get(old).is_some_and(|v| v.ty() == "Collection") {
                Kind::Collection
            } else {
                Kind::Object
            };
            handles.insert(old, find_handle(&engine, kind, new)?);
        }
        let top = group["roots"]
            .as_array()
            .into_iter()
            .flatten()
            .map(address)
            .collect::<Result<Vec<_>>>()?;
        let direct = group["direct"]
            .as_array()
            .into_iter()
            .flatten()
            .map(address)
            .collect::<Result<Vec<_>>>()?;
        let placement_name = (placement.matrix() != Mat4::IDENTITY)
            .then(|| import_name("", &format!("{id} Placement"), &mut reserved, false));
        engine.transaction(|e| {
            for &old in &removed {
                e.remove_object_unlinking(handles[&old])?;
            }
            for old in top {
                e.link_child(master, handles[&old])?;
            }
            for old in direct.into_iter().filter(|old| !removed.contains(old)) {
                e.link_object(master, handles[&old])?;
            }
            // Place the dependency closure once above its existing roots.
            // Setting Object.loc or baking vertices would break action keys,
            // bone parents, inverse binds and shared mesh data.
            if let Some(name) = placement_name {
                let container = e.create_object(&name, None)?;
                e.set_json(container, "location", json!(placement.at))?;
                e.set_json(
                    container,
                    "scale",
                    json!(Vec3::splat(placement.scale).to_array()),
                )?;
                for r in object_defs {
                    let old = r["old"].as_u64().unwrap();
                    let handle = handles[&old];
                    if !removed.contains(&old) && e.ptr(handle, "parent")?.is_none() {
                        e.set_ptr(handle, "parent", Some(container))?;
                        e.set_json(
                            handle,
                            "matrix_parent_inverse",
                            json!(Mat4::IDENTITY.to_cols_array()),
                        )?;
                    }
                }
            }
            Ok(())
        })?;
        let placement = placement.matrix();
        for r in object_defs {
            let old = address(&r["old"])?;
            if let Some(&(name, record)) = live.get(&(id, old))
                && let Some(&object) = live_objects.get(name)
            {
                let basis = placement * *world.get(&old).context("missing source world matrix")?;
                let handle = handles[&old];
                update_geometry(&mut engine, handle, object, record, basis)?;
                let transform = object.transform.matrix();
                if transform != Mat4::IDENTITY {
                    engine.set_json(
                        handle,
                        "matrix_world",
                        json!((transform * basis).to_cols_array()),
                    )?;
                }
                if object.material.as_deref()
                    != record["material_slots"].get(0).and_then(Value::as_str)
                {
                    let material = object
                        .material
                        .as_deref()
                        .map(|name| engine.find(Kind::Material, name))
                        .transpose()?;
                    if !engine.material_slots(handle)?.is_empty() {
                        engine.set_material_slot_link(handle, 0, "OBJECT")?;
                        engine.set_material_slot(handle, 0, material)?;
                    } else if let Some(material) = material {
                        engine.append_material(handle, material)?;
                    }
                }
                for key in ["hide_viewport", "hide_render"] {
                    if let Some(flag) = record[key].as_bool()
                        && engine.get_json(handle, key)? != flag
                    {
                        engine.set_json(handle, key, json!(flag))?;
                    }
                }
            }
        }
        file = Blend::from_raw(engine.document().as_bytes().to_vec())?;
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_blend::writer::{Geometry as BlendGeometry, MeshObject, Shader};

    #[test]
    fn parity_session_import_reflection_preserves_uv_corner_correspondence() -> Result<()> {
        let mesh = ba_blend::mesh::Mesh {
            positions: vec![[0., 0., 0.], [2., 0., 0.], [2., 1., 0.], [0., 1., 0.]].into(),
            corner_verts: vec![0, 1, 2, 3].into(),
            face_offsets: vec![0, 4].into(),
            uvs: Arc::new(vec![[0.1, 0.1], [0.6, 0.1], [0.6, 0.7], [0.1, 0.7]]),
            ..Default::default()
        };
        let placement = ImportPlacement {
            scale: -2.,
            at: [3., 4., 1.],
        };
        let (result, metadata) = mesh_projection(&mesh, placement.matrix())?;
        assert_eq!(result.positions[2], [-1., 2., 1.]);
        assert_eq!(metadata["faces"], json!([[0, 3, 2, 1]]));
        assert_eq!(result.indices, [[0, 3, 2], [0, 2, 1]]);
        assert_eq!(
            metadata["uv"],
            json!([mesh.uvs[0], mesh.uvs[3], mesh.uvs[2], mesh.uvs[1]])
        );
        Ok(())
    }

    #[test]
    fn parity_session_import_checkpoint_preserves_shared_png_and_membership() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let uv = vec![
            [0.1, 0.1],
            [0.7, 0.1],
            [0.7, 0.8],
            [0.1, 0.8],
            [0.25, 0.3],
            [0.5, 0.5],
            [0.8, 0.8],
        ];
        let scene = Scene {
            materials: ["Paint", "Ink"]
                .map(|name| Shader {
                    name: name.to_owned(),
                    ..Default::default()
                })
                .to_vec(),
            meshes: vec![MeshObject {
                name: "Surface".into(),
                geometry: BlendGeometry {
                    positions: vec![
                        [0., 0., 0.],
                        [2., 0., 0.],
                        [2., 1., 0.],
                        [0., 1., 0.],
                        [2., 2., 1.],
                    ],
                    face_offsets: vec![0, 4, 7],
                    corner_verts: vec![0, 1, 2, 3, 3, 2, 4],
                    material_indices: vec![0, 1],
                    uvs: uv.clone(),
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        let data = scene.encode(Compression::Raw)?;
        let mut engine = NativeEngine::from_bytes(&data)?;
        let master = engine
            .ptr(engine.active_scene()?, "master_collection")?
            .unwrap();
        let obj = engine.find(Kind::Object, "Surface")?;
        for name in ["Camera", "Light"] {
            let device = engine.find(Kind::Object, name)?;
            engine.remove_object_unlinking(device)?;
        }
        let outer = engine.create(Kind::Collection, "Outer")?;
        let inner = engine.create(Kind::Collection, "Inner")?;
        engine.link_child(master, outer)?;
        engine.link_child(outer, inner)?;
        engine.link_object(outer, obj)?;
        engine.link_object(inner, obj)?;
        engine.unlink_object(master, obj)?;
        let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMwSDjwHwAEZAJQVm34EgAAAABJRU5ErkJggg==")?;
        let img = engine.create(Kind::Image, "SharedPNG")?;
        engine.set_image_filepath(img, "//test.png")?;
        engine.set_image_packed_bytes(img, &png)?;
        engine.set_json(img, "colorspace_settings.name", json!("sRGB"))?;
        for name in ["Paint", "Ink"] {
            let mat = engine.find(Kind::Material, name)?;
            let tree = engine.node_tree(mat)?.unwrap();
            let bsdf = engine
                .nodes(tree)?
                .into_iter()
                .find(|&h| {
                    engine
                        .value(h)
                        .is_ok_and(|v| v.string("idname") == "ShaderNodeBsdfPrincipled")
                })
                .context("missing source BSDF")?;
            let input = engine.find_socket(bsdf, "Base Color")?;
            let tex = engine.create_node(tree, "ShaderNodeTexImage", "Shared Texture")?;
            engine.set_node_storage(tex, "NodeTexImage", &[])?;
            engine.set_ptr(tex, "image", Some(img))?;
            let output = engine.create_output_socket(tex, "NodeSocketColor", "Color", "Color")?;
            engine.create_link(tree, tex, output, bsdf, input)?;
        }
        fs::write(root.join("source.blend"), engine.document().as_bytes())?;
        crate::execute(
            root,
            "script.run",
            &json!({"root":root, "code":r#"
            ba.shape.doc.import("source.blend");
        "#}),
        )?;
        // Reopen the authoring head before saving; no dependency is reread.
        fs::remove_file(root.join("source.blend"))?;
        crate::execute(
            root,
            "script.run",
            &json!({"root":root, "code":r#"
            ba.session.save({path:"result.blend"});
            ba.export.glb({path:"result.glb"});
        "#}),
        )?;
        let glb = fs::read(root.join("result.glb"))?;
        let json_len = u32::from_le_bytes(glb[12..16].try_into()?) as usize;
        let gltf: Value = serde_json::from_slice(&glb[20..20 + json_len])?;
        assert_eq!(gltf["images"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            gltf["meshes"][0]["primitives"].as_array().map(Vec::len),
            Some(2)
        );
        let file = Blend::from_reader(fs::File::open(root.join("result.blend"))?, MAX_BLEND_BYTES)?;
        let obj = file
            .objects()
            .find(|o| o.name == "Surface")
            .context("imported object")?;
        let outer = file
            .ids("GR")
            .find(|c| c.id_name() == "Outer")
            .context("outer collection")?;
        let inner = file
            .ids("GR")
            .find(|c| c.id_name() == "Inner")
            .context("inner collection")?;
        assert_eq!(members(outer, "children", "collection"), [inner.old()]);
        assert_eq!(members(outer, "gobject", "ob"), [obj.old]);
        assert_eq!(members(inner, "gobject", "ob"), [obj.old]);
        assert_eq!(
            obj.material_slots
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["Paint", "Ink"]
        );
        let mesh = file.mesh(obj.data)?;
        assert_eq!(mesh.material_indices, [0, 1]);
        assert_eq!(mesh.uvs.as_slice(), uv);
        let images = file.images().collect::<Vec<_>>();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].packed_bytes(&file), Some(png.as_slice()));
        for m in file
            .materials()
            .filter(|m| matches!(m.name.as_str(), "Paint" | "Ink"))
        {
            let t = m.node_tree.context("missing saved shader graph")?;
            let texture = t
                .nodes
                .iter()
                .find(|n| n.idname == "ShaderNodeTexImage")
                .context("missing image node")?;
            assert_eq!(
                texture.image().context("missing image binding")?.image_old,
                images[0].old
            );
            let bsdf = t.principled().context("missing saved principled node")?;
            assert!(
                t.links
                    .iter()
                    .any(|l| l.from_node == texture.old && l.to_node == bsdf.old)
            );
        }
        Ok(())
    }
}
