use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, edit::CacheOp};
use ba_blend::Blend;
use std::collections::{HashMap, HashSet};

pub(super) mod grease_pencil;
pub use grease_pencil::GpSelectionEdit;
pub(super) mod apidata;
mod unlink;
mod relationships;
mod library_relationships;
mod skin_armature;
pub use relationships::SingleUserOptions;
pub(super) mod view_layers;

use view_layers::{add_base, add_bases_to_views, create_lc_tree};
pub(super) use unlink::clear_pointers;


fn has_field(e: &Edit<'_>, ty: &str, path: &str) -> bool {
    let dna = e.file.dna();
    let Some(mut sdna) = dna.find(ty) else {
        return false;
    };
    let mut parts = path.split('.').peekable();
    while let Some(name) = parts.next() {
        let Some(field) = dna.field(sdna, name) else {
            return false;
        };
        if parts.peek().is_none() {
            return true;
        }
        if field.pointer {
            return false;
        }
        let Some(next) = dna.find(dna.type_name(field.ty)) else {
            return false;
        };
        sdna = next;
    }
    false
}

fn init_image_stereo_format(edit: &mut Edit<'_>, image: Key) -> Result<()> {
    let format = edit.add(image.old, "Stereo3dFormat", 1)?;
    // Blender's image-save path dereferences this per-image default.
    edit.ptr(image, "stereo3d_format", format.old)
}

pub(super) fn repair_image_stereo_formats(file: &mut Blend<'static>) -> Result<bool> {
    if file.dna().find("Stereo3dFormat").is_none() {
        return Ok(false);
    }
    let mut missing = file.ids("IM").filter(|image| {
        image.ty() == "Image" && image.ptr("stereo3d_format") == 0
    }).peekable();
    if missing.peek().is_none() {
        return Ok(false);
    }
    let mut edit = Edit::new(file);
    for image in missing {
        init_image_stereo_format(&mut edit, Key::id(image.old()))?;
    }
    file.apply_delta_in_place(edit.finish_meta()?.delta)?;
    Ok(true)
}

fn int_if(e: &mut Edit<'_>, key: Key, ty: &str, field: &str, value: i64) -> Result<()> {
    if has_field(e, ty, field) {
        e.int(key, field, value)?;
    }
    Ok(())
}

fn floats_if(e: &mut Edit<'_>, key: Key, ty: &str, field: &str, values: &[f32]) -> Result<()> {
    if has_field(e, ty, field) {
        e.floats(key, field, values)?;
    }
    Ok(())
}

fn ptr_if(e: &mut Edit<'_>, key: Key, ty: &str, field: &str, value: u64) -> Result<()> {
    if has_field(e, ty, field) {
        e.ptr(key, field, value)?;
    }
    Ok(())
}

fn fail(message: impl Into<String>) -> ShimError {
    ShimError::invalid(message.into())
}

fn collection_target(engine: &NativeEngine, handle: Handle) -> Result<Handle> {
    let ty = {
        let value = engine.value(handle)?;
        value.ty()
    };
    match ty {
        "Collection" => Ok(handle),
        "Scene" => engine
            .ptr(handle, "master_collection")?
            .ok_or_else(|| ShimError::missing("scene has no master collection")),
        other => Err(fail(format!("expected Collection or Scene, got {other}"))),
    }
}

fn object_target(engine: &NativeEngine, handle: Handle) -> Result<u64> {
    let value = engine.value(handle)?;
    if value.ty() != "Object" {
        return Err(fail(format!("expected Object, got {}", value.ty())));
    }
    Ok(handle.old())
}

#[derive(Clone)]
struct SceneInfo {
    scene: Key,
    master: Option<Key>,
    view_layers: Vec<Key>,
}

#[derive(Default)]
struct DuplicateLinks {
    scenes: Option<Vec<SceneInfo>>,
    included: HashMap<(Key, Key), bool>,
    collections: HashMap<Key, std::sync::Arc<super::CollectionData>>,
    bases: HashMap<Key, std::sync::Arc<super::ViewData>>,
}

fn scene_infos(e: &Edit<'_>) -> Result<Vec<SceneInfo>> {
    let mut out = Vec::new();
    for value in e.file.ids("SC") {
        out.push(scene_info(value));
    }
    Ok(out)
}

fn scene_info(value: ba_blend::Value<'_>) -> SceneInfo {
    let scene = Key::id(value.old());
    let master_old = value.ptr("master_collection");
    SceneInfo {
        scene,
        master: (master_old != 0).then(|| Key::data(scene.owner, master_old)),
        view_layers: value.list("view_layers").map(|layer| Key::data(scene.owner, layer.old())).collect(),
    }
}

fn scene_view_layers(e: &Edit<'_>, scene: Key) -> Result<Vec<Key>> {
    let value = e.value(scene)?;
    let mut out = Vec::new();
    for layer in value.list("view_layers") {
        out.push(Key::data(scene.owner, layer.old()));
    }
    Ok(out)
}

fn all_collection_keys(e: &Edit<'_>) -> Result<Vec<Key>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for value in e.file.ids("GR") {
        let key = Key::id(value.old());
        if seen.insert(key) {
            out.push(key);
        }
    }
    for value in e.file.ids("SC") {
        let master = value.ptr("master_collection");
        if master != 0 {
            let key = Key::data(value.old(), master);
            if seen.insert(key) {
                out.push(key);
            }
        }
    }
    Ok(out)
}

fn collection_child_links(e: &Edit<'_>, parent: Key, child: u64) -> Result<Vec<Key>> {
    let data = e.collection_data(parent)?;
    let mut out = Vec::new();
    for &(link, target) in &data.children {
        if target == child {
            out.push(Key::data(parent.owner, link));
        }
    }
    Ok(out)
}

fn object_collection_records<'a>(file: &'a ba_blend::Blend<'_>, object: u64, refs: impl Iterator<Item = ba_blend::codec::PointerBlock> + 'a) -> impl Iterator<Item = (Key, Key)> + 'a {
    let sdna = file.dna().find("CollectionObject");
    refs.filter_map(move |hit| {
        if hit.meta.code != *b"DATA" || Some(hit.meta.sdna) != sdna { return None; }
        let owner = file.get(hit.owner)?;
        let collection = match file.id_block_meta(hit.owner)?.code {
            code if code == *b"GR\0\0" => Key::id(hit.owner),
            code if code == *b"SC\0\0" => Key::data(hit.owner, owner.ptr("master_collection")),
            _ => return None,
        };
        let link = owner.local_get(hit.meta.old)?;
        (link.ptr("ob") == object).then_some((collection, Key::data(hit.owner, hit.meta.old)))
    })
}

fn collection_object_links(e: &Edit<'_>, collection: Key, object: u64) -> Result<Vec<Key>> {
    let data = e.collection_data(collection)?;
    Ok(data
        .object_links(object)
        .iter()
        .map(|&link| Key::data(collection.owner, link))
        .collect())
}

#[derive(Clone)]
struct LcInfo {
    key: Key,
    collection: u64,
    children: Vec<LcInfo>,
}

fn lc_tree_from_list(
    e: &Edit<'_>,
    owner: Key,
    list: &str,
    seen: &mut HashSet<Key>,
) -> Result<Vec<LcInfo>> {
    let value = e.value(owner)?;
    let mut out = Vec::new();
    for item in value.list(list) {
        let key = Key::data(owner.owner, item.old());
        let collection = item.ptr("collection");
        let mut children = Vec::new();
        if seen.insert(key) {
            children = lc_tree_from_list(e, key, "layer_collections", seen)?;
        }
        out.push(LcInfo {
            key,
            collection,
            children,
        });
    }
    Ok(out)
}

fn find_lc_keys(nodes: &[LcInfo], collection: u64, out: &mut Vec<Key>) {
    for node in nodes {
        if node.collection == collection {
            out.push(node.key);
        }
        find_lc_keys(&node.children, collection, out);
    }
}

fn collect_lc_removals(nodes: &[LcInfo], target: u64, parent: Key, out: &mut Vec<(Key, LcInfo)>) {
    for node in nodes {
        if node.collection == target {
            out.push((parent, node.clone()));
        } else {
            collect_lc_removals(&node.children, target, node.key, out);
        }
    }
}

fn collect_child_lc_removals(
    nodes: &[LcInfo],
    parent_collection: u64,
    child_collection: u64,
    out: &mut Vec<(Key, LcInfo)>,
) {
    for node in nodes {
        if node.collection == parent_collection {
            for child in &node.children {
                if child.collection == child_collection {
                    out.push((node.key, child.clone()));
                }
            }
        }
        collect_child_lc_removals(&node.children, parent_collection, child_collection, out);
    }
}

fn collect_lc_keys(node: &LcInfo, out: &mut HashSet<Key>) {
    out.insert(node.key);
    for child in &node.children {
        collect_lc_keys(child, out);
    }
}

fn delete_lc_node(e: &mut Edit<'_>, node: &LcInfo) -> Result<()> {
    for child in &node.children {
        e.unlink(node.key, "layer_collections", child.key)?;
        delete_lc_node(e, child)?;
    }
    e.delete(node.key)?;
    Ok(())
}

fn remove_lc_removals(
    e: &mut Edit<'_>,
    removals: &[(Key, LcInfo)],
    removed_keys: &mut HashSet<Key>,
) -> Result<()> {
    for (parent, node) in removals {
        e.unlink(*parent, "layer_collections", node.key)?;
        collect_lc_keys(node, removed_keys);
        delete_lc_node(e, node)?;
    }
    Ok(())
}

fn clear_removed_active_collections(
    e: &mut Edit<'_>,
    scenes: &[SceneInfo],
    removed_keys: &HashSet<Key>,
) -> Result<()> {
    for scene in scenes {
        for view_layer in &scene.view_layers {
            let vl = e.value(*view_layer)?;
            let active = vl.ptr("active_collection");
            if active != 0 && removed_keys.contains(&Key::data(view_layer.owner, active)) {
                let root = vl.list("layer_collections").next().map_or(0, |lc| lc.old());
                let fallback = if root != 0 && !removed_keys.contains(&Key::data(view_layer.owner, root)) {
                    root
                } else {
                    0
                };
                e.ptr(*view_layer, "active_collection", fallback)?;
            }
        }
    }
    Ok(())
}

fn scene_collections(
    e: &Edit<'_>,
    master: Key,
    removed_collections: &HashSet<u64>,
) -> Result<HashSet<u64>> {
    let mut collections = HashSet::new();
    let mut stack = vec![master];
    let mut seen = HashSet::new();
    while let Some(key) = stack.pop() {
        if !seen.insert(key) || removed_collections.contains(&key.old) {
            continue;
        }
        let Ok(value) = e.value(key) else {
            continue;
        };
        if value.ty() != "Collection" {
            continue;
        }
        collections.insert(key.old);
        for link in value.list("children") {
            let child = link.ptr("collection");
            if child != 0 && !removed_collections.contains(&child) {
                stack.push(Key::id(child));
            }
        }
    }
    Ok(collections)
}

fn scene_reachable(
    e: &Edit<'_>,
    master: Key,
    skip_links: &HashSet<Key>,
    removed_collections: &HashSet<u64>,
) -> Result<(HashSet<u64>, HashSet<u64>)> {
    let mut collections = HashSet::new();
    let mut objects = HashSet::new();
    let mut stack = vec![master];
    let mut seen = HashSet::new();
    while let Some(key) = stack.pop() {
        if !seen.insert(key) || removed_collections.contains(&key.old) {
            continue;
        }
        let Ok(value) = e.value(key) else {
            continue;
        };
        if value.ty() != "Collection" {
            continue;
        }
        collections.insert(key.old);
        let data = e.collection_data(key)?;
        for &(link, object) in &data.links {
            let link_key = Key::data(key.owner, link);
            if skip_links.contains(&link_key) {
                continue;
            }
            if object != 0 {
                objects.insert(object);
            }
        }
        for &(link, child) in &data.children {
            let link_key = Key::data(key.owner, link);
            if skip_links.contains(&link_key) {
                continue;
            }
            if child != 0 && !removed_collections.contains(&child) {
                stack.push(Key::id(child));
            }
        }
    }
    Ok((collections, objects))
}

fn collection_reaches(e: &Edit<'_>, start: Key, target: u64) -> Result<bool> {
    let mut stack = vec![start];
    let mut seen = HashSet::new();
    while let Some(key) = stack.pop() {
        if !seen.insert(key) {
            continue;
        }
        if key.old == target {
            return Ok(true);
        }
        let Ok(value) = e.value(key) else {
            continue;
        };
        for link in value.list("children") {
            let child = link.ptr("collection");
            if child != 0 {
                stack.push(Key::id(child));
            }
        }
    }
    Ok(false)
}

#[derive(Clone)]
struct CollInfo {
    old: u64,
    objects: Vec<u64>,
    children: Vec<CollInfo>,
}

fn collect_coll_info(e: &Edit<'_>, key: Key, path: &mut Vec<Key>) -> Result<CollInfo> {
    if path.len() >= 64 {
        return Err(fail("collection nesting limit exceeded"));
    }
    let value = e.value(key)?;
    let mut objects = Vec::new();
    for link in value.list("gobject") {
        let object = link.ptr("ob");
        if object != 0 {
            objects.push(object);
        }
    }
    path.push(key);
    let mut children = Vec::new();
    for link in value.list("children") {
        let child = link.ptr("collection");
        if child == 0 {
            continue;
        }
        let child_key = Key::id(child);
        if path.contains(&child_key) {
            continue;
        }
        children.push(collect_coll_info(e, child_key, path)?);
    }
    path.pop();
    Ok(CollInfo {
        old: key.old,
        objects,
        children,
    })
}

fn coll_info_objects(info: &CollInfo, out: &mut HashSet<u64>) {
    for &object in &info.objects {
        out.insert(object);
    }
    for child in &info.children {
        coll_info_objects(child, out);
    }
}


fn add_collection_object(e: &mut Edit<'_>, collection: Key, object: u64) -> Result<()> {
    let link = e.add(collection.owner, "CollectionObject", 1)?;
    e.ptr(link, "ob", object)?;
    int_if(e, link, "CollectionObject", "sort_index", -1)?;
    int_if(e, link, "CollectionObject", "parented_sort_index", -1)?;
    e.push(collection, "gobject", link)?;
    e.note_collection_link_added(collection, link.old(), object);
    Ok(())
}

fn remove_bases_from_scene(
    e: &mut Edit<'_>,
    scene: &SceneInfo,
    objects: &HashSet<u64>,
) -> Result<Vec<Key>> {
    let mut removed = Vec::new();
    let mut removed_olds = HashSet::new();
    for &view_layer in &scene.view_layers {
        let view = e.view_data(view_layer)?;
        let mut bases = Vec::new();
        for &object in objects {
            for &base_old in view.bases_for(object) {
                bases.push((base_old, object));
            }
        }
        bases.sort_unstable();
        bases.dedup();
        let active = e.value(view_layer)?.ptr("basact");
        let mut clear_active = false;
        for (base_old, object) in bases {
            let base_key = Key::data(view_layer.owner, base_old);
            if active == base_old {
                clear_active = true;
            }
            e.unlink(view_layer, "object_bases", base_key)?;
            e.delete(base_key)?;
            e.note_view_base_removed(view_layer, base_old, object);
            removed.push(base_key);
            removed_olds.insert(base_old);
        }
        if clear_active {
            e.ptr(view_layer, "basact", 0)?;
        }
    }
    let scene_basact = e.value(scene.scene)?.ptr("basact");
    if !removed_olds.is_empty() && removed_olds.contains(&scene_basact) {
        e.ptr(scene.scene, "basact", 0)?;
    }
    Ok(removed)
}

#[allow(clippy::too_many_arguments)]
fn scan_pointer_struct(
    dna: &ba_blend::Dna,
    endian: ba_blend::Endian,
    pointer_size: usize,
    bytes: &[u8],
    sdna: usize,
    struct_name: &str,
    target: u64,
    depth: usize,
) -> Option<String> {
    if depth > 24 {
        return None;
    }
    let structure = dna.structure(sdna)?;
    let in_id = structure.name == "ID";
    for field in &structure.fields {
        let full_name = dna.member_name(field.name);
        if field.pointer {
            if in_id && matches!(full_name, "*next" | "*prev") {
                continue;
            }
            for index in 0..field.count {
                let at = field.offset.checked_add(index.checked_mul(pointer_size)?)?;
                let raw = bytes.get(at..at + pointer_size)?;
                let pointer = match pointer_size {
                    4 => endian.u32(raw.try_into().ok()?) as u64,
                    _ => endian.u64(raw.try_into().ok()?),
                };
                if pointer == target {
                    return Some(format!("{struct_name}.{full_name}"));
                }
            }
        } else {
            let type_name = dna.type_name(field.ty);
            if let Some(child) = dna.find(type_name) {
                let child_size = dna.structure(child)?.size;
                if child_size == 0 {
                    continue;
                }
                for index in 0..field.count {
                    let at = field.offset.checked_add(index.checked_mul(child_size)?)?;
                    let Some(slice) = bytes.get(at..at + child_size) else {
                        continue;
                    };
                    if let Some(found) = scan_pointer_struct(
                        dna,
                        endian,
                        pointer_size,
                        slice,
                        child,
                        type_name,
                        target,
                        depth + 1,
                    ) {
                        return Some(format!("{struct_name}.{full_name}->{found}"));
                    }
                }
            }
        }
    }
    None
}

// View3D camera and lock targets are weak UI references, including the
// separate View3D record used by Local View.
fn clear_view3d_object_links(e: &mut Edit<'_>, target: u64, refs: impl Iterator<Item = ba_blend::codec::PointerBlock>) -> Result<()> {
    let Some(view3d) = e.file.dna().find("View3D") else {
        return Ok(());
    };
    for reference in refs {
        let block = reference.meta;
        if block.sdna != view3d || block.code != *b"DATA" {
            continue;
        }
        let key = Key::data(reference.owner, block.old);
        let view = e.value(key)?;
        let camera = view.ptr("camera") == target;
        let center = view.ptr("ob_center") == target;
        let center_bone = center && view.field("ob_center_bone").is_some();
        if camera {
            e.ptr(key, "camera", 0)?;
        }
        if center {
            e.ptr(key, "ob_center", 0)?;
            if center_bone {
                e.string(key, "ob_center_bone", "")?;
            }
        }
    }
    Ok(())
}

fn find_pointer_reference(
    e: &Edit<'_>,
    target: u64,
    skip_owner: u64,
    skip_entries: &HashSet<(u64, u64)>,
) -> Result<Option<(String, bool)>> {
    let file = e.file;
    let dna = file.dna();
    let header = file.header();
    for reference in file.pointer_blocks(target) {
        let block = reference.meta;
        let owner = reference.owner;
        let key = if block.code == *b"DATA" {
            Key::data(owner, block.old)
        } else {
            Key::id(block.old)
        };
        if owner == skip_owner || skip_entries.contains(&(owner, block.old)) {
            continue;
        }
        if reference.array_slots.is_some() {
            if let Some(slots) = unlink::edited_array_slots(e, reference)
                && let Ok(payload) = e.bytes(key)
                && unlink::array_offsets(header, payload, slots, target).next().is_some()
                && let Some(value) = file.get(owner)
            {
                return Ok(Some((format!("{} '{}' material slot", value.ty(), value.id_name()), true)));
            }
            continue;
        }
        if block.sdna == 0 {
            continue;
        }
        let Some(structure) = dna.structure(block.sdna) else {
            continue;
        };
        if structure.size == 0 || block.count == 0 {
            continue;
        }
        let payload = e.bytes(key).unwrap_or_else(|_| file.pointer_block_payload(reference));
        for index in 0..block.count {
            let Some(start) = index.checked_mul(structure.size) else {
                break;
            };
            let Some(element) = payload.get(start..start + structure.size) else {
                break;
            };
            if let Some(path) = scan_pointer_struct(
                dna,
                header.endian,
                header.pointer_size,
                element,
                block.sdna,
                &structure.name,
                target,
                0,
            ) {
                return Ok(Some((path, false)));
            }
        }
    }
    Ok(None)
}

fn set_object_defaults(e: &mut Edit<'_>, key: Key, object_type: i64) -> Result<()> {
    const IDENT4: [f32; 16] = [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];
    if has_field(e, "Object", "scale") {
        e.floats(key, "scale", &[1.0, 1.0, 1.0])?;
    } else if has_field(e, "Object", "size") {
        e.floats(key, "size", &[1.0, 1.0, 1.0])?;
    }
    floats_if(e, key, "Object", "dsize", &[0.0, 0.0, 0.0])?;
    floats_if(e, key, "Object", "dscale", &[1.0, 1.0, 1.0])?;
    if object_type == 0 {
        floats_if(e, key, "Object", "ima_ofs", &[-0.5, -0.5])?;
    }
    e.floats(key, "quat", &[1.0, 0.0, 0.0, 0.0])?;
    e.floats(key, "dquat", &[1.0, 0.0, 0.0, 0.0])?;
    e.floats(key, "rotAxis", &[0.0, 1.0, 0.0])?;
    e.floats(key, "drotAxis", &[0.0, 1.0, 0.0])?;
    e.floats(key, "parentinv", &IDENT4)?;
    e.floats(key, "constinv", &IDENT4)?;
    e.int(key, "rotmode", 1)?;
    int_if(e, key, "Object", "protectflag", 1 << 10)?;
    int_if(e, key, "Object", "flag", 1 << 11)?; // OB_FLAG_USE_SIMULATION_CACHE
    floats_if(e, key, "Object", "shadow_terminator_geometry_offset", &[0.1])?;
    floats_if(e, key, "Object", "parent_bone_head_tail_factor", &[1.0])?;
    e.floats(key, "col", &[1.0, 1.0, 1.0, 1.0])?;
    e.floats(key, "empty_drawsize", &[1.0])?;
    floats_if(e, key, "Object", "dupfacesca", &[1.0])?;
    e.int(key, "empty_drawtype", 2)?; // OB_EMPTY_PLAINAXES
    int_if(e, key, "Object", "dt", 5)?;
    int_if(e, key, "Object", "duplicator_visibility_flag", 3)?;
    let optical = matches!(object_type, 10 | 11 | 12);
    e.int(key, "trackflag", if optical { 5 } else { 1 })?;
    e.int(key, "upflag", if optical { 1 } else { 2 })?;
    if object_type == 10 {
        let restrict = if has_field(e, "Object", "visibility_flag") { "visibility_flag" } else { "restrictflag" };
        int_if(e, key, "Object", restrict, (1 << 3) | (1 << 10))?;
    }
    if object_type == 30 { int_if(e, key, "Object", "dtx", 1 << 10)?; }
    e.int(key, "lay", 1)?;
    Ok(())
}

pub(super) fn init_scene(e: &mut Edit<'_>, scene: Key) -> Result<Key> {
    let owner = scene.owner;
    let master = e.add(owner, "Collection", 1)?;
    e.string(master, "id.name", "GRScene Collection")?;
    e.int(master, "id.flag", 1024)?;
    e.int(master, "id.us", 1)?;
    ptr_if(e, master, "Collection", "owner_id", scene.old())?;
    e.int(master, "flag", 32)?;
    e.int(master, "color_tag", -1)?;
    e.ptr(scene, "master_collection", master.old())?;

    view_layers::init_empty(e, scene, master)?;

    let tools = e.add(owner, "ToolSettings", 1)?;
    for (field, value) in [
        ("object_flag", 1), ("selectmode", 1), ("uv_flag", 1), ("uv_selectmode", 1),
        ("uvcalc_iterations", 10), ("gpencil_v3d_align", 1), ("gpencil_v2d_align", 1),
        ("annotate_v3d_align", 33), ("annotate_thickness", 3), ("autokey_mode", 2),
        ("transform_pivot_point", 3), ("snap_node_mode", 128), ("snap_mode", 256),
        ("snap_uv_mode", 256), ("snap_anim_mode", 1), ("snap_playhead_mode", 24),
        ("snap_flag", 768), ("snap_flag_seq", 1), ("snap_flag_anim", 1),
        ("snap_transform_mode_flag", 1), ("snap_face_nearest_steps", 1), ("auto_normalize", 1),
        ("multipaint", 1), ("weightuser", 1), ("snap_mode_tools", 2111), ("plane_axis", 2),
        ("snap_step_seconds", 1), ("snap_step_frames", 2), ("playhead_snap_distance", 20),
        ("fix_to_cam_flag", 7),
    ] {
        int_if(e, tools, "ToolSettings", field, value)?;
    }
    for (field, value) in [
        ("vgroup_weight", 1.0), ("doublimit", 0.001), ("uvcalc_margin", 0.001),
        ("uvcalc_weight_factor", 1.0), ("proportional_size", 1.0), ("select_thresh", 0.01),
        ("snap_angle_increment_2d", 5.0_f32.to_radians()),
        ("snap_angle_increment_2d_precision", 1.0_f32.to_radians()),
        ("snap_angle_increment_3d", 5.0_f32.to_radians()),
        ("snap_angle_increment_3d_precision", 1.0_f32.to_radians()),
    ] {
        floats_if(e, tools, "ToolSettings", field, &[value])?;
    }
    e.string(tools, "uvcalc_weight_group", "uv_importance")?;
    e.ptr(scene, "toolsettings", tools.old())?;
    Ok(tools)
}

fn set_defaults(e: &mut Edit<'_>, kind: Kind, key: Key, name: &str, material_nodes: bool) -> Result<()> {
    match kind {
        Kind::Object => set_object_defaults(e, key, 0)?,
        Kind::ParticleSettings => super::nested::particles::defaults(e, key)?,
        Kind::Texture => super::nested::particles::texture_defaults(e, key)?,
        Kind::GreasePencil => grease_pencil::defaults(e, key)?,
        Kind::Mesh => {
            e.int(key, "act_face", -1)?;
            e.int(key, "flag", 16640)?;
            e.int(key, "texflag", 1)?;
            e.floats(key, "size", &[1.0, 1.0, 1.0])?;
            e.floats(key, "smoothresh", &[std::f32::consts::FRAC_PI_6])?;
            e.floats(key, "remesh_voxel_size", &[0.1])?;
            e.int(key, "face_sets_color_default", 1)?;
            e.int(key, "subdiv", 1)?;
            e.int(key, "subdivr", 1)?;
        }
        Kind::Material => {
            e.floats(key, "r", &[0.8])?;
            e.floats(key, "g", &[0.8])?;
            e.floats(key, "b", &[0.8])?;
            e.floats(key, "a", &[1.0])?;
            e.floats(key, "alpha", &[1.0])?;
            e.floats(key, "specr", &[1.0])?;
            e.floats(key, "specg", &[1.0])?;
            e.floats(key, "specb", &[1.0])?;
            e.floats(key, "spec", &[0.5])?;
            e.floats(key, "gloss_mir", &[1.0])?;
            e.floats(key, "roughness", &[0.4])?;
            e.floats(key, "metallic", &[0.0])?;
            floats_if(e, key, "Material", "alpha_threshold", &[0.5])?;
            e.floats(key, "line_col", &[0.0, 0.0, 0.0, 1.0])?;
            e.int(key, "pr_type", 1)?;
            e.int(key, "blend_method", 0)?;
            e.int(key, "blend_shadow", 1)?;
            // Transparent shadows, as in Blender's own new materials: clear surfaces let light through.
            int_if(e, key, "Material", "blend_flag", 1 << 6)?;
            e.int(key, "flag", 0)?;
            if e.file.dna().find("bNodeTree").is_some() {
                let tree = if material_nodes {
                    super::shader_slots::write_default_shader_tree(e, key.old())?
                } else {
                    super::shader_slots::write_empty_shader_tree(e, key.old())?
                };
                e.ptr(key, "nodetree", tree.old)?;
                int_if(e, key, "Material", "use_nodes", 1)?;
                if material_nodes {
                    e.note_default_material(key.old());
                }
            }
        }
        Kind::ShaderNodeTree => {
            e.string(key, "idname", "ShaderNodeTree")?;
            int_if(e, key, "bNodeTree", "next_node_identifier_seed", 1)?;
            int_if(e, key, "bNodeTree", "default_group_node_width", 140)?;
        }
        Kind::Camera => {
            e.int(key, "flag", 4)?;
            e.floats(key, "passepartalpha", &[0.5])?;
            e.floats(key, "clipsta", &[0.1])?;
            e.floats(key, "clipend", &[1000.0])?;
            e.floats(key, "lens", &[50.0])?;
            e.floats(key, "ortho_scale", &[6.0])?;
            e.floats(key, "drawsize", &[1.0])?;
            e.floats(key, "sensor_x", &[36.0])?;
            e.floats(key, "sensor_y", &[24.0])?;
            floats_if(e, key, "Camera", "dof.focus_distance", &[10.0])?;
            floats_if(e, key, "Camera", "dof.aperture_fstop", &[2.8])?;
            floats_if(e, key, "Camera", "dof.aperture_ratio", &[1.0])?;
            if e.file
                .dna()
                .field(e.file.dna().find("Camera").unwrap(), "panorama_type")
                .is_some()
            {
                e.int(key, "panorama_type", 2)?;
                e.floats(key, "fisheye_fov", &[std::f32::consts::PI])?;
                e.floats(key, "fisheye_lens", &[10.5])?;
            }
            if e.file
                .dna()
                .field(
                    e.file.dna().find("Camera").unwrap(),
                    "composition_guide_color",
                )
                .is_some()
            {
                e.floats(key, "composition_guide_color", &[0.5, 0.5, 0.5, 1.])?;
            }
        }
        Kind::Light => {
            e.int(key, "type", 0)?;
            e.floats(key, "r", &[1.0])?;
            e.floats(key, "g", &[1.0])?;
            e.floats(key, "b", &[1.0])?;
            floats_if(e, key, "Lamp", "temperature", &[6500.0])?;
            floats_if(e, key, "Lamp", "energy_new", &[10.0])?;
            e.floats(key, "energy", &[10.0])?;
            e.int(key, "mode", 2_097_153)?;
            floats_if(e, key, "Lamp", "radius", &[0.0])?;
            e.floats(key, "spotsize", &[std::f32::consts::FRAC_PI_4])?;
            e.floats(key, "spotblend", &[0.15])?;
            e.int(key, "area_shape", 0)?;
            e.floats(key, "area_size", &[0.25])?;
            e.floats(key, "area_sizey", &[0.25])?;
            e.floats(key, "area_sizez", &[0.25])?;
            e.floats(key, "area_spread", &[std::f32::consts::PI])?;
            e.floats(key, "sun_angle", &[0.009_180_433])?;
            e.floats(key, "clipsta", &[0.05])?;
            e.floats(key, "clipend", &[30.002])?;
            e.floats(key, "att_dist", &[40.0])?;
            floats_if(e, key, "Lamp", "diff_fac", &[1.0])?;
            floats_if(e, key, "Lamp", "spec_fac", &[1.0])?;
            floats_if(e, key, "Lamp", "transmission_fac", &[1.0])?;
            floats_if(e, key, "Lamp", "volume_fac", &[1.0])?;
            floats_if(e, key, "Lamp", "shadow_jitter_overblur", &[10.0])?;
            floats_if(e, key, "Lamp", "shadow_filter_radius", &[1.0])?;
            floats_if(e, key, "Lamp", "shadow_maximum_resolution", &[0.001])?;
        }
        Kind::Collection => {
            e.int(key, "flag", 0)?;
            e.int(key, "color_tag", -1)?;
        }
        Kind::Armature => {
            e.floats(key, "axes_position", &[0.0])?;
        }
        Kind::Action => {}
        Kind::LineStyle => super::nested::freestyle::style_defaults(e, key)?,
        Kind::Image => {
            if has_field(e, "Image", "stereo3d_format") {
                init_image_stereo_format(e, key)?;
            }
            if has_field(e, "Image", "tiles") {
                let tile = e.add(key.old, "ImageTile", 1)?;
                e.int(tile, "tile_number", 1001)?;
                e.int(tile, "gen_x", 1024)?;
                e.int(tile, "gen_y", 1024)?;
                e.int(tile, "gen_type", 1)?; // IMA_GENTYPE_GRID
                e.push(key, "tiles", tile)?;
            }
            e.int(key, "source", 4)?;
            e.int(key, "gen_x", 1024)?;
            e.int(key, "gen_y", 1024)?;
            e.int(key, "gen_depth", 32)?;
            e.floats(key, "gen_color", &[0.0, 0.0, 0.0, 1.0])?;
            e.floats(key, "aspx", &[1.0])?;
            e.floats(key, "aspy", &[1.0])?;
            e.string(key, "colorspace_settings.name", "sRGB")?;
        }
        Kind::World => {
            e.floats(key, "horr", &[0.05])?;
            e.floats(key, "horg", &[0.05])?;
            e.floats(key, "horb", &[0.05])?;
            e.floats(key, "exposure", &[1.0])?;
            e.floats(key, "range", &[1.0])?;
            e.int(key, "mode", 32)?;
            e.int(key, "flag", 16)?;
            e.floats(key, "miststa", &[5.0])?;
            e.floats(key, "mistdist", &[25.0])?;
            e.floats(key, "aodist", &[10.0])?;
            e.floats(key, "aoenergy", &[1.0])?;
            int_if(e, key, "World", "probe_resolution", 10)?;
            floats_if(e, key, "World", "sun_threshold", &[10.0])?;
            floats_if(e, key, "World", "sun_angle", &[0.009_180_433])?;
            floats_if(e, key, "World", "sun_shadow_maximum_resolution", &[0.001])?;
            floats_if(e, key, "World", "sun_shadow_filter_radius", &[1.0])?;
        }
        Kind::Text => apidata::init_text(e,key)?,
        Kind::Font => {}
        Kind::Curve => super::legacy_curves::init_curve(e, key, 2)?,
        Kind::Volume => {
            int_if(e, key, "Volume", "frame_start", 1)?;
            int_if(e, key, "Volume", "frame_duration", 1)?;
            floats_if(e, key, "Volume", "velocity_scale", &[1.0])?;
        }
        Kind::CacheFile => {
            floats_if(e, key, "CacheFile", "scale", &[1.0])?;
            int_if(e, key, "CacheFile", "velocity_unit", 1)?;
            if e.file
                .dna()
                .find("CacheFile")
                .and_then(|s| e.file.dna().field(s, "velocity_name"))
                .is_some()
            {
                e.string(key, "velocity_name", ".velocities")?;
            }
        }
        Kind::Library => {
            e.string(key, "name", name)?;
        }
        Kind::Scene => {
            e.int(key, "r.cfra", 1)?;
            e.int(key, "r.sfra", 1)?;
            e.int(key, "r.efra", 250)?;
            e.int(key, "r.psfra", 1)?;
            e.int(key, "r.pefra", 250)?;
            e.int(key, "r.xsch", 1920)?;
            e.int(key, "r.ysch", 1080)?;
            e.int(key, "r.size", 100)?;
            e.int(key, "r.frs_sec", 24)?;
            e.floats(key, "r.frs_sec_base", &[1.0])?;
            e.floats(key, "r.xasp", &[1.0])?;
            e.floats(key, "r.yasp", &[1.0])?;
            e.string(key, "r.engine", "BLENDER_EEVEE")?;
            e.int(key, "r.frame_step", 1)?;
            e.int(key, "r.framapto", 100)?;
            e.int(key, "r.images", 100)?;
            e.int(key, "r.scemode", 4_194_385)?;
            e.int(key, "r.mode", 268_435_456)?;
            e.floats(key, "r.gauss", &[1.5])?;
            e.floats(key, "r.dither_intensity", &[1.0])?;
            e.floats(key, "r.blurfac", &[0.5])?;
            e.floats(key, "r.border.xmin", &[0.0])?;
            e.floats(key, "r.border.ymin", &[0.0])?;
            e.floats(key, "r.border.xmax", &[1.0])?;
            e.floats(key, "r.border.ymax", &[1.0])?;
            e.int(key, "r.im_format.imtype", 17)?;
            e.int(key, "r.im_format.planes", 32)?;
            e.int(key, "r.im_format.depth", 2)?;
            e.int(key, "r.im_format.quality", 90)?;
            e.int(key, "r.im_format.compress", 15)?;
            if has_field(e, "Scene", "r.mblur_shutter_curve.flag")
                && let Some(pt_sdna) = e.file.dna().find("CurveMapPoint")
                && let Some(pt_st) = e.file.dna().structure(pt_sdna)
            {
                let pt_size = pt_st.size;
                e.int(key, "r.mblur_shutter_curve.flag", 17)?;
                e.floats(key, "r.mblur_shutter_curve.curr.xmax", &[1.0])?;
                e.floats(key, "r.mblur_shutter_curve.curr.ymax", &[1.0])?;
                e.floats(key, "r.mblur_shutter_curve.clipr.xmax", &[1.0])?;
                e.floats(key, "r.mblur_shutter_curve.clipr.ymax", &[1.0])?;
                e.floats(key, "r.mblur_shutter_curve.white", &[1.0, 1.0, 1.0])?;
                e.floats(key, "r.mblur_shutter_curve.bwmul", &[1.0, 1.0, 1.0])?;
                let pts = e.add(key.owner, "CurveMapPoint", 3)?;
                let raw = e.bytes_mut(pts)?;
                for (i, x) in [0.0_f32, 0.5, 1.0].into_iter().enumerate() {
                    let off = i * pt_size;
                    if off + 8 <= raw.len() {
                        raw[off..off + 4].copy_from_slice(&x.to_le_bytes());
                        raw[off + 4..off + 8].copy_from_slice(&1.0_f32.to_le_bytes());
                    }
                }
                e.int(key, "r.mblur_shutter_curve.cm.totpoint", 3)?;
                e.ptr(key, "r.mblur_shutter_curve.cm.curve", pts.old)?;
            }
            int_if(e, key, "Scene", "simulation_frame_start", 1)?;
            int_if(e, key, "Scene", "simulation_frame_end", 250)?;
            e.int(key, "lay", 1)?;
            e.int(key, "unit.system", 1)?;
            e.floats(key, "unit.scale_length", &[1.0])?;
            int_if(e, key, "Scene", "eevee.taa_samples", 16)?;
            int_if(e, key, "Scene", "eevee.taa_render_samples", 64)?;
            // The view Blender gives a new scene.
            e.string(key, "display_settings.display_device", "sRGB")?;
            e.string(key, "view_settings.view_transform", "AgX")?;
            e.string(key, "view_settings.look", "None")?;
            e.floats(key, "view_settings.exposure", &[0.0])?;
            e.floats(key, "view_settings.gamma", &[1.0])?;
            floats_if(e, key, "Scene", "view_settings.temperature", &[6500.0])?;
            floats_if(e, key, "Scene", "view_settings.tint", &[10.0])?;
            if e.file.dna().find("BakeData").is_some() {
                e.int(key, "r.bake.margin", 16)?;
                e.int(key, "r.bake.width", 512)?;
                e.int(key, "r.bake.height", 512)?;
                e.int(key, "r.bake.flag", 1)?;
                e.int(key, "r.bake.pass_filter", 478)?;
                e.int(key, "r.bake.normal_space", 3)?;
                e.int(key, "r.bake.displacement_space", 2)?;
                if let Ok(bytes) = e.field(key, "r.bake.normal_swizzle")
                    && bytes.len() >= 3
                {
                    bytes[..3].copy_from_slice(&[0, 1, 2]);
                }
                e.string(key, "r.bake.filepath", "//")?;
            }
            init_scene(e, key)?;
        }
        _ => apidata::defaults(e, kind, key)?,
    }
    Ok(())
}

fn creatable(kind: Kind) -> bool {
    apidata::creatable(kind) || matches!(
        kind,
        Kind::Scene
            | Kind::Object
            | Kind::Mesh
            | Kind::Material
            | Kind::ShaderNodeTree
            | Kind::Camera
            | Kind::Light
            | Kind::Collection
            | Kind::Armature
            | Kind::Action
            | Kind::Image
            | Kind::World
            | Kind::Text
            | Kind::Font
            | Kind::Volume
            | Kind::CacheFile
            | Kind::Curve
            | Kind::Curves
            | Kind::GreasePencil
            | Kind::PointCloud
            | Kind::Library
            | Kind::LineStyle
            | Kind::ParticleSettings
            | Kind::Texture
    )
}

fn object_type_for_value(value: ba_blend::Value<'_>) -> Option<i64> {
    match value.ty() {
        "Curve" => match value.int("type") {
            3 => Some(3),
            4 => Some(4),
            _ => Some(2),
        },
        ty => object_type_for_ty(ty),
    }
}

fn init_object_material_slots(e: &mut Edit<'_>, object: Key, data_old: u64) -> Result<()> {
    let Ok(data_val) = e.value(Key::id(data_old)) else {
        return Ok(());
    };
    if data_val.field("totcol").is_none() {
        return Ok(());
    }
    let count = usize::try_from(data_val.int("totcol").max(0)).unwrap_or(0);
    if count == 0 {
        return Ok(());
    }
    let ptr_size = e.file.header().pointer_size;
    let mat = e.raw(object.old(), &vec![0u8; count * ptr_size])?;
    let bits = e.raw(object.old(), &vec![0u8; count])?;
    e.ptr(object, "mat", mat.old)?;
    e.ptr(object, "matbits", bits.old)?;
    e.int(object, "totcol", count as i64)?;
    e.int(object, "actcol", 1)?;
    Ok(())
}

fn object_type_for_ty(ty: &str) -> Option<i64> {
    match ty {
        "Mesh" => Some(1),
        "Surface" => Some(3),
        "Font" => Some(4),
        "MetaBall" | "Metaball" => Some(5),
        "Lamp" => Some(10),
        "Camera" => Some(11),
        "Speaker" => Some(12),
        "LightProbe" => Some(13),
        "Lattice" => Some(22),
        "bArmature" => Some(25),
        "Curves" => Some(27),
        "GreasePencil" => Some(30),
        "PointCloud" => Some(28),
        "Volume" => Some(29),
        _ => None,
    }
}

impl NativeEngine {
    pub fn create(&mut self, kind: Kind, name: &str) -> Result<Handle> {
        if !creatable(kind) {
            return Err(ShimError::unsupported(format!(
                "cannot create {}",
                kind.sdna()
            )));
        }
        let key = self.edit(move |e: &mut Edit<'_>| -> Result<Key> {
            let unique = super::unique_name(e.file, kind, name)?;
            let key = e.add_id(kind, &unique)?;
            set_defaults(e, kind, key, &unique, true)?;
            if kind == Kind::Mesh {
                e.note_mesh_topology(key.old, super::MeshTopologyProof::Typed);
            }
            Ok(key)
        })?;
        let handle = self.handle(key)?;
        if self.document().dna().find("bNodeTree").is_some() {
            match kind {
                Kind::World => self.enable_world_nodes(handle)?,
                Kind::Light => self.initialize_light_nodes(handle)?,
                _ => {}
            }
        }
        Ok(handle)
    }

    /// A material with an empty node tree, as `BKE_material_add` makes it.
    pub fn create_bare_material(&mut self, name: &str) -> Result<Handle> {
        let key = self.edit(|e| {
            let unique = super::unique_name(e.file, Kind::Material, name)?;
            let key = e.add_id(Kind::Material, &unique)?;
            set_defaults(e, Kind::Material, key, &unique, false)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn create_gp_material(&mut self, name: &str) -> Result<Handle> {
        self.transaction(|this| {
            let key = this.edit(|e| {
                let unique = super::unique_name(e.file, Kind::Material, name)?;
                let key = e.add_id(Kind::Material, &unique)?;
                set_defaults(e, Kind::Material, key, &unique, false)?;
                Ok(key)
            })?;
            let material = this.handle(key)?;
            this.gp_material_init(material)?;
            Ok(material)
        })
    }

    pub fn create_unlinked_object(&mut self, name: &str, data: Option<Handle>) -> Result<Handle> {
        let (object_type, data_old) = if let Some(data) = data {
            let value = self.value(data)?;
            let ty = value.ty();
            let object_type = object_type_for_value(value)
                .ok_or_else(|| fail(format!("cannot use {ty} as object data")))?;
            (object_type, data.old())
        } else {
            (0, 0)
        };
        let typed = object_type == 1 && self.doc.mesh_topology.as_ref()
            .is_some_and(|edits| edits.meshes.contains_key(&data_old));
        let key = self.edit(move |e: &mut Edit<'_>| -> Result<Key> {
            let unique = super::unique_name(e.file, Kind::Object, name)?;
            let object = e.add_id(Kind::Object, &unique)?;
            e.note_object_created(object.old());
            set_object_defaults(e, object, object_type)?;
            e.int(object, "type", object_type)?;
            if data_old != 0 {
                e.ptr(object, "data", data_old)?;
                let data_key = Key::id(data_old);
                if let Ok(data_val) = e.value(data_key)
                    && data_val.field("id.us").is_some()
                {
                    let next_us = data_val.int("id.us").saturating_add(1);
                    e.int(data_key, "id.us", next_us)?;
                }
                init_object_material_slots(e, object, data_old)?;
            }
            if typed {
                e.note_topology_neutral();
            }
            Ok(object)
        })?;
        self.handle(key)
    }

    /// The collection new objects are linked to: the view layer's active one,
    /// or the scene's master collection when that is not editable.
    pub fn active_collection(&mut self) -> Result<Handle> {
        let scene = self.active_scene()?;
        let master = self
            .ptr(scene, "master_collection")?
            .ok_or_else(|| ShimError::missing("active scene has no master collection"))?;
        Ok(match self.apidata_layer_collection(self.view_layer()?)? {
            Some(layer) => self.ptr(layer, "collection")?.filter(|&collection| {
                self.value(collection).is_ok_and(|c| c.ptr("id.lib") == 0 && c.ptr("id.override_library") == 0)
            }).unwrap_or(master),
            None => master,
        })
    }

    pub fn create_object(&mut self, name: &str, data: Option<Handle>) -> Result<Handle> {
        self.create_linked_object(name, data, false).map(|(_, object)| object)
    }

    /// Reserve a new Mesh and its Object ID in one edit, in ordinary creation order.
    pub fn create_mesh_object(&mut self, name: &str) -> Result<(Handle, Handle)> {
        let (mesh, object) = self.create_linked_object(name, None, true)?;
        Ok((mesh.expect("a new mesh was requested"), object))
    }

    fn create_linked_object(
        &mut self, name: &str, data: Option<Handle>, new_mesh: bool,
    ) -> Result<(Option<Handle>, Handle)> {
        let scene = self.active_scene()?;
        let master = self
            .ptr(scene, "master_collection")?
            .ok_or_else(|| ShimError::missing("active scene has no master collection"))?;
        self.writable(scene)?;
        let master = match self.apidata_layer_collection(self.view_layer()?)? {
            Some(layer) => self.ptr(layer, "collection")?.filter(|&collection| {
                self.value(collection).is_ok_and(|c| c.ptr("id.lib") == 0 && c.ptr("id.override_library") == 0)
            }).unwrap_or(master),
            None => master,
        };
        self.writable(master)?;
        let (object_type, data_old) = if let Some(data) = data {
            let value = self.value(data)?;
            let ty = value.ty();
            let object_type = object_type_for_value(value)
                .ok_or_else(|| fail(format!("cannot use {ty} as object data")))?;
            (object_type, data.old())
        } else {
            (0, 0)
        };
        let master_key = master.key;
        let scene_key = scene.key;
        let deferred = self.in_transaction && self.transaction_base.is_some();
        let (mesh, key) = self.edit(move |e: &mut Edit<'_>| -> Result<(Option<Key>, Key)> {
            let mesh = if new_mesh {
                let unique = super::unique_name(e.file, Kind::Mesh, name)?;
                let key = e.add_id(Kind::Mesh, &unique)?;
                set_defaults(e, Kind::Mesh, key, &unique, true)?;
                // The object is its first user. The staged ID is not yet visible to e.value().
                e.int(key, "id.us", 1)?;
                e.note_mesh_topology(key.old, super::MeshTopologyProof::Typed);
                Some(key)
            } else {
                None
            };
            let (object_type, data_old) = mesh.map_or((object_type, data_old), |mesh| (1, mesh.old));
            let unique = super::unique_name(e.file, Kind::Object, name)?;
            let object = e.add_id(Kind::Object, &unique)?;
            e.note_object_created(object.old());
            set_object_defaults(e, object, object_type)?;
            e.int(object, "type", object_type)?;
            if data_old != 0 {
                e.ptr(object, "data", data_old)?;
                let data_key = Key::id(data_old);
                if let Ok(data_val) = e.value(data_key)
                    && data_val.field("id.us").is_some()
                {
                    let next_us = data_val.int("id.us").saturating_add(1);
                    e.int(data_key, "id.us", next_us)?;
                }
                init_object_material_slots(e, object, data_old)?;
            }
            if !deferred {
                let view_layers = scene_view_layers(e, scene_key)?;
                let link = e.add(master_key.owner, "CollectionObject", 1)?;
                e.ptr(link, "ob", object.old())?;
                int_if(e, link, "CollectionObject", "sort_index", -1)?;
                int_if(e, link, "CollectionObject", "parented_sort_index", -1)?;
                e.push(master_key, "gobject", link)?;
                e.note_collection_link_added(master_key, link.old(), object.old());
                add_bases_to_views(
                    e,
                    scene_key.owner,
                    &view_layers,
                    &HashSet::from([object.old()]),
                    true,
                )?;
            }
            Ok((mesh, object))
        })?;
        if deferred {
            self.transaction_pending_link = Some(super::PendingLink {
                collection: master_key,
                scene: scene_key,
                object: key.old(),
            });
        } else if self.in_transaction {
            self.transaction_created = Some(key.old());
        }
        Ok((mesh.map(|key| self.handle(key)).transpose()?, self.handle(key)?))
    }

    pub(super) fn materialize_pending_link(&mut self) -> Result<()> {
        let Some(pending) = self.transaction_pending_link.take() else {
            return Ok(());
        };
        let super::PendingLink {
            collection,
            scene,
            object,
        } = pending;
        let result = self.edit(move |e: &mut Edit<'_>| -> Result<()> {
            let view_layers = scene_view_layers(e, scene)?;
            let link = e.add(collection.owner, "CollectionObject", 1)?;
            e.ptr(link, "ob", object)?;
            int_if(e, link, "CollectionObject", "sort_index", -1)?;
            int_if(e, link, "CollectionObject", "parented_sort_index", -1)?;
            e.push(collection, "gobject", link)?;
            e.note_collection_link_added(collection, link.old(), object);
            add_bases_to_views(
                e,
                scene.owner,
                &view_layers,
                &HashSet::from([object]),
                true,
            )?;
            Ok(())
        });
        if result.is_err() {
            self.transaction_pending_link = Some(pending);
        }
        result
    }

    fn try_unlink_created_in_transaction(
        &mut self,
        collection_key: Key,
        object_old: u64,
    ) -> Result<bool> {
        if !self.in_transaction
            || self.transaction_edits != 1
            || self.transaction_created != Some(object_old)
        {
            return Ok(false);
        }
        let Some(base_doc) = self.transaction_base.clone() else {
            return Ok(false);
        };
        if base_doc.next_addr != object_old {
            return Ok(false);
        }
        let block = match self.document().id_block_meta(object_old) {
            Some(block) if block.code == *b"OB\0\0" && block.old == object_old => block,
            _ => return Ok(false),
        };
        let data = {
            let file = self.document();
            let Ok(value) = collection_key.value(file) else {
                return Ok(false);
            };
            super::collection_data(Some(&self.doc.cache), collection_key, value)
        };
        let links = data.object_links(object_old);
        if links.len() != 1 {
            return Ok(false);
        }
        let link_old = links[0];
        let scenes: Vec<(Key, Option<Key>, Vec<Key>)> = self
            .document()
            .ids("SC")
            .map(|value| {
                let scene = Key::id(value.old());
                let master_old = value.ptr("master_collection");
                let master = (master_old != 0).then(|| Key::data(scene.owner, master_old));
                let layers = value
                    .list("view_layers")
                    .map(|layer| Key::data(scene.owner, layer.old()))
                    .collect();
                (scene, master, layers)
            })
            .collect();
        if !scenes.iter().any(|(_, master, _)| *master == Some(collection_key)) {
            return Ok(false);
        }
        let mut ops = vec![CacheOp::CollectionLinkRemoved {
            collection: collection_key,
            link: link_old,
            object: object_old,
        }];
        for (_, _, layers) in &scenes {
            for &view_layer in layers {
                let view = {
                    let file = self.document();
                    let Ok(value) = view_layer.value(file) else {
                        continue;
                    };
                    super::view_data(Some(&self.doc.cache), view_layer, value)
                };
                for &base_old in view.bases_for(object_old) {
                    ops.push(CacheOp::ViewBaseRemoved {
                        view_layer,
                        base: base_old,
                        object: object_old,
                    });
                }
            }
        }
        let generation = self.doc.lifetimes.get(self.doc.blend(), &Key::id(object_old));
        let Some(payload) = self.document().id_payload(object_old).map(<[u8]>::to_vec) else {
            return Ok(false);
        };
        let mut editor = Edit::with_cache(
            base_doc.file.blend(),
            std::sync::Arc::clone(&base_doc.cache),
            base_doc.next_addr,
        );
        let key = editor.add_raw_id(block.code, block.sdna, block.count, block.len, &payload)?;
        if key.old() != object_old {
            return Ok(false);
        }
        let mut finished = editor.finish_meta()?;
        finished.ops.extend(ops);
        let mut doc = base_doc.clone();
        doc.apply_edit_in_place(finished, false, false)?;
        if let Some(generation) = generation {
            doc.lifetimes.insert(Key::id(object_old), generation);
        }
        self.doc = doc;
        self.transaction_edits = self.transaction_edits.saturating_add(1);
        self.transaction_created = None;
        Ok(true)
    }

    /// Direct memberships of one object, including scene master collections.
    pub fn object_collections(&self, object: Handle) -> Result<Vec<Handle>> {
        self.object_collections_indexed(object, true)
    }

    fn object_collections_indexed(&self, object: Handle, batch: bool) -> Result<Vec<Handle>> {
        object_target(self, object)?;
        let mut seen = HashSet::new();
        self.doc.cache.object_collection_links(self.document(), object.old(), batch).into_iter()
            .filter(|(collection, _)| seen.insert(*collection))
            .map(|(collection, _)| self.handle(collection))
            .collect()
    }

    pub fn link_object(&mut self, collection: Handle, object: Handle) -> Result<()> {
        let collection = collection_target(self, collection)?;
        self.writable(collection)?;
        let object_old = object_target(self, object)?;
        let collection_key = collection.key;
        let typed = self.doc.mesh_topology.as_ref()
            .is_some_and(|edits| edits.new_objects.contains(&object_old));
        self.materialize_pending_link()?;
        let cached = self.doc.cache.inner.lock().unwrap_or_else(|e| e.into_inner())
            .collections.contains_key(&collection_key);
        let file = self.document();
        // A newly added object can only already belong here if a CollectionObject
        // references its address. A positive hit still needs the actual list check
        // (e.g. a disconnected record or another collection under the same owner).
        let possible_member = cached || !file.id_is_added(object_old)
            || file.dna().find("CollectionObject").is_some_and(|sdna| {
                file.id_has_owned_reference(object_old, collection.owner(), sdna)
            });
        if possible_member && self.collection_contains_object(collection, object)? {
            return Err(fail("object is already linked to the collection"));
        }
        self.edit(move |e: &mut Edit<'_>| -> Result<()> {
            add_collection_object(e, collection_key, object_old)?;

            let empty_removed: HashSet<u64> = HashSet::new();
            let objects = HashSet::from([object_old]);
            for scene in scene_infos(e)? {
                super::nested::rigid::linked_object(e, scene.scene, collection_key, object.key)?;
                let Some(master) = scene.master else {
                    continue;
                };
                if master == collection_key
                    || scene_collections(e, master, &empty_removed)?.contains(&collection_key.old)
                {
                    add_bases_to_views(e, scene.scene.owner, &scene.view_layers, &objects, false)?;
                }
            }
            if typed {
                e.note_topology_neutral();
            }
            Ok(())
        })
    }

    /// Duplicate in source order, keeping each copy's ID, collection link and
    /// Base allocations interleaved as in a series of individual duplicates.
    pub fn duplicate_objects(&mut self, objects: &[Handle], linked: bool) -> Result<Vec<Handle>> {
        let mut links = DuplicateLinks::default();
        let mut copies = HashMap::with_capacity(objects.len());
        let mut ordered = Vec::with_capacity(objects.len());
        let mut data_copies = HashMap::new();
        let mut based = HashSet::new();
        let batch = !self.doc.cold_edit_basis || objects.len() != 1;
        for &object in objects {
            let memberships = self.object_collections_indexed(object, batch)?;
            let copy = self.copy_id(object)?;
            if !linked && let Some(data) = self.ptr(object, "data")? {
                let new_data = match data_copies.entry(data.old()) {
                    std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::hash_map::Entry::Vacant(entry) => *entry.insert(self.copy_id(data)?),
                };
                self.set_ptr(copy, "data", Some(new_data))?;
            }
            based.clear();
            for collection in memberships {
                if self.value(collection)?.ptr("id.lib") != 0 { continue; }
                self.link_duplicate(collection, copy, &mut links, &mut based)?;
            }
            copies.insert(object.old(), copy);
            ordered.push(copy);
        }
        for &object in objects {
            if let Some(parent) = self.ptr(object, "parent")?
                && let Some(&parent) = copies.get(&parent.old())
            {
                self.set_ptr(copies[&object.old()], "parent", Some(parent))?;
            }
        }
        if copies.len() != objects.len() {
            for (copy, object) in ordered.iter_mut().zip(objects) {
                *copy = copies[&object.old()];
            }
        }
        Ok(ordered)
    }

    fn link_duplicate(
        &mut self, collection: Handle, object: Handle, plan: &mut DuplicateLinks,
        based: &mut HashSet<Key>,
    ) -> Result<()> {
        let collection = collection_target(self, collection)?;
        self.writable(collection)?;
        let object_old = object_target(self, object)?;
        let typed = self.doc.mesh_topology.as_ref()
            .is_some_and(|edits| edits.new_objects.contains(&object_old));
        self.materialize_pending_link()?;
        self.edit(|edit| {
            use std::collections::hash_map::Entry;
            let collection_data = match plan.collections.entry(collection.key) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(edit.collection_data(collection.key)?),
            };
            if !collection_data.object_links(object_old).is_empty() {
                return Err(fail("object is already linked to the collection"));
            }
            add_collection_object(edit, collection.key, object_old)?;
            if plan.scenes.is_none() { plan.scenes = Some(scene_infos(edit)?); }
            for scene in plan.scenes.as_ref().unwrap() {
                super::nested::rigid::linked_object(edit, scene.scene, collection.key, object.key)?;
                let included = match plan.included.entry((scene.scene, collection.key)) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => *entry.insert(match scene.master {
                        Some(master) => master == collection.key
                            || scene_collections(edit, master, &HashSet::new())?.contains(&collection.old()),
                        None => false,
                    }),
                };
                if !included { continue; }
                for &layer in &scene.view_layers {
                    if !based.insert(layer) { continue; }
                    // The original Base directory can also contain references
                    // to not-yet allocated IDs in malformed input.
                    let existing = match plan.bases.entry(layer) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => entry.insert(edit.view_data(layer)?),
                    };
                    if !existing.contains_object(object_old) {
                        add_base(edit, scene.scene.owner, layer, object_old, view_layers::BASE_FLAG)?;
                    }
                }
            }
            if typed { edit.note_topology_neutral(); }
            Ok(())
        })
    }

    /// Link the selected objects and optionally remove their local memberships in one scene.
    pub fn link_or_move_collection_objects(
        &mut self, destination: Handle, objects: &[Handle], from: Option<Handle>,
    ) -> Result<()> {
        self.materialize_pending_link()?;
        let destination = collection_target(self, destination)?;
        self.writable(destination)?;
        let root = from.map(|from| collection_target(self, from)).transpose()?;
        let mut visited = HashSet::new();
        let mut removals = HashMap::new();
        let mut changes = Vec::new();
        for &object in objects {
            if !visited.insert(object) || self.object_collection_dependency_cycle(object, destination)? {
                continue;
            }
            let old = object_target(self, object)?;
            let links = self.doc.cache.object_collection_links(self.document(), old, !self.doc.cold_edit_basis || objects.len() != 1);
            let add = !links.iter().any(|&(collection, _)| collection == destination.key);
            let mut remove = Vec::new();
            let mut retain = Vec::new();
            for (collection, link) in links {
                let remove_here = if let Some(root) = root.filter(|_| collection != destination.key) {
                    if let Some(&remove) = removals.get(&collection) {
                        remove
                    } else {
                        let handle = self.handle(collection)?;
                        let record = self.value(handle)?;
                        let remove = record.ptr("id.lib") == 0 && record.ptr("id.override_library") == 0
                            && self.object_collection_contains_collection(root, handle)?;
                        if remove { self.writable(handle)?; }
                        removals.insert(collection, remove);
                        remove
                    }
                } else { false };
                if remove_here { remove.push((collection, link)); }
                else { retain.push(collection); }
            }
            if add || !remove.is_empty() { changes.push((object.key, add, remove, retain)); }
        }
        if changes.is_empty() { return Ok(()); }
        self.edit(|e| {
            for (object, add, remove, _) in &changes {
                if *add { add_collection_object(e, destination.key, object.old())?; }
                for &(collection, old) in remove {
                    let key = Key::data(collection.owner, old);
                    e.unlink(collection, "gobject", key)?;
                    e.delete(key)?;
                    e.note_collection_link_removed(collection, old, object.old());
                }
            }
            for scene in scene_infos(e)? {
                for &(object, add, _, _) in &changes {
                    if add {
                        super::nested::rigid::linked_object(e, scene.scene, destination.key, object)?;
                    }
                }
                let Some(master) = scene.master else { continue; };
                for &layer in &scene.view_layers {
                    let mut included = HashSet::new();
                    let mut stack: Vec<_> = e.value(layer)?.list("layer_collections").collect();
                    if stack.is_empty() {
                        included = scene_collections(e, master, &HashSet::new())?;
                    } else {
                        let mut seen = HashSet::new();
                        while let Some(node) = stack.pop() {
                            if node.int("flag") & (1 << 4) != 0 || !seen.insert(node.old()) { continue; }
                            included.insert(node.ptr("collection"));
                            stack.extend(node.list("layer_collections"));
                        }
                    }
                    let mut added = HashSet::new();
                    let mut removed = HashSet::new();
                    let destination_included = included.contains(&destination.old());
                    for (object, add, remove, retain) in &changes {
                        if *add && destination_included {
                            added.insert(object.old());
                        } else if remove.iter().any(|(key, _)| included.contains(&key.old()))
                            && !retain.iter().any(|key| included.contains(&key.old()))
                        {
                            removed.insert(object.old());
                        }
                    }
                    if !removed.is_empty() {
                        let info = SceneInfo { scene: scene.scene, master: scene.master, view_layers: vec![layer] };
                        remove_bases_from_scene(e, &info, &removed)?;
                    }
                    if !added.is_empty() {
                        add_bases_to_views(e, scene.scene.owner, &[layer], &added, false)?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn apidata_collection_link_state_set(&mut self, entry: Handle, state: &str) -> Result<()> {
        if !matches!(self.value(entry)?.ty(), "CollectionObject" | "CollectionChild") {
            return Err(ShimError::value("expected a collection membership"));
        }
        let flag = match state {
            "INCLUDE" => 0,
            "EXCLUDE" => 1,
            _ => return Err(ShimError::value(format!("link_state={state}: invalid light linking state"))),
        };
        self.writable(entry)?;
        self.edit(|edit| edit.int(entry.key, "light_linking.link_state", flag))
    }

    pub fn unlink_object(&mut self, collection: Handle, object: Handle) -> Result<()> {
        let collection = collection_target(self, collection)?;
        self.writable(collection)?;
        let object_old = object_target(self, object)?;
        let collection_key = collection.key;
        if let Some(pending) = self.transaction_pending_link
            && pending.object == object_old
            && pending.collection == collection_key
        {
            self.transaction_pending_link = None;
            return Ok(());
        }
        if self.try_unlink_created_in_transaction(collection_key, object_old)? {
            return Ok(());
        }
        self.materialize_pending_link()?;
        let memberships = self.doc.cache.object_collection_links(self.document(), object_old, !self.doc.cold_edit_basis);
        if !memberships.iter().any(|&(key, _)| key == collection_key) {
            return Err(fail("object is not linked to the collection"));
        }
        self.edit(move |e: &mut Edit<'_>| -> Result<()> {
            for &(_, old) in memberships.iter().filter(|&&(key, _)| key == collection_key) {
                let link = Key::data(collection_key.owner, old);
                e.unlink(collection_key, "gobject", link)?;
                e.delete(link)?;
                e.note_collection_link_removed(collection_key, old, object_old);
            }
            let empty_removed: HashSet<u64> = HashSet::new();
            let objects = HashSet::from([object_old]);
            for scene in scene_infos(e)? {
                let Some(master) = scene.master else {
                    continue;
                };
                let still_reachable = if memberships.iter().all(|&(key, _)| key == collection_key) {
                    false
                } else {
                    let reachable = scene_collections(e, master, &empty_removed)?;
                    memberships.iter().any(|&(key, _)| key != collection_key && reachable.contains(&key.old))
                };
                if !still_reachable {
                    let _ = remove_bases_from_scene(e, &scene, &objects)?;
                }
            }
            Ok(())
        })
    }

    pub fn light_linking_drop(&mut self,collection:Handle,receiver:Handle,target:Handle,location:&str)->Result<()> {
        let collection=collection_target(self,collection)?;
        self.writable(collection)?;
        let (list,field,first,last)=match self.kind(receiver)? {
            Kind::Collection=>("children","collection","children.first","children.last"),
            Kind::Object=>("gobject","ob","gobject.first","gobject.last"),
            _=>return Err(ShimError::rna_type("expected a light linking receiver")),
        };
        self.transaction(|e|{
            if !e.value(collection)?.list(list).any(|v|v.ptr(field)==receiver.old()) {
                if list=="children" {e.link_child(collection,receiver)?;}
                else {e.link_object(collection,receiver)?;}
            }
            e.edit(|e|{
                let raw=e.value(collection.key)?;
                let item=raw.list(list).find(|row|row.ptr(field)==receiver.old())
                    .ok_or_else(||ShimError::missing("light linking receiver"))?;
                let anchor=if location!="INTO" {
                    raw.list(list).find(|row|row.ptr(field)==target.old())
                        .map(|r|Key::data(collection.owner(),r.old()))
                }else{None};
                let before=location=="BEFORE";
                let prepend=anchor.is_none()&&location!="INTO"&&list=="gobject";
                let item_key=Key::data(collection.owner(),item.old());
                let needs_move=if let Some(anchor)=anchor {
                    item.old()!=anchor.old()&&if before {item.ptr("next")!=anchor.old()}else{item.ptr("prev")!=anchor.old()}
                }else if prepend {item.ptr("prev")!=0}else{item.ptr("next")!=0};
                if item.int("light_linking.link_state")!=0 {e.int(item_key,"light_linking.link_state",0)?;}
                if !needs_move {return Ok(());}
                e.unlink(collection.key,list,item_key)?;
                let Some(anchor)=anchor else {
                    return if prepend {e.prepend(collection.key,list,item_key)}else{e.push(collection.key,list,item_key)};
                };
                let other=e.value(anchor)?.ptr(if before {"prev"}else{"next"});
                let (prev,next)=if before {(other,anchor.old())}else{(anchor.old(),other)};
                let side=if before {"next"}else{"prev"};
                if other!=0 { e.ptr(Key::data(collection.owner(),other),side,item_key.old())?; }
                else { e.ptr(collection.key,if before {first}else{last},item_key.old())?; }
                e.ptr(anchor,if before {"prev"}else{"next"},item_key.old())?;
                e.ptr(item_key,"prev",prev)?;
                e.ptr(item_key,"next",next)
            })
        })
    }

    pub fn link_child(&mut self, parent: Handle, child: Handle) -> Result<()> {
        let parent = collection_target(self, parent)?;
        let child = collection_target(self, child)?;
        self.writable(parent)?;
        if child.key.owner != child.key.old {
            return Err(ShimError::unsupported(
                "cannot link an embedded collection as a child",
            ));
        }
        if parent.old() == child.old() {
            return Err(fail("a collection cannot be its own child"));
        }
        let parent_key = parent.key;
        let child_key = child.key;
        self.edit(move |e: &mut Edit<'_>| -> Result<()> {
            if !collection_child_links(e, parent_key, child.old())?.is_empty() {
                return Err(fail("collection is already a child of parent"));
            }
            if collection_reaches(e, child_key, parent.old())? {
                return Err(fail("collection link would create a cycle"));
            }
            let link = e.add(parent_key.owner, "CollectionChild", 1)?;
            e.ptr(link, "collection", child.old())?;
            e.push(parent_key, "children", link)?;
            e.note_collection_child_added(parent_key, link.old(), child.old());

            let child_info = collect_coll_info(e, child_key, &mut Vec::new())?;
            let mut child_objects = HashSet::new();
            coll_info_objects(&child_info, &mut child_objects);

            let empty_removed: HashSet<u64> = HashSet::new();
            for scene in scene_infos(e)? {
                let Some(master) = scene.master else {
                    continue;
                };
                let collections = scene_collections(e, master, &empty_removed)?;
                if !collections.contains(&parent_key.old) {
                    continue;
                }
                for &view_layer in &scene.view_layers {
                    let mut seen = HashSet::new();
                    let roots = lc_tree_from_list(e, view_layer, "layer_collections", &mut seen)?;
                    let mut parents = Vec::new();
                    find_lc_keys(&roots, parent_key.old, &mut parents);
                    for parent_lc in parents {
                        create_lc_tree(e, scene.scene.owner, parent_lc, &child_info)?;
                    }
                }
                add_bases_to_views(e, scene.scene.owner, &scene.view_layers, &child_objects, false)?;
            }
            Ok(())
        })
    }

    pub fn unlink_child(&mut self, parent: Handle, child: Handle) -> Result<()> {
        let parent = collection_target(self, parent)?;
        let child = collection_target(self, child)?;
        self.writable(parent)?;
        if child.key.owner != child.key.old {
            return Err(ShimError::unsupported(
                "cannot unlink an embedded collection as a child",
            ));
        }
        let parent_key = parent.key;
        let child_key = child.key;
        self.edit(move |e: &mut Edit<'_>| -> Result<()> {
            let links = collection_child_links(e, parent_key, child.old())?;
            if links.is_empty() {
                return Err(fail("collection is not a child of parent"));
            }
            let skip_links: HashSet<Key> = links.iter().copied().collect();
            let child_info = collect_coll_info(e, child_key, &mut Vec::new())?;
            let mut child_objects = HashSet::new();
            coll_info_objects(&child_info, &mut child_objects);

            let scenes = scene_infos(e)?;
            let mut lc_removals = Vec::new();
            for scene in &scenes {
                for &view_layer in &scene.view_layers {
                    let mut seen = HashSet::new();
                    let roots = lc_tree_from_list(e, view_layer, "layer_collections", &mut seen)?;
                    collect_child_lc_removals(
                        &roots,
                        parent_key.old,
                        child.old(),
                        &mut lc_removals,
                    );
                }
            }

            let empty_removed: HashSet<u64> = HashSet::new();
            for scene in &scenes {
                let Some(master) = scene.master else {
                    continue;
                };
                let (_, reachable) = scene_reachable(e, master, &skip_links, &empty_removed)?;
                let drop: HashSet<u64> = child_objects
                    .iter()
                    .copied()
                    .filter(|object| !reachable.contains(object))
                    .collect();
                if !drop.is_empty() {
                    let _ = remove_bases_from_scene(e, scene, &drop)?;
                }
            }

            let mut removed_lcs = HashSet::new();
            remove_lc_removals(e, &lc_removals, &mut removed_lcs)?;
            clear_removed_active_collections(e, &scenes, &removed_lcs)?;
            for link in links {
                e.unlink(parent_key, "children", link)?;
                e.delete(link)?;
                e.note_collection_child_removed(parent_key, link.old(), child.old());
            }
            Ok(())
        })
    }

    pub fn remove(&mut self, handle: Handle) -> Result<()> {
        self.remove_id(handle, false).map(|_| ())
    }

    /// Unlink multiple objects in a single edit, updating each affected view once.
    pub fn remove_objects_unlinking(&mut self, objects: &[Handle]) -> Result<usize> {
        for &object in objects { self.writable(object)?; }
        self.unlink_object_batch(objects, None).map(|(cleared, _)| cleared)
    }

    /// Object Delete skips protected IDs without rolling back deletions of their neighbors.
    pub fn delete_objects_in_scene(
        &mut self, objects: &[Handle], scene: Option<Handle>, warnings: &mut Vec<String>,
    ) -> Result<usize> {
        let file = self.document();
        if objects.len() > 1 {
            file.prepare_id_referrers(objects.iter().map(|object| object.old()));
        }
        let mut allowed = Vec::with_capacity(objects.len());
        for &object in objects {
            let row = self.value(object)?;
            if row.ty() != "Object" {
                return Err(fail(format!("expected Object, got {}", row.ty())));
            }
            let old = object.old();
            let name = row.id_name();
            if row.int("id.tag") & 2 != 0 {
                warnings.push(format!("Cannot delete indirectly linked object '{name}'"));
                continue;
            }
            let mut indirect = false;
            let mut protected = false;
            let mut memberships = 0;
            for (collection, _) in object_collection_records(file, old, file.pointer_blocks(old)) {
                if let Ok(value) = collection.value(file) {
                    memberships += 1;
                    protected |= value.follow("id.override_library").is_some_and(|info| info.ptr("reference") != 0)
                        || value.int("id.flag") & (1 << 12) != 0;
                    indirect |= value.ptr("id.lib") != 0;
                }
            }
            if protected {
                warnings.push(format!("Cannot delete object '{name}' as it is used by override collections"));
                continue;
            }
            let users = row.int("id.us") - i64::from(row.int("id.flag") & (1 << 9) != 0);
            if users.max(memberships) <= 1 && row.int("id.tag") & (1 << 4) == 0 {
                indirect |= file.pointer_blocks(old).any(|hit| hit.owner != old
                    && file.get(hit.owner).is_some_and(|owner| owner.ptr("id.lib") != 0));
                if indirect {
                    let scene_name = self.value(scene.unwrap_or(self.active_scene()?))?.id_name();
                    warnings.push(format!("Cannot delete object '{name}' from scene '{scene_name}', indirectly used objects need at least one user"));
                    continue;
                }
            }
            allowed.push(object);
        }
        self.unlink_object_batch(&allowed, scene).map(|(_, changed)| changed)
    }

    fn unlink_object_batch(&mut self, objects: &[Handle], scene: Option<Handle>) -> Result<(usize, usize)> {
        if objects.is_empty() { return Ok((0, 0)); }
        if let Some(scene) = scene { self.writable(scene)?; }
        let mut unique = HashSet::with_capacity(objects.len());
        for &object in objects { unique.insert(object_target(self, object)?); }
        self.edit(|e| {
            let refs = e.file.id_referrers_to(&unique);
            let mut skip = HashSet::new();
            let mut doomed = Vec::with_capacity(unique.len());
            let mut changed = 0;
            let mut affected = std::collections::BTreeMap::<u64, HashSet<u64>>::new();
            let mut reachable = HashMap::<u64, HashSet<u64>>::new();
            let base = e.file.dna().find("Base");
            let mut local_collections = None;
            let mut memberships = Vec::new();
            let empty = HashSet::new();
            for &old in &unique {
                let hits = refs.get(&old).map_or(&[][..], Vec::as_slice);
                memberships.clear();
                memberships.extend(object_collection_records(e.file, old, hits.iter().copied()));
                let row = e.value(Key::id(old))?;
                let users = row.int("id.us") - i64::from(row.int("id.flag") & 512 != 0);
                let local = if let Some(scene) = scene && users.max(memberships.len() as i64) > 1 {
                    if local_collections.is_none() {
                        let scene = scene_info(e.value(scene.key)?);
                        local_collections = Some(scene.master.map(|master| scene_collections(e, master, &empty))
                            .transpose()?.unwrap_or_default());
                    }
                    local_collections.as_ref()
                } else { None };
                if local.is_none() {
                    let object = Key::id(old);
                    let data = Key::id(e.value(object)?.ptr("data"));
                    if let Ok(value) = e.value(data) && value.field("id.us").is_some() && value.ptr("id.lib") == 0 {
                        let next = value.int("id.us").saturating_sub(1).max(i64::from(value.int("id.flag") & 512 != 0));
                        e.int(data, "id.us", next)?;
                    }
                    clear_view3d_object_links(e, old, hits.iter().copied())?;
                    e.note_object_deleted(old);
                    doomed.push(old);
                }
                let mut unlinked = 0i64;
                for &(collection, link) in &memberships {
                    if local.is_none_or(|local| local.contains(&collection.old)
                        && e.value(collection).is_ok_and(|value| value.ptr("id.lib") == 0 && value.ptr("id.override_library") == 0))
                        && skip.insert((link.owner, link.old))
                    {
                        unlinked += 1;
                        e.unlink(collection, "gobject", link)?;
                        e.delete(link)?;
                        e.note_collection_link_removed(collection, link.old(), old);
                    }
                }
                changed += 1;
                if local.is_some() {
                    if unlinked == 0 { continue; }
                    e.int(Key::id(old), "id.us", row.int("id.us").saturating_sub(unlinked).max(0))?;
                }
                for hit in hits {
                    if hit.meta.code != *b"DATA" || Some(hit.meta.sdna) != base
                        || e.file.id_block_meta(hit.owner).is_none_or(|block| block.code != *b"SC\0\0")
                    { continue; }
                    if local.is_some() {
                        let collections = match reachable.entry(hit.owner) {
                            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                            std::collections::hash_map::Entry::Vacant(entry) => {
                                let scene = scene_info(e.value(Key::id(hit.owner))?);
                                entry.insert(scene.master.map(|master| scene_collections(e, master, &empty))
                                    .transpose()?.unwrap_or_default())
                            }
                        };
                        if memberships.iter().any(|(collection, link)| !skip.contains(&(link.owner, link.old))
                            && collections.contains(&collection.old))
                        { continue; }
                    }
                    affected.entry(hit.owner).or_default().insert(old);
                }
            }
            for (scene, removed) in affected {
                let record = e.value(Key::id(scene))?;
                for base in remove_bases_from_scene(e, &scene_info(record), &removed)? {
                    skip.insert((base.owner, base.old));
                }
            }
            let mut cleared = 0;
            if doomed.len() != unique.len() {
                unique.clear();
                unique.extend(doomed.iter().copied());
            }
            for object in doomed {
                let hits = refs.get(&object).map_or(&[][..], Vec::as_slice);
                cleared += unlink::rewrite_pointers_from(e, object, 0, hits.iter().copied(), |owner, block, _|
                    !unique.contains(&owner) && !skip.contains(&(owner, block)))?;
                e.delete(Key::id(object))?;
            }
            Ok((cleared, changed))
        })
    }

    fn remove_id(&mut self, handle: Handle, do_unlink: bool) -> Result<usize> {
        self.remove_id_impl(handle, do_unlink, false)
    }

    pub(super) fn remove_id_impl(&mut self, handle: Handle, do_unlink: bool, linked: bool) -> Result<usize> {
        if !linked { self.writable(handle)?; }
        let kind = {
            let value = self.value(handle)?;
            Kind::from_type(value.ty())
        };
        if kind == Kind::Object && do_unlink && !linked {
            return self.remove_objects_unlinking(std::slice::from_ref(&handle));
        }
        if handle.key.owner != handle.key.old {
            return Err(ShimError::unsupported(format!(
                "cannot remove embedded {} data",
                kind.sdna()
            )));
        }
        let supported = matches!(
            kind,
            Kind::Scene
                | Kind::Object
                | Kind::Mesh
                | Kind::GreasePencil
                | Kind::Material
                | Kind::ShaderNodeTree
                | Kind::Camera
                | Kind::Light
                | Kind::Collection
                | Kind::Armature
                | Kind::Action
                | Kind::Image
                | Kind::World
                | Kind::Text
                | Kind::Font
                | Kind::Volume
                | Kind::CacheFile
                | Kind::Curves
                | Kind::PointCloud
                | Kind::Library
        );
        if !supported && !apidata::creatable(kind) && !matches!(kind, Kind::Curve | Kind::Curves | Kind::PointCloud | Kind::ParticleSettings | Kind::Mask | Kind::CacheFile | Kind::LineStyle | Kind::Sound | Kind::PaintCurve) {
            return Err(ShimError::unsupported(format!(
                "cannot remove {}",
                kind.sdna()
            )));
        }
        let old = handle.old();
        let key = handle.key;
        let mut replacement_scene = 0u64;
        if matches!(kind, Kind::Scene) {
            let other = self
                .document()
                .ids("SC")
                .map(|sc| sc.old())
                .find(|&sc_old| sc_old != old);
            if let Some(next_sc) = other {
                if self.active_scene().is_ok_and(|a| a.old() == old) {
                    replacement_scene = next_sc;
                }
            } else {
                return Err(fail("cannot remove the last scene"));
            }
        }
        if matches!(kind, Kind::Collection) {
            let file = self.document();
            let is_master = file.pointer_blocks(old)
                .filter(|hit| hit.meta.code == *b"SC\0\0")
                .any(|hit| file.get(hit.owner).is_some_and(|scene| scene.ptr("master_collection") == old));
            if is_master {
                return Err(ShimError::unsupported(
                    "cannot remove a scene master collection",
                ));
            }
        }
        // Blender marks Object.data as never-null for non-empties: unlinking their
        // data must remove the objects, using the same cleanup as explicit deletion.
        if do_unlink && object_type_for_value(self.value(handle)?).is_some() {
            let file = self.document();
            let owners: Vec<_> = file
                .pointer_blocks(old)
                .filter(|hit| hit.meta.code == *b"OB\0\0")
                .filter_map(|hit| file.get(hit.owner))
                .filter(|ob| ob.int("type") != 0 && ob.ptr("data") == old)
                .map(|ob| ob.old())
                .collect();
            if !owners.is_empty() {
                return self.transaction(|engine| {
                    let mut cleared = 0;
                    for owner in owners {
                        let object = engine.handle(Key::id(owner))?;
                        cleared += engine.remove_id_impl(object, true, linked)?;
                    }
                    Ok(cleared + engine.remove_id_impl(handle, true, linked)?)
                });
            }
        }
        self.edit(move |e: &mut Edit<'_>| -> Result<usize> {
            let mut skip_entries: HashSet<(u64, u64)> = HashSet::new();
            if replacement_scene != 0
                && let Some(g_old) = e.file.ids("GLOB").next().map(|g| g.old())
            {
                e.ptr(Key::id(g_old), "curscene", replacement_scene)?;
                let next_vl = e
                    .file
                    .get(replacement_scene)
                    .and_then(|s| s.list("view_layers").next())
                    .map_or(0, |vl| vl.old());
                if e.value(Key::id(g_old))
                    .is_ok_and(|g| g.field("cur_view_layer").is_some())
                {
                    e.ptr(Key::id(g_old), "cur_view_layer", next_vl)?;
                }
                skip_entries.insert((g_old, g_old));
            }
            match kind {
                Kind::Mesh => {
                    if let Ok(mesh_val) = e.value(key) {
                        let key_ptr = mesh_val.ptr("key");
                        if key_ptr != 0 {
                            skip_entries.insert((key_ptr, key_ptr));
                        }
                    }
                }
                Kind::Object => {
                    if let Ok(obj_val) = e.value(key) {
                        let data_ptr = obj_val.ptr("data");
                        if data_ptr != 0 {
                            let data_key = Key::id(data_ptr);
                            if let Ok(data_val) = e.value(data_key)
                                && data_val.field("id.us").is_some()
                            {
                                let min_us = i64::from(data_val.int("id.flag") & 512 != 0);
                                let next_us = data_val.int("id.us").saturating_sub(1).max(min_us);
                                e.int(data_key, "id.us", next_us)?;
                            }
                        }
                    }
                    let link_sdna = e.file.dna().find("CollectionObject");
                    let base_sdna = e.file.dna().find("Base");
                    let mut seen_collections = HashSet::new();
                    let mut seen_scenes = HashSet::new();
                    let mut local_collections = Vec::new();
                    let mut masters = Vec::new();
                    let mut scenes = Vec::new();
                    for hit in e.file.pointer_blocks(old).filter(|hit| hit.meta.code == *b"DATA") {
                        if Some(hit.meta.sdna) == link_sdna
                            && seen_collections.insert(hit.owner)
                            && let Some(owner) = e.file.get(hit.owner)
                        {
                            let code = e.file.id_block_meta(hit.owner).map(|block| block.code);
                            if code == Some(*b"GR\0\0") {
                                local_collections.push(Key::id(hit.owner));
                            } else if code == Some(*b"SC\0\0")
                                && let master = owner.ptr("master_collection")
                                && master != 0
                            {
                                masters.push(Key::data(hit.owner, master));
                            }
                        }
                        if Some(hit.meta.sdna) == base_sdna
                            && seen_scenes.insert(hit.owner)
                            && let Some(owner) = e.file.get(hit.owner)
                            && e.file.id_block_meta(hit.owner).is_some_and(|block| block.code == *b"SC\0\0")
                        {
                            scenes.push(scene_info(owner));
                        }
                    }
                    for collection in local_collections.into_iter().chain(masters) {
                        for link in collection_object_links(e, collection, old)? {
                            e.unlink(collection, "gobject", link)?;
                            e.delete(link)?;
                            e.note_collection_link_removed(collection, link.old(), old);
                            skip_entries.insert((link.owner, link.old));
                        }
                    }
                    let objects = HashSet::from([old]);
                    for scene in scenes {
                        for base in remove_bases_from_scene(e, &scene, &objects)? {
                            skip_entries.insert((base.owner, base.old));
                        }
                    }
                    let file = e.file;
                    clear_view3d_object_links(e, old, file.pointer_blocks(old))?;
                    e.note_object_deleted(old);
                }
                Kind::Collection => {
                    let collections = all_collection_keys(e)?;
                    let mut parent_links = Vec::new();
                    for parent in collections {
                        if parent == key {
                            continue;
                        }
                        for link in collection_child_links(e, parent, old)? {
                            parent_links.push((parent, link));
                        }
                    }

                    let scenes = scene_infos(e)?;
                    let mut lc_removals = Vec::new();
                    for scene in &scenes {
                        if let Some(master) = scene.master {
                            let empty_links: HashSet<Key> = HashSet::new();
                            let empty_removed: HashSet<u64> = HashSet::new();
                            let (reachable, _) =
                                scene_reachable(e, master, &empty_links, &empty_removed)?;
                            if reachable.contains(&old) {
                                let info = collect_coll_info(e, key, &mut Vec::new())?;
                                let mut objects = HashSet::new();
                                coll_info_objects(&info, &mut objects);
                                let removed = HashSet::from([old]);
                                let (_, remaining) =
                                    scene_reachable(e, master, &empty_links, &removed)?;
                                let drop: HashSet<u64> = objects
                                    .into_iter()
                                    .filter(|object| !remaining.contains(object))
                                    .collect();
                                if !drop.is_empty() {
                                    let _ = remove_bases_from_scene(e, scene, &drop)?;
                                }
                            }
                        }
                        for &view_layer in &scene.view_layers {
                            let mut seen = HashSet::new();
                            let roots =
                                lc_tree_from_list(e, view_layer, "layer_collections", &mut seen)?;
                            collect_lc_removals(&roots, old, view_layer, &mut lc_removals);
                        }
                    }

                    for (parent, link) in parent_links {
                        e.unlink(parent, "children", link)?;
                        e.delete(link)?;
                        e.note_collection_child_removed(parent, link.old(), old);
                        skip_entries.insert((link.owner, link.old));
                    }
                    let mut removed_lcs = HashSet::new();
                    remove_lc_removals(e, &lc_removals, &mut removed_lcs)?;
                    clear_removed_active_collections(e, &scenes, &removed_lcs)?;
                    for lc in &removed_lcs {
                        skip_entries.insert((lc.owner, lc.old));
                    }
                }
                _ => {}
            }

            let cleared = if do_unlink {
                unlink::clear_pointers(e, old, &skip_entries)?
            } else {
                if let Some((reference, material_slot)) = find_pointer_reference(e, old, key.owner, &skip_entries)? {
                    if material_slot && kind == Kind::Material {
                        return Err(fail(format!("cannot remove material: still used by {reference}")));
                    }
                    return Err(fail(format!(
                        "cannot remove {}: still referenced by {reference}",
                        kind.sdna()
                    )));
                }
                0
            };
            if matches!(kind, Kind::Mesh)
                && let Ok(mesh_val) = e.value(key)
            {
                let key_ptr = mesh_val.ptr("key");
                if key_ptr != 0 {
                    let shape_key = Key::id(key_ptr);
                    if e.value(shape_key).is_ok() {
                        e.delete(shape_key)?;
                    }
                }
            }
            if matches!(kind, Kind::Collection) {
                e.note_collection_deleted(key);
            }
            e.delete(key)?;
            Ok(cleared)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_count(engine: &NativeEngine, master: Handle) -> usize {
        engine.value(master).unwrap().list("gobject").count()
    }

    fn master_handle(engine: &NativeEngine) -> Handle {
        let scene = engine.active_scene().unwrap();
        engine.ptr(scene, "master_collection").unwrap().unwrap()
    }

    #[test]
    fn duplicate_link_plan_preserves_serialized_object_and_base_order() -> Result<()> {
        let mut original = NativeEngine::new()?;
        let first = master_handle(&original);
        let second = original.create(Kind::Collection, "Also linked")?;
        original.link_child(first, second)?;
        let object = original.create(Kind::Object, "Another object")?;
        original.link_object(first, object)?;
        original.link_object(second, object)?;
        let bytes = original.exact_save().to_vec();

        let mut reference = NativeEngine::from_bytes(&bytes)?;
        let mut bulk = NativeEngine::from_bytes(&bytes)?;
        let sources = |engine: &NativeEngine| engine.collection_items(engine.active_scene()?, "objects");
        for source in sources(&reference)? {
            let copy = reference.copy_id(source)?;
            for collection in reference.object_collections(source)? {
                reference.link_object(collection, copy)?;
            }
        }
        let objects = sources(&bulk)?;
        bulk.duplicate_objects(&objects, true)?;
        assert_eq!(bulk.exact_save(), reference.exact_save());
        Ok(())
    }

    #[test]
    fn remap_and_unlink_rewrite_only_declared_material_slots() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let mesh = engine.create(Kind::Mesh, "Slotted")?;
        let old = engine.create(Kind::Material, "Original")?;
        let new = engine.create(Kind::Material, "Replacement")?;
        let array = engine.edit(|edit| {
            let bytes: Vec<_> = [old.old(); 3].into_iter().flat_map(u64::to_le_bytes).collect();
            let array = edit.raw(mesh.old(), &bytes)?;
            edit.ptr(mesh.key, "mat", array.old())?;
            edit.int(mesh.key, "totcol", 2)?;
            Ok(array.old())
        })?;
        assert!(engine.remove_id(old, false).is_err());
        engine.edit(|edit| {
            edit.int(mesh.key, "totcol", 1)?;
            assert_eq!(unlink::rewrite_pointers(edit, old.old(), new.old(), |_, _, _| true)?, 1);
            edit.int(mesh.key, "totcol", 2)
        })?;
        assert_eq!(engine.document().id_material_pointers(mesh.old()).collect::<Vec<_>>(), [new.old(), old.old()]);
        let count = engine.edit(|edit| unlink::rewrite_pointers(edit, old.old(), new.old(), |_, _, _| true))?;
        assert_eq!(count, 1);
        assert_eq!(engine.document().id_material_pointers(mesh.old()).collect::<Vec<_>>(), [new.old(); 2]);
        assert_eq!(engine.remove_id(old, false)?, 0);
        assert_eq!(engine.remove_id(new, true)?, 2);
        let mesh = engine.document().get(mesh.old()).unwrap();
        assert_eq!(mesh.local_payload(array).unwrap()[16..], old.old().to_le_bytes());
        assert_eq!(mesh.local_payload(array).unwrap()[..16], [0; 16]);
        Ok(())
    }

    #[test]
    fn creates_ids_with_type_defaults_and_unique_names() {
        let mut engine = NativeEngine::new().unwrap();

        let mesh = engine.create(Kind::Mesh, "Cube").unwrap();
        let mesh_value = engine.value(mesh).unwrap();
        assert_eq!(mesh_value.ty(), "Mesh");
        assert_eq!(mesh_value.id_name(), "Cube");
        assert_eq!(mesh_value.floats::<3>("size"), [1.0, 1.0, 1.0]);
        assert_eq!(mesh_value.int("act_face"), -1);

        let second = engine.create(Kind::Mesh, "Cube").unwrap();
        assert_ne!(
            engine.value(mesh).unwrap().id_name(),
            engine.value(second).unwrap().id_name()
        );
        assert!(engine.value(second).unwrap().id_name().starts_with("Cube"));

        let material = engine.create(Kind::Material, "Paint").unwrap();
        let value = engine.value(material).unwrap();
        assert_eq!(value.ty(), "Material");
        assert!((value.float("roughness") - 0.4).abs() < 1e-6);
        assert!((value.float("r") - 0.8).abs() < 1e-6);
        assert!((value.float("g") - 0.8).abs() < 1e-6);
        assert!((value.float("b") - 0.8).abs() < 1e-6);

        let camera = engine.create(Kind::Camera, "Lens").unwrap();
        let value = engine.value(camera).unwrap();
        assert_eq!(value.ty(), "Camera");
        assert!((value.float("lens") - 50.0).abs() < 1e-6);
        assert!((value.float("sensor_x") - 36.0).abs() < 1e-6);

        let light = engine.create(Kind::Light, "Key").unwrap();
        let value = engine.value(light).unwrap();
        assert_eq!(value.ty(), "Lamp");
        assert!((value.float("energy_new") - 10.0).abs() < 1e-6);
        assert!((value.float("r") - 1.0).abs() < 1e-6);

        let world = engine.create(Kind::World, "Backdrop").unwrap();
        assert_eq!(engine.value(world).unwrap().ty(), "World");

        let tree = engine.create(Kind::ShaderNodeTree, "Nodes").unwrap();
        assert_eq!(engine.value(tree).unwrap().ty(), "bNodeTree");

        let collection = engine.create(Kind::Collection, "Props").unwrap();
        assert_eq!(engine.value(collection).unwrap().ty(), "Collection");

        let image = engine.create(Kind::Image, "Texture").unwrap();
        let value = engine.value(image).unwrap();
        assert_eq!(value.ty(), "Image");
        assert_eq!(value.int("gen_x"), 1024);
        let mut tiles = value.list("tiles");
        let tile = tiles.next().unwrap();
        assert_eq!(tile.int("tile_number"), 1001);
        assert_eq!(tile.int("gen_x"), 1024);
        assert_eq!(tile.int("gen_y"), 1024);
        assert_eq!(tile.int("gen_type"), 1);
        assert!(tiles.next().is_none());
        drop(tiles);

        let text = engine.create(Kind::Text, "Notes").unwrap();
        assert_eq!(engine.value(text).unwrap().ty(), "Text");

        assert!(engine.create(Kind::Node, "Nope").is_err());
        assert!(engine.create(Kind::FCurve, "Curve").is_err());
    }

    #[test]
    fn create_object_assigns_data_type_and_links_to_scene() {
        let mut engine = NativeEngine::new().unwrap();
        let master = master_handle(&engine);
        let before = base_count(&engine, master);
        let mesh = engine.create(Kind::Mesh, "Body").unwrap();
        let object = engine.create_object("Body Object", Some(mesh)).unwrap();

        let value = engine.value(object).unwrap();
        assert_eq!(value.ty(), "Object");
        assert_eq!(value.id_name(), "Body Object");
        assert_eq!(value.int("type"), 1);
        assert_eq!(value.ptr("data"), mesh.old());
        assert_eq!(value.floats::<3>("size"), [1.0, 1.0, 1.0]);

        let collection = engine.value(master).unwrap();
        let links: Vec<_> = collection
            .list("gobject")
            .filter(|link| link.ptr("ob") == object.old())
            .collect();
        assert_eq!(links.len(), 1);
        assert_eq!(base_count(&engine, master), before + 1);

        let scene = engine.value(engine.active_scene().unwrap()).unwrap();
        let layer = scene.list("view_layers").next().unwrap();
        assert!(
            layer
                .list("object_bases")
                .any(|base| base.ptr("object") == object.old())
        );

        assert!(engine.remove(mesh).is_err());
        engine.unlink_object(master, object).unwrap();
        assert!(
            !engine
                .value(master)
                .unwrap()
                .list("gobject")
                .any(|link| link.ptr("ob") == object.old())
        );
        assert!(engine.remove(object).is_ok());
        assert!(engine.remove(mesh).is_ok());
        assert!(engine.find(Kind::Mesh, "Body").is_err());
    }

    #[test]
    fn create_object_without_data_is_empty_and_remove_unlinks_membership() {
        let mut engine = NativeEngine::new().unwrap();
        let master = master_handle(&engine);
        let object = engine.create_object("Empty", None).unwrap();
        let value = engine.value(object).unwrap();
        assert_eq!(value.int("type"), 0);
        assert_eq!(value.ptr("data"), 0);

        let scene = engine.active_scene().unwrap();
        let layer = engine
            .value(scene)
            .unwrap()
            .list("view_layers")
            .next()
            .unwrap();
        assert!(
            layer
                .list("object_bases")
                .any(|base| base.ptr("object") == object.old())
        );

        engine.remove(object).unwrap();
        let layer = engine
            .value(scene)
            .unwrap()
            .list("view_layers")
            .next()
            .unwrap();
        assert!(
            !layer
                .list("object_bases")
                .any(|base| base.ptr("object") == object.old())
        );
        assert!(
            !engine
                .value(master)
                .unwrap()
                .list("gobject")
                .any(|link| link.ptr("ob") == object.old())
        );
    }

    #[test]
    fn collection_tree_links_children_and_rejects_cycles() {
        let mut engine = NativeEngine::new().unwrap();
        let master = master_handle(&engine);
        let parent = engine.create(Kind::Collection, "Parent").unwrap();
        let child = engine.create(Kind::Collection, "Child").unwrap();
        let leaf = engine.create(Kind::Collection, "Leaf").unwrap();

        engine.link_child(master, parent).unwrap();
        engine.link_child(parent, child).unwrap();
        engine.link_child(child, leaf).unwrap();

        assert!(
            engine
                .value(master)
                .unwrap()
                .list("children")
                .any(|link| link.ptr("collection") == parent.old())
        );
        assert!(
            engine
                .value(parent)
                .unwrap()
                .list("children")
                .any(|link| link.ptr("collection") == child.old())
        );
        let scene = engine.value(engine.active_scene().unwrap()).unwrap();
        let view_layer = scene.list("view_layers").next().unwrap();
        let root = view_layer.list("layer_collections").next().unwrap();
        let parent_lc = root
            .list("layer_collections")
            .find(|lc| lc.ptr("collection") == parent.old())
            .unwrap();
        let child_lc = parent_lc
            .list("layer_collections")
            .find(|lc| lc.ptr("collection") == child.old())
            .unwrap();
        assert!(
            child_lc
                .list("layer_collections")
                .any(|lc| lc.ptr("collection") == leaf.old())
        );

        assert!(engine.link_child(master, parent).is_err());
        assert!(engine.link_child(child, parent).is_err());
        assert!(engine.link_child(leaf, master).is_err());
        assert!(engine.link_child(parent, parent).is_err());

        engine.unlink_child(parent, child).unwrap();
        assert!(
            !engine
                .value(parent)
                .unwrap()
                .list("children")
                .any(|link| link.ptr("collection") == child.old())
        );
        assert!(engine.unlink_child(parent, child).is_err());

        engine.link_child(parent, child).unwrap();
        engine.remove(parent).unwrap();
        assert!(
            !engine
                .value(master)
                .unwrap()
                .list("children")
                .any(|link| link.ptr("collection") == parent.old())
        );
        assert!(engine.value(child).is_ok());
    }

    #[test]
    fn linked_objects_gain_bases_and_lose_them_when_collection_unlinks() {
        let mut engine = NativeEngine::new().unwrap();
        let master = master_handle(&engine);
        let collection = engine.create(Kind::Collection, "Props").unwrap();
        engine.link_child(master, collection).unwrap();
        let object = engine.create(Kind::Object, "Prop").unwrap();

        engine.link_object(collection, object).unwrap();
        let scene = engine.active_scene().unwrap();
        let layer = engine
            .value(scene)
            .unwrap()
            .list("view_layers")
            .next()
            .unwrap();
        assert!(
            layer
                .list("object_bases")
                .any(|base| base.ptr("object") == object.old())
        );

        engine.unlink_child(master, collection).unwrap();
        let layer = engine
            .value(scene)
            .unwrap()
            .list("view_layers")
            .next()
            .unwrap();
        assert!(
            !layer
                .list("object_bases")
                .any(|base| base.ptr("object") == object.old())
        );
        assert!(
            engine
                .value(collection)
                .unwrap()
                .list("gobject")
                .any(|link| link.ptr("ob") == object.old())
        );

        engine.remove(collection).unwrap();
        engine.remove(object).unwrap();
    }

    #[test]
    fn image_creation_uses_generated_source_enum() {
        let mut engine = NativeEngine::new().unwrap();
        let image = engine.create(Kind::Image, "Texture").unwrap();
        let value = engine.value(image).unwrap();
        assert_eq!(value.ty(), "Image");
        assert_eq!(value.int("source"), 4);
        let tiles: Vec<_> = value.list("tiles").map(|t| t.int("tile_number")).collect();
        assert_eq!(tiles, [1001]);
    }

    #[test]
    fn repairs_missing_image_stereo_format_on_open_and_resave() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let legacy = dir.path().join("legacy.blend");
        let saved = dir.path().join("saved.blend");

        let mut engine = NativeEngine::new()?;
        let image = engine.create(Kind::Image, "Texture")?;
        let frame = engine.value(image)?.follow("stereo3d_format").unwrap();
        assert_eq!(frame.ty(), "Stereo3dFormat");
        let frame = Key::data(image.key.old, frame.old());
        let existing = engine.create(Kind::Image, "Existing")?;
        let existing_format = engine.value(existing)?.ptr("stereo3d_format");
        engine.edit(|e| {
            e.ptr(image.key, "stereo3d_format", 0)?;
            e.delete(frame)
        })?;

        // Preserve a compressed legacy file's bytes until the open migration.
        engine.file_save(&legacy, true, true)?;
        let mut opened = NativeEngine::open(&legacy)?;
        opened.save(&saved)?;
        let file = Blend::from_reader(std::fs::File::open(saved)?, usize::MAX)?;
        let lookup = |name| file.ids("IM").find(|value| value.id_name() == name).unwrap();
        assert_eq!(lookup("Texture").follow("stereo3d_format").unwrap().ty(), "Stereo3dFormat");
        assert_eq!(lookup("Existing").ptr("stereo3d_format"), existing_format);
        Ok(())
    }

    #[test]
    fn scene_creation_has_runtime_defaults_and_master_collection() {
        let mut engine = NativeEngine::new().unwrap();
        let scene = engine.create(Kind::Scene, "Second").unwrap();
        let value = engine.value(scene).unwrap();
        assert_eq!(value.ty(), "Scene");
        assert_eq!(value.field("r.sfra").unwrap().int(""), 1);
        assert_eq!(value.field("r.efra").unwrap().int(""), 250);
        assert_eq!(value.field("r.cfra").unwrap().int(""), 1);
        assert_eq!(value.int("simulation_frame_start"), 1);
        assert_eq!(value.int("simulation_frame_end"), 250);
        assert!(engine.ptr(scene, "world").unwrap().is_none());

        let master = engine.ptr(scene, "master_collection").unwrap().unwrap();
        assert_eq!(engine.value(master).unwrap().ty(), "Collection");
        assert_eq!(engine.value(scene).unwrap().list("view_layers").count(), 1);

        let active = engine.active_scene().unwrap();
        assert!(engine.remove(active).is_err());
        assert!(engine.remove(scene).is_ok());
        assert!(engine.find(Kind::Scene, "Second").is_err());
    }
}
