//! Only owned, evaluated data crosses the actor boundary. Never retain engine
//! handles between requests or switch frames, visibility or modifier settings.
use ba_blend::scene::ObjectType;
use ba_core::dom::NativeEngine;
use ba_protocol::watch::{CHUNK, SCHEMA, TOTAL};
use glam::{Mat4, Vec3};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// These transport-only reads are not registered commands. Only Never
/// operations can be routed to the observation mailbox.
pub fn scene_write(method: &str) -> Option<ba_spec::schema::SceneWrite> {
    use ba_spec::schema::SceneWrite;
    ba_protocol::watch::method(method).then_some(
        if matches!(
            method,
            "ext.invoke" | "scene.set_frame" | "anim.keys.edit"
        ) {
            SceneWrite::Always
        } else {
            SceneWrite::Never
        },
    )
}

#[derive(Default)]
pub struct Snapshot {
    pub scene: Value,
    pub objects: BTreeMap<String, Value>,
    pub meshes: BTreeMap<String, Arc<Vec<u8>>>,
    pub outliner: Arc<Vec<Value>>,
    pub rigid: BTreeMap<String, RigidStamp>,
    pub local_animation: bool,
}

/// The last *published* snapshot is owned by the consumers. Keep a weak
/// reference so an idle actor never pins a scene's binary payloads.
#[derive(Default)]
pub struct Playback {
    previous: std::sync::Weak<Snapshot>,
    geometry_epoch: u64,
    frame_changed: bool,
}

impl Playback {
    /// Call before entering any other command, even if it fails or rolls
    /// back. Restoring a file can replace IDs without changing their names.
    pub fn invalidate(&mut self) {
        self.geometry_epoch = self.geometry_epoch.wrapping_add(1);
        self.previous = Default::default();
    }

    pub fn frame_changed(&mut self) {
        self.frame_changed = true;
    }

    pub fn sample(&mut self, engine: &NativeEngine) -> Result<Arc<Snapshot>, String> {
        let previous = self.previous.upgrade();
        if !self.frame_changed
            && let Some(scene) = previous
        {
            return Ok(scene);
        }
        let scene = Arc::new(capture_after(engine, previous.as_deref(), self.geometry_epoch)?);
        self.previous = Arc::downgrade(&scene);
        self.frame_changed = false;
        Ok(scene)
    }
}

/// Identifies an object's evaluated geometry within one edit generation.
#[derive(PartialEq, Eq)]
pub struct RigidStamp {
    epoch: u64,
    geometry: [u8; 16],
    vertices: usize,
    triangles: usize,
}

fn has_animation(id: ba_blend::Value<'_>) -> bool {
    id.follow("adt").is_some_and(|data| {
        data.ptr("action") != 0
            || data.list("drivers").next().is_some()
            || data.list("nla_tracks").next().is_some()
    })
}

/// Deforming meshes can keep the same evaluated geometry id, vertex and
/// triangle counts across frames; never cache their bytes as rigid.
fn rigid_mesh(ob: ba_blend::Value<'_>) -> bool {
    let Some(data) = ob.follow("data") else {
        return false;
    };
    if data.ptr("key") != 0 || has_animation(data) {
        return false;
    }
    !ob.list("modifiers").any(|md| {
        let mode = md.int("modifier.mode") as u32;
        mode & 1 != 0 && mode & (1 << 31) == 0
    })
}

pub fn decode_entity_name(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 8 {
        return None;
    }
    let count = u32::from_le_bytes(bytes[0..4].try_into().ok()?);
    let len = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
    if count != 1 || len != bytes.len() - 8 {
        return None;
    }
    std::str::from_utf8(&bytes[8..]).ok().map(str::to_owned)
}

pub fn affine_to_mat4(a: &[f32; 12]) -> Mat4 {
    Mat4::from_cols_array(&[
        a[0], a[4], a[8], 0.0, a[1], a[5], a[9], 0.0, a[2], a[6], a[10], 0.0, a[3], a[7], a[11],
        1.0,
    ])
}

/// Mark triangulated edges that belong to the original polygon rings.
pub fn triangle_edge_masks(
    mesh: &ba_core::dom::eval::EvaluatedMesh,
    authored: Option<&ba_blend::mesh::Mesh>,
) -> Vec<u8> {
    triangle_edge_masks_from(mesh.positions.iter().copied(), mesh.triangles.iter().copied(), authored)
}

pub(super) fn triangle_edge_masks_from(
    positions: impl ExactSizeIterator<Item = [f32; 3]>,
    triangles: impl ExactSizeIterator<Item = [u32; 3]>,
    authored: Option<&ba_blend::mesh::Mesh>,
) -> Vec<u8> {
    let t = triangles.len();
    let Some(auth) = authored else {
        return vec![0b111; t];
    };
    let n_faces = auth.face_offsets.len().saturating_sub(1);
    if n_faces == 0 || auth.positions.is_empty() {
        return vec![0b111; t];
    }
    let n = auth.positions.len();
    let v_map = if n == positions.len() {
        None
    } else {
        let mut by_pos = std::collections::HashMap::with_capacity(n);
        for (idx, p) in auth.positions.iter().enumerate() {
            if by_pos.insert(p.map(f32::to_bits), idx).is_some() {
                return vec![0b111; t];
            }
        }
        let Some(map) = positions.map(|p| by_pos.get(&p.map(f32::to_bits)).copied()).collect::<Option<Vec<_>>>() else {
            return vec![0b111; t];
        };
        Some(map)
    };
    let polygon = |face: usize| {
        let start = auth.face_offsets[face].max(0) as usize;
        let end = (auth.face_offsets[face + 1].max(0) as usize).min(auth.corner_verts.len());
        &auth.corner_verts[start..end]
    };
    // One offset table and one flat incidence array, with the original face order.
    let mut offsets = vec![0usize; n + 1];
    for fi in 0..n_faces {
        for &vertex in polygon(fi) {
            if (vertex as usize) < n { offsets[vertex as usize] += 1; }
        }
    }
    let mut end = 0;
    for count in &mut offsets {
        end += *count;
        *count = end;
    }
    let mut faces = vec![0u32; end];
    for fi in (0..n_faces).rev() {
        for &vertex in polygon(fi) {
            let vi = vertex as usize;
            if vi < n {
                offsets[vi] -= 1;
                faces[offsets[vi]] = fi as u32;
            }
        }
    }
    triangles.map(|tri| {
        let [a, b, c] = tri.map(|index| v_map.as_ref().map_or(index as usize, |map| map[index as usize]));
        let Some(ring) = faces[offsets[a]..offsets[a + 1]].iter().copied().map(|face| polygon(face as usize))
            .find(|ring| ring.contains(&(b as i32)) && ring.contains(&(c as i32))) else { return 0b111 };
        let [a, b, c] = [a as i32, b as i32, c as i32];
        let mut mask = 0u8;
        let mut prev = *ring.last().unwrap();
        for &cur in ring {
            let p = prev.min(cur);
            let q = prev.max(cur);
            if p == a.min(b) && q == a.max(b) { mask |= 1; }
            if p == b.min(c) && q == b.max(c) { mask |= 2; }
            if p == c.min(a) && q == c.max(a) { mask |= 4; }
            prev = cur;
        }
        mask
    }).collect()
}
pub(super) fn encode_geometry(
    mesh: &ba_core::dom::eval::EvaluatedMesh,
    authored: Option<&ba_blend::mesh::Mesh>,
) -> Result<Vec<u8>, String> {
    let v = mesh.positions.len();
    let t = mesh.triangles.len();
    if v > CHUNK / 24 || t > CHUNK / 13 || 8 + 24 * v + 13 * t > CHUNK {
        return Err("mesh too large".into());
    }
    let mut normals = if !mesh.corner_normals && mesh.normals.len() == v {
        mesh.normals.clone()
    } else {
        vec![[0.0f32; 3]; v]
    };
    if mesh.corner_normals || mesh.normals.len() != v {
        for &[ia, ib, ic] in &mesh.triangles {
            let (Some(&pa), Some(&pb), Some(&pc)) = (
                mesh.positions.get(ia as usize),
                mesh.positions.get(ib as usize),
                mesh.positions.get(ic as usize),
            ) else {
                return Err("invalid index".into());
            };
            let n = (Vec3::from(pb) - Vec3::from(pa)).cross(Vec3::from(pc) - Vec3::from(pa));
            for idx in [ia as usize, ib as usize, ic as usize] {
                normals[idx][0] += n.x;
                normals[idx][1] += n.y;
                normals[idx][2] += n.z;
            }
        }
        for n in &mut normals {
            let unit = Vec3::from(*n).normalize_or_zero();
            *n = if unit.length_squared() > 0.0 {
                unit.to_array()
            } else {
                [0.0, 0.0, 1.0]
            };
        }
    }

    let mut bytes = Vec::with_capacity(8 + 24 * v + 13 * t);
    bytes.extend_from_slice(&(v as u32).to_le_bytes());
    bytes.extend_from_slice(&(t as u32).to_le_bytes());
    for p in &mesh.positions {
        for f in p {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
    }
    for n in &normals {
        for f in n {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
    }
    for &[a, b, c] in &mesh.triangles {
        if a as usize >= v || b as usize >= v || c as usize >= v {
            return Err("invalid index".into());
        }
        bytes.extend_from_slice(&a.to_le_bytes());
        bytes.extend_from_slice(&b.to_le_bytes());
        bytes.extend_from_slice(&c.to_le_bytes());
    }
    bytes.extend_from_slice(&triangle_edge_masks(mesh, authored));
    Ok(bytes)
}

/// Record a direct transport-level scene mutation on `SessionState`.
pub fn mark_scene_write(state: &mut crate::SessionState) {
    state.producer_generation = state.producer_generation.wrapping_add(1);
    state.dirty = true;
    state.command_count += 1;
}

/// Apply a transport frame edit on the same actor as scene commands.
pub fn set_frame(
    engine: &mut NativeEngine,
    state: &mut crate::SessionState,
    frame: i32,
) -> Result<(), ba_protocol::CommandError> {
    engine.scene_set_frame(frame).map_err(|e| e.command_error())?;
    mark_scene_write(state);
    Ok(())
}

pub fn capture(engine: &NativeEngine) -> Result<Snapshot, String> {
    capture_after(engine, None, 0)
}

pub fn evaluated_cameras(
    graph: &ba_scene_graph::Snapshot,
) -> BTreeMap<String, ba_scene_graph::Camera> {
    let mut out = BTreeMap::new();
    for id in ba_core::scene::ids(graph, graph.root_record().cameras) {
        if let Some(cam) = graph.camera(id)
            && let Some(entity) = graph.entity(cam.entity)
            && let Some(raw) = graph.bytes(entity.name)
            && let Some(name) = decode_entity_name(raw)
        {
            out.insert(name, cam);
        }
    }
    out
}

fn object_label(ob: ba_blend::Value<'_>) -> String {
    let name = ob.id_name();
    let Some(lib) = ob.follow("id.lib") else {
        return name.to_owned();
    };
    let path = if lib.field("filepath").is_some() { "filepath" } else { "name" };
    format!("{name} ({})", lib.string(path))
}

pub fn collection_memberships(file: &ba_blend::Blend<'_>, root_old: u64) -> BTreeMap<String, Vec<String>> {
    memberships(file, root_old, |ob| ob.id_name().to_owned())
}

fn memberships(
    file: &ba_blend::Blend<'_>,
    root_old: u64,
    name: impl Fn(ba_blend::Value<'_>) -> String,
) -> BTreeMap<String, Vec<String>> {
    let mut by_object = BTreeMap::<String, Vec<String>>::new();
    let mut seen = BTreeSet::new();
    let mut stack = Vec::new();
    if root_old != 0 {
        stack.push(root_old);
    }
    while let Some(addr) = stack.pop() {
        if !seen.insert(addr) {
            continue;
        }
        let Some(col) = file.get(addr) else {
            continue;
        };
        let col_name = col.id_name().to_owned();
        for item in col.list("gobject") {
            if let Some(ob) = item.follow("ob") {
                by_object
                    .entry(name(ob))
                    .or_default()
                    .push(col_name.clone());
            }
        }
        for child in col.list("children") {
            let next = child.ptr("collection");
            if next != 0 {
                stack.push(next);
            }
        }
    }
    by_object
}

fn check_fluid_proxies(file: &ba_blend::Blend<'_>, scene: ba_blend::Value<'_>) -> Result<(), String> {
    let proxies: BTreeSet<u64> = file.ids("OB").filter(|ob| {
        ob.follow("id.properties").is_some_and(|props| {
            props.list("data.group").any(|prop| {
                super::source::CACHE_PATH_KEYS.contains(&prop.string("name"))
                    && prop.data("data.pointer").and_then(|bytes| bytes.first())
                        .is_some_and(|&byte| byte != 0)
            })
        })
    }).map(|ob| ob.old()).collect();
    if proxies.is_empty() {
        return Ok(());
    }
    let mut seen = BTreeSet::new();
    let mut stack = vec![scene.ptr("master_collection")];
    while let Some(old) = stack.pop() {
        if old == 0 || !seen.insert(old) {
            continue;
        }
        let Some(id) = file.get(old) else { continue };
        match id.ty() {
            "Collection" => {
                stack.extend(id.list("gobject").map(|member| member.ptr("ob")));
                stack.extend(id.list("children").map(|child| child.ptr("collection")));
            }
            "Object" => {
                if proxies.contains(&old) {
                    return Err(format!("unbound fluid proxy '{}'", id.id_name()));
                }
                if let Some(ob) = file.object(old) {
                    stack.push(ob.instance_collection);
                    stack.extend(ob.modifiers.iter().filter(|m| m.show_viewport).filter_map(|m| m.target));
                }
                stack.extend(id.list("modifiers")
                    .filter(|modifier| modifier.int("modifier.mode") & 1 != 0)
                    .map(|modifier| modifier.ptr("collection")));
            }
            _ => {}
        }
    }
    Ok(())
}

fn capture_after(
    engine: &NativeEngine,
    previous: Option<&Snapshot>,
    epoch: u64,
) -> Result<Snapshot, String> {
    let file = engine.document();
    let scene_handle = engine.active_scene().map_err(|e| e.to_string())?;
    let scene = engine.value(scene_handle).map_err(|e| e.to_string())?;
    check_fluid_proxies(file, scene)?;
    let (graph, polygons) = engine.viewport_geometry().map_err(|e| e.to_string())?;

    let frame = scene.int("r.cfra") as i32;
    let frame_start = scene.int("r.sfra") as i32;
    let frame_end = scene.int("r.efra") as i32;
    let fps_num = f64::from(scene.int("r.frs_sec").max(1) as i32);
    let fps_base = {
        let b = f64::from(scene.float("r.frs_sec_base"));
        if b.is_finite() && b > 0.0 { b } else { 1.0 }
    };
    let fps = fps_num / fps_base;
    let res_x = f64::from(scene.int("r.xsch").max(1) as i32);
    let res_y = f64::from(scene.int("r.ysch").max(1) as i32);
    let asp_x = {
        let v = f64::from(scene.float("r.xasp"));
        if v.is_finite() && v > 0.0 { v } else { 1.0 }
    };
    let asp_y = {
        let v = f64::from(scene.float("r.yasp"));
        if v.is_finite() && v > 0.0 { v } else { 1.0 }
    };
    let aspect = (res_x * asp_x) / (res_y * asp_y);

    let active_camera_name = scene
        .follow("camera")
        .map(object_label)
        .filter(|s| !s.is_empty());

    let mut out = Snapshot::default();
    let mut membership = memberships(file, scene.ptr("master_collection"), object_label);
    let mut entries = Vec::new();
    for ob in file.ids("OB") {
        let name = object_label(ob);
        if !membership.contains_key(&name) {
            continue;
        }
        let kind = ObjectType::from_raw(ob.int("type") as i16)
            .as_str()
            .to_owned();
        entries.push((ob.old(), kind, name));
    }
    if entries.len() > 32_768 {
        return Err("too many objects".into());
    }

    let previous = previous.filter(|old| {
        old.outliner.len() == entries.len()
            && old
                .outliner
                .iter()
                .zip(&entries)
                .all(|(row, (_, kind, name))| row["name"] == *name && row["object_type"] == *kind)
    });

    out.local_animation = !engine.has_foreign_modifier_animation();
    out.outliner = if let Some(old) = previous {
        old.outliner.clone()
    } else {
        let mut rows = Vec::with_capacity(entries.len());
        for &(addr, ref kind, ref name) in &entries {
            let parent = file
                .get(addr)
                .and_then(|ob| ob.follow("parent"))
                .map(object_label);
            let collections = membership.remove(name).unwrap_or_default();
            rows.push(json!({
                "name": name,
                "object_type": kind,
                "parent": parent,
                "collections": collections,
            }));
        }
        Arc::new(rows)
    };

    let world_for = |addr: u64| -> Mat4 {
        if let Some(entity) = graph.entity(engine.object_entity_key(addr)) {
            return affine_to_mat4(&entity.transform);
        }
        file.object_world(addr)
            .map(|m| Mat4::from_cols_array_2d(&m))
            .unwrap_or(Mat4::IDENTITY)
    };

    let eval_cameras = evaluated_cameras(&graph);
    let mut active_camera = Value::Null;
    let mut cameras = Vec::new();
    for &(addr, ref kind, ref name) in &entries {
        if kind != "CAMERA" {
            continue;
        }
        let Some(ob) = file.get(addr) else { continue };
        let Some(data) = ob.follow("data") else {
            continue;
        };
        let world = world_for(addr);
        let eval = eval_cameras.get(name.as_str());
        let lens = f64::from(eval.map_or_else(|| data.float("lens"), |c| c.lens_mm)).max(1.0);
        let sensor_w =
            f64::from(eval.map_or_else(|| data.float("sensor_x"), |c| c.sensor_x_mm)).max(1.0);
        let ortho_scale =
            f64::from(eval.map_or_else(|| data.float("ortho_scale"), |c| c.ortho_scale)).max(1e-6);
        let is_ortho = eval.map_or_else(|| data.int("type") == 1, |c| c.projection == 2);
        let clip_start = f64::from(eval.map_or_else(|| data.float("clipsta"), |c| c.near)).max(1e-6);
        let clip_end = f64::from(eval.map_or_else(|| data.float("clipend"), |c| c.far))
            .max(clip_start + 1.0);
        let is_active = active_camera_name.as_deref() == Some(name.as_str());
        if is_active {
            active_camera = json!({
                "name": name,
                "lens_mm": lens,
                "aspect": aspect,
                "location": world.w_axis.truncate().to_array(),
                "matrix_world": world.to_cols_array(),
            });
        }
        cameras.push(json!({
            "name": name,
            "is_active": is_active,
            "matrix_world": world.to_cols_array(),
            "lens_mm": lens,
            "sensor_width_mm": sensor_w,
            "ortho_scale": ortho_scale,
            "is_ortho": is_ortho,
            "clip_start": clip_start,
            "clip_end": clip_end,
        }));
    }

    out.scene = json!({
        "camera": active_camera,
        "cameras": cameras,
        "frame": frame,
        "frame_start": frame_start,
        "frame_end": frame_end,
        "fps": fps,
        "blend_path": engine.file_path(),
    });

    let evaluated = ba_core::dom::eval::evaluated_meshes(&graph).map_err(|e| e.to_string())?;
    let eval_by_entity: BTreeMap<_, _> = evaluated.iter().map(|m| (m.entity, m)).collect();
    let mut by_geometry = BTreeMap::<[u8; 16], String>::new();
    let mut total = 0usize;

    for ((addr, kind, name), row) in entries.into_iter().zip(out.outliner.iter()) {
        if kind != "MESH" {
            continue;
        }
        let Some(ob) = file.get(addr) else { continue };
        let vis_flag = if ob.field("visibility_flag").is_some() {
            ob.int("visibility_flag")
        } else {
            ob.int("restrictflag")
        };
        if vis_flag & (1 | 4) != 0 {
            continue;
        }
        // dt: 1=BOUNDS, 2=WIRE, 3=SOLID, 5=TEXTURED
        if matches!(ob.int("dt"), 1 | 2) {
            continue;
        }
        let Some(&mesh) = eval_by_entity.get(&engine.object_entity_key(addr)) else {
            continue;
        };
        if mesh.visibility == 0 || mesh.positions.is_empty() || mesh.triangles.is_empty() {
            continue;
        }
        let stamp = (out.local_animation && rigid_mesh(ob)).then_some(RigidStamp {
            epoch,
            geometry: mesh.geometry,
            vertices: mesh.positions.len(),
            triangles: mesh.triangles.len(),
        });
        let hash = if let Some(hash) = by_geometry.get(&mesh.geometry) {
            hash.clone()
        } else {
            let prior = previous.and_then(|old| {
                let hash = old.objects.get(&name)?["mesh_hash"].as_str()?;
                Some((hash, old.meshes.get(hash)?, old.rigid.get(&name)))
            });
            let (hash, bytes) = match prior {
                Some((hash, bytes, Some(old))) if stamp.as_ref() == Some(old) => {
                    (hash.to_owned(), bytes.clone())
                }
                _ => {
                    let authored = (ob.list("modifiers").next().is_none() && ob.ptr("data") != 0)
                        .then(|| file.mesh(ob.ptr("data")).ok())
                        .flatten();
                    let bytes = encode_geometry(mesh, authored.as_ref())?;
                    if let Some((hash, old, _)) = prior
                        && **old == bytes
                    {
                        (hash.to_owned(), old.clone())
                    } else {
                        (blake3::hash(&bytes).to_hex().to_string(), Arc::new(bytes))
                    }
                }
            };
            if !out.meshes.contains_key(&hash) {
                total = total
                    .checked_add(bytes.len())
                    .filter(|&n| n <= TOTAL)
                    .ok_or_else(|| "scene too large".to_owned())?;
                out.meshes.insert(hash.clone(), bytes);
            }
            by_geometry.insert(mesh.geometry, hash.clone());
            hash
        };
        let poly_count = polygons.get(&mesh.geometry)
            .map_or(mesh.triangles.len(), |mesh| mesh.view().face_offsets.len().saturating_sub(1));
        if let Some(stamp) = stamp {
            out.rigid.insert(name.clone(), stamp);
        }
        let rgba = [0, 1, 2, 3].map(|i| {
            ob.field("col")
                .and_then(|f| f.at(i))
                .map(|f| f.float(""))
                .unwrap_or(1.0)
        });
        let world = affine_to_mat4(&mesh.transform);
        out.objects.insert(
            name.clone(),
            json!({
                "name": name,
                "visible": true,
                "object_type": kind,
                "parent": row["parent"],
                "collections": row["collections"],
                "matrix_world": world.to_cols_array(),
                "mesh_hash": hash,
                "material_rgba": rgba,
                "poly_count": poly_count,
            }),
        );
    }
    Ok(out)
}

/// Per-subscription metadata, never shared between consumers. Stop at the
/// history budget rather than forgetting and resending previously sent hashes.
#[derive(Default)]
pub struct Cursor {
    revision: u64,
    previous: Option<Arc<Snapshot>>,
    seen: BTreeSet<String>,
}

impl Cursor {
    pub fn advance(&mut self, next: Arc<Snapshot>) -> Result<Option<Value>, String> {
        self.advance_after(next, false)
    }

    /// A successful operation is an observable commit even for non-mesh edits.
    pub fn advance_after(
        &mut self,
        next: Arc<Snapshot>,
        committed: bool,
    ) -> Result<Option<Value>, String> {
        let prev = self.previous.as_deref();
        if !committed && prev.is_some_and(|old| std::ptr::eq(old, next.as_ref())) {
            return Ok(None);
        }
        let mut changed = vec![];
        for (name, obj) in &next.objects {
            if let Some(old) = prev.and_then(|s| s.objects.get(name)) {
                if obj == old {
                    continue;
                }
                let mut patch = json!({"name": name});
                for (key, val) in obj.as_object().ok_or("invalid object")? {
                    if old[key] != *val {
                        patch[key] = val.clone();
                    }
                }
                changed.push(patch);
            } else {
                changed.push(obj.clone());
            }
        }
        let removed: Vec<_> = prev
            .into_iter()
            .flat_map(|s| s.objects.keys())
            .filter(|n| !next.objects.contains_key(*n))
            .collect();
        let layout_changed = prev.is_none_or(|p| {
            !Arc::ptr_eq(&p.outliner, &next.outliner) && p.outliner != next.outliner
        });
        if !committed
            && !layout_changed
            && changed.is_empty()
            && removed.is_empty()
            && prev.is_some_and(|p| p.scene == next.scene)
        {
            self.previous = Some(next);
            return Ok(None);
        }
        let mut meshes = vec![];
        for (hash, data) in &next.meshes {
            if !self.seen.contains(hash) {
                self.seen.insert(hash.clone());
                if self.seen.len() > 65536 {
                    return Err("subscription history full".into());
                }
                meshes.push(json!({"mesh_hash": hash, "bytes": data.len()}));
            }
        }
        self.revision += 1;
        let mut header = json!({
            "schema": SCHEMA,
            "revision": self.revision,
            "objects": changed,
            "removed": removed,
            "meshes": meshes,
        });
        if layout_changed {
            header["outliner"] = Value::Array((*next.outliner).clone());
        }
        for (k, v) in next.scene.as_object().ok_or("invalid scene")? {
            if prev.is_none_or(|p| p.scene[k] != *v) {
                header[k] = v.clone();
            }
        }
        self.previous = Some(next);
        Ok(Some(header))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_core::dom::ResetSpec;

    #[test]
    fn quad_overlay_hides_the_tessellation_diagonal() {
        let authored = ba_blend::mesh::Mesh {
            positions: vec![[0.,0.,0.], [1.,0.,0.], [1.,1.,0.], [0.,1.,0.], [2.,0.,0.], [2.,1.,0.]].into(),
            face_offsets: vec![0,4,8].into(),
            corner_verts: vec![0,1,2,3,1,4,5,2].into(),
            ..Default::default()
        };
        // The diagonal is the closing edge of the first triangle in each quad,
        // and the first edge in the second triangle.
        let triangles = [[0,1,2], [0,2,3], [1,4,5], [1,5,2]];
        assert_eq!(triangle_edge_masks_from(authored.positions.iter().copied(), triangles.into_iter(), Some(&authored)),
            [0b011,0b110,0b011,0b110]);
        let remapped = [authored.positions[2],authored.positions[0],authored.positions[1],authored.positions[3]];
        assert_eq!(triangle_edge_masks_from(remapped.into_iter(), [[1,2,0],[1,0,3]].into_iter(), Some(&authored)),
            [0b011,0b110]);
    }

    #[test]
    fn playback_drops_generation_on_invalidate() {
        let eng = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
        let mut playback = Playback::default();
        let first = playback.sample(&eng).unwrap();
        assert!(first.objects.contains_key("Cube"));
        assert!(!first.meshes.is_empty());
        let second = playback.sample(&eng).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        playback.invalidate();
        assert_eq!(playback.geometry_epoch, 1);
        assert!(playback.previous.upgrade().is_none());
    }

    #[test]
    fn capture_and_cursor_advance_on_factory_scene() {
        let mut eng = NativeEngine::from_bytes(
            &ResetSpec {
                factory: true,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
        let snap = Arc::new(capture(&eng).unwrap());
        assert_eq!(snap.scene["camera"]["name"], "Camera");
        let mut cursor = Cursor::default();
        let delta = cursor.advance(snap.clone()).unwrap().unwrap();
        assert_eq!(delta["revision"], 1);
        assert!(cursor.advance(snap).unwrap().is_none());

        let mut state = crate::SessionState::new("watch-frame");
        set_frame(&mut eng, &mut state, 12).unwrap();
        assert_eq!(eng.frame(), 12);
    }
}