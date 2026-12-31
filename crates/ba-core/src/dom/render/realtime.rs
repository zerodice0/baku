use super::{NativeEngine, RenderOutput, Result, ShimError, render_mesh, snapshot_camera, workbench_geometry};
use crate::{dom::{Handle,Key,Kind,MeshAttributeColumn}, eevee::{self, material::Material}, preview_raster::Camera};
use glam::{Vec3,Vec4};
use std::{cell::RefCell,path::Path,sync::{Arc,OnceLock,Weak}};

struct CachedMesh {
    snapshot: Arc<ba_scene_graph::Snapshot>,
    grouped: bool,
    color: bool,
    eevee: bool,
    texture_space: Option<Vec<(ba_scene_graph::Id,(Vec3,Vec3))>>,
    point_view: Option<workbench_geometry::PointView>,
    native_assets: bool,
    native_groups: workbench_geometry::Groups,
    position_ranges: Vec<std::ops::Range<usize>>,
    mesh: crate::bmesh::Mesh,
    materials: Vec<ba_scene_graph::Id>,
    groups: Vec<u32>,
    colors: Vec<[Vec4;3]>,
    normals: Vec<[Vec3;3]>,
    face_sources: Vec<eevee::attributes::FaceSource>,
    media: RefCell<Option<MediaCache>>,
    capture: OnceLock<eevee::CaptureGeometry>,
    raster: eevee::RasterCache,
}

struct EeveeShaderCache {
    source: Weak<ba_scene_graph::Snapshot>,
    sidecar: Weak<crate::blend_bridge::BlendSidecar>,
    variant: Option<Arc<ba_scene_graph::Snapshot>>,
}

thread_local! {
    static REALTIME_MESH: RefCell<Option<Arc<CachedMesh>>> = const { RefCell::new(None) };
    static EEVEE_SHADERS: RefCell<Option<EeveeShaderCache>> = const { RefCell::new(None) };
}

fn eevee_shader_snapshot(
    source: Arc<ba_scene_graph::Snapshot>,
    sidecar: &Arc<crate::blend_bridge::BlendSidecar>,
    file_path: impl FnOnce() -> String,
) -> Result<Arc<ba_scene_graph::Snapshot>> {
    EEVEE_SHADERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.as_ref()
            && entry.source.as_ptr() == Arc::as_ptr(&source)
            && entry.sidecar.as_ptr() == Arc::as_ptr(sidecar)
        {
            return Ok(entry.variant.clone().unwrap_or(source));
        }
        let file_path = file_path();
        let base = Path::new(&file_path).parent().filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let variant = crate::blend_bridge::eevee_shader_snapshot(&source, sidecar, base)?.map(Arc::new);
        let result = variant.clone().unwrap_or_else(|| Arc::clone(&source));
        *cache = Some(EeveeShaderCache {
            source: Arc::downgrade(&source),
            sidecar: Arc::downgrade(sidecar),
            variant,
        });
        Ok(result)
    })
}

struct MediaCache {
    materials: ba_scene_graph::H,
    assets: ba_scene_graph::H,
    media: Arc<eevee::ObjectMedia>,
}

impl CachedMesh {
    fn media(&self,snapshot: &ba_scene_graph::Snapshot) -> Result<Arc<eevee::ObjectMedia>> {
        let root = snapshot.root_record();
        let mut slot = self.media.borrow_mut();
        if let Some(cache) = slot.as_ref()
            && (!self.eevee || (cache.materials == root.materials && cache.assets == root.assets))
        {
            return Ok(Arc::clone(&cache.media));
        }
        let media = Arc::new(eevee::ObjectMedia::new(snapshot,self.eevee)?);
        *slot = Some(MediaCache { materials:root.materials,assets:root.assets,media:Arc::clone(&media) });
        Ok(media)
    }
}

fn same_material_geometry(a: &ba_scene_graph::Snapshot,b: &ba_scene_graph::Snapshot,eevee: bool) -> bool {
    let [ar,br] = [a.root_record(),b.root_record()];
    if ar.materials == br.materials && (!eevee || ar.assets == br.assets) { return true; }
    let mut seen = rustc_hash::FxHashSet::default();
    for entity in crate::scene::entities(b).filter(|entity| entity.geometry != [0;16] && entity.visibility&1 != 0) {
        let Some(mesh) = b.mesh_view(entity.geometry) else { continue; };
        for id in super::entity_slot_ids(b,&entity,mesh.slots) {
            if id == [0;16] || !seen.insert(id) { continue; }
            let changed = a.material_hash(id) != b.material_hash(id);
            if changed && super::is_volume_only_material(a,id) != super::is_volume_only_material(b,id) {
                return false;
            }
            if eevee && (changed || ar.assets != br.assets)
                && (eevee::uses_vertex_displacement(a,id) || eevee::uses_vertex_displacement(b,id))
            {
                return false;
            }
        }
    }
    true
}

fn same_render_geometry(a: &ba_scene_graph::Snapshot, b: &ba_scene_graph::Snapshot) -> bool {
    let [ar,br] = [a.root_record(),b.root_record()];
    if ar.scene_id != br.scene_id || ar.geometry != br.geometry { return false; }
    if ar.pages == br.pages { return true; }
    let mut aa = crate::scene::entities(a);
    let mut bb = crate::scene::entities(b);
    loop {
        match (aa.next(),bb.next()) {
            (None,None) => return true,
            (Some(a),Some(b)) => {
                let [av,bv] = [&a,&b].map(|e| e.geometry != [0;16] && e.visibility&1 != 0);
                if av != bv || (av && (a.id != b.id || a.geometry != b.geometry
                    || a.transform != b.transform || a.override_slots != b.override_slots))
                { return false; }
            }
            _ => return false,
        }
    }
}

fn refresh_translations(entry: &mut CachedMesh, snapshot: &Arc<ba_scene_graph::Snapshot>) -> Result<bool> {
    if !entry.grouped || entry.texture_space.is_some() || entry.native_assets { return Ok(false); }
    let [old,new] = [entry.snapshot.root_record(),snapshot.root_record()];
    if old.scene_id != new.scene_id || old.geometry != new.geometry
        || old.materials != new.materials || old.assets != new.assets
    { return Ok(false); }

    let mut changes = Vec::new();
    let mut before = crate::scene::entities(&entry.snapshot);
    let mut after = crate::scene::entities(snapshot);
    let mut index = 0;
    loop {
        match (before.next(),after.next()) {
            (None,None) => break,
            (Some(a),Some(b)) => {
                let active = |entity: &ba_scene_graph::Entity| entity.geometry != [0;16] && entity.visibility&1 != 0;
                if active(&a) != active(&b) { return Ok(false); }
                if active(&b) {
                    if a.id != b.id || a.geometry != b.geometry || a.override_slots != b.override_slots {
                        return Ok(false);
                    }
                    if a.transform != b.transform {
                        if (0..12).any(|i| i%4 != 3 && a.transform[i] != b.transform[i]) {
                            return Ok(false);
                        }
                        changes.push((index,b));
                    }
                }
            }
            _ => return Ok(false),
        }
        index += 1;
    }
    drop(before);
    if entry.position_ranges.is_empty() {
        let mut starts = entry.groups.iter().copied().filter(|&group| group != 0).peekable();
        let mut base = 0;
        for (index,entity) in crate::scene::entities(snapshot).enumerate() {
            let first = base;
            let group = index as u32+1;
            if starts.peek() == Some(&group) {
                let Some(view) = snapshot.mesh_view(entity.geometry) else {
                    entry.position_ranges.clear();
                    return Ok(false);
                };
                base += view.positions.len();
                while starts.peek() == Some(&group) { starts.next(); }
            }
            entry.position_ranges.push(first..base);
        }
        if base != entry.mesh.positions.len() {
            entry.position_ranges.clear();
            return Ok(false);
        }
    }
    // Regenerate translated positions from the original stream instead of accumulating deltas.
    for (index,entity) in changes {
        let range = entry.position_ranges[index].clone();
        if range.is_empty() { continue; }
        let view = snapshot.mesh_view(entity.geometry).ok_or_else(|| ShimError::value("missing BSG1 mesh"))?;
        for (index,world) in entry.mesh.positions[range].iter_mut().enumerate() {
            let point = view.position(index).ok_or_else(|| ShimError::value("invalid BSG1 mesh position stream"))?;
            *world = super::transform_point(&entity.transform,point);
            if !world.is_finite() {
                return Err(ShimError::value("non-finite BSG1 mesh position"));
            }
        }
    }
    entry.capture = OnceLock::new();
    entry.raster = eevee::RasterCache::default();
    *entry.media.get_mut() = None;
    entry.snapshot = Arc::clone(snapshot);
    Ok(true)
}

fn realtime_mesh(snapshot: &Arc<ba_scene_graph::Snapshot>, sidecar: &crate::blend_bridge::BlendSidecar,
    grouped: bool, color: bool, eevee: bool, workbench_camera: Option<Camera>) -> Result<Arc<CachedMesh>> {
    REALTIME_MESH.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.as_ref()
            && entry.grouped == grouped && entry.color == color && entry.eevee == eevee
            && entry.point_view.is_none_or(|view| workbench_camera.is_some_and(|c| workbench_geometry::PointView::new(c) == view))
            && (Arc::ptr_eq(snapshot,&entry.snapshot) || ((workbench_camera.is_none()
                || (snapshot.root_record().assets == entry.snapshot.root_record().assets
                    && (!entry.native_assets || snapshot.root_record().pages == entry.snapshot.root_record().pages)))
                && same_render_geometry(snapshot,&entry.snapshot)
                && same_material_geometry(&entry.snapshot,snapshot,eevee)))
            && entry.texture_space.as_ref().is_none_or(|saved| eevee::manual_texture_space(sidecar).eq(saved.iter().copied()))
        { return Ok(Arc::clone(entry)); }
        if let Some(geometry) = cache.as_mut() {
            let refresh = if let Some(entry) = Arc::get_mut(geometry)
                && entry.grouped == grouped && entry.color == color && entry.eevee == eevee
            { refresh_translations(entry,snapshot) } else { Ok(false) };
            match refresh {
                Ok(true) => return Ok(Arc::clone(geometry)),
                Ok(false) => {}
                Err(error) => { *cache = None; return Err(error); }
            }
        }
        let mut materials = vec![[0;16]];
        let mut groups = if grouped { vec![0] } else { Vec::new() };
        let mut colors = Vec::new();
        let mut normals = Vec::new();
        let mut face_sources = Vec::new();
        let track_attributes = eevee && eevee::attributes::has_varyings(snapshot);
        let assets = workbench_camera.map(|camera| workbench_geometry::Assets::new(snapshot, camera, grouped))
            .filter(|assets| !assets.is_empty());
        let mut native_groups = assets.as_ref().map_or_else(Default::default, workbench_geometry::Assets::groups);
        let mut mesh = render_mesh(snapshot,Some(sidecar),Some(&mut materials),
            grouped.then_some(&mut groups),color.then_some(&mut colors),Some(&mut normals),
            track_attributes.then_some(&mut face_sources), assets.as_ref().map(|assets| (assets, &mut native_groups)))?;
        let texture_space = (eevee && eevee::displace_realtime_mesh(&mut mesh,&mut normals,&materials,&groups,snapshot,sidecar)?)
            .then(|| eevee::manual_texture_space(sidecar).collect());
        let entry = Arc::new(CachedMesh { snapshot:Arc::clone(snapshot),grouped,color,eevee,texture_space,
            point_view:assets.as_ref().and_then(|assets| assets.view),native_assets:assets.is_some(),native_groups,
            position_ranges:Vec::new(),mesh,materials,groups,colors,normals,face_sources,
            media:RefCell::new(None),capture:OnceLock::new(),raster:eevee::RasterCache::default() });
        *cache = Some(Arc::clone(&entry));
        Ok(entry)
    })
}

pub(super) fn viewport_clipping(engine: &NativeEngine, space: Handle) -> Option<[Vec4;6]> {
    let screen = engine.value(engine.handle(Key::id(space.owner())).ok()?).ok()?;
    let area = screen.list("areabase").find(|area| area.ptr("spacedata.first") == space.old())?;
    let active = screen.ptr("active_region");
    let window = area.list("regionbase").filter(|r| r.int("regiontype") == 0).min_by_key(|r| r.old() != active)?;
    let view = window.follow("regiondata")?;
    if view.int("rflag") & 4 == 0 || view.ptr("clipbb") == 0 { return None; }
    let planes = view.floats::<24>("clip");
    Some(std::array::from_fn(|i| Vec4::from_slice(&planes[i*4..i*4+4])))
}

fn active_image_node<'a>(tree: ba_blend::Value<'a>, visited: &mut rustc_hash::FxHashSet<u64>) -> Option<ba_blend::Value<'a>> {
    if !visited.insert(tree.old()) { return None; }
    const ACTIVE: i64 = 1<<4;
    const ACTIVE_TEXTURE: i64 = 1<<14;
    let mut explicit = None;
    let mut fallback = None;
    let mut active_group = None;
    for node in tree.list("nodes") {
        let kind = node.string("idname");
        let flags = node.int("flag");
        if matches!(kind,"ShaderNodeTexImage" | "ShaderNodeTexEnvironment") {
            if flags & ACTIVE_TEXTURE != 0 {
                if flags & ACTIVE != 0 { return Some(node); }
                explicit = Some(node);
            } else { fallback = fallback.or(Some(node)); }
        } else if kind == "ShaderNodeGroup" && flags & ACTIVE != 0 {
            active_group = node.follow("id");
        }
    }
    if let Some(node) = active_group.and_then(|group| active_image_node(group,visited)).or(explicit) {
        return Some(node);
    }
    for node in tree.list("nodes").filter(|node| node.string("idname") == "ShaderNodeGroup") {
        if let Some(nested) = node.follow("id").and_then(|group| active_image_node(group,visited))
            && (nested.int("flag") & ACTIVE_TEXTURE != 0 || fallback.is_none())
        { return Some(nested); }
    }
    fallback
}

impl NativeEngine {
    /// The image UV editing takes its aspect from: the active texture of the material on the
    /// active face of an edit mode mesh with UVs.
    pub fn uvedit_image(&self, object: Handle) -> Result<Option<Handle>> {
        let value = self.value(object)?;
        if value.ty() != "Object" { return Err(ShimError::value("expected an Object")); }
        if value.int("type") != 1 || value.int("mode") & 1 == 0 { return Ok(None); }
        let Some(mesh) = value.follow("data") else { return Ok(None); };
        if !Self::mesh_attributes_from_data(mesh)?.iter().any(|a| a.data_type == "FLOAT2" && a.domain == "CORNER") {
            return Ok(None);
        }
        let ints = |name: &str| -> Result<Vec<i32>> {
            Ok(match Self::mesh_attribute_column(mesh, name)? {
                Some(MeshAttributeColumn::Ints(values)) => values,
                _ => Vec::new(),
            })
        };
        let face = match usize::try_from(mesh.int("act_face")) {
            Ok(face) => Some(face),
            Err(_) => ints(".select_poly")?.iter().position(|&selected| selected != 0),
        };
        let Some(face) = face else { return Ok(None); };
        let slot = ints("material_index")?.get(face).copied().unwrap_or(0).max(0) as usize;
        let materials = crate::dom::shader_slots::object_materials_value(value.file(), value);
        let Some(image) = materials.get(slot)
            .and_then(|&material| value.file().get(material))
            .and_then(|material| material.follow("nodetree"))
            .and_then(|tree| active_image_node(tree, &mut Default::default()))
            .and_then(|node| node.follow("id"))
        else { return Ok(None); };
        self.handle(Key::id(image.old())).map(Some)
    }

    pub fn render_wireframe_view(
        &self, size: [u32;2], view: Option<Camera>, transparent: bool, clipping: &[Vec4],
    ) -> Result<RenderOutput> {
        let [width, height] = size;
        let (snapshot, sidecar) = self.preview_snapshot_and_sidecar();
        let camera = view.map_or_else(|| snapshot_camera(&snapshot, width, height), Ok)?;
        let settings = crate::preview_raster::Settings {
            width: width as usize, height: height as usize,
            preset: crate::preview_raster::Preset::Wireframe,
            background: if transparent { [0; 4] } else { crate::preview_raster::Settings::default().background },
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let geometry = realtime_mesh(&snapshot,&sidecar,false,false,false,Some(camera))?;
        let mut frame = crate::preview_raster::render_clipped(&geometry.mesh,camera,settings,clipping)?;
        let layer = self.view_layer().ok().and_then(|h| self.value(h).ok());
        super::grease_pencil::preview(self, &sidecar, &snapshot, camera, &mut frame, layer.map_or("", |v| v.string("name")))?;
        Ok(RenderOutput::from_preview(
            frame, crate::preview_raster::Backend::Cpu, &snapshot, settings.preset,
            started.elapsed().as_secs_f64() * 1000.,
        ))
    }

    pub fn render_realtime_output(
        &self, workbench: bool, size: [u32;2], samples: u32, gpu: bool,
        viewport: Option<Camera>, space: Option<Handle>, cancelled: impl FnMut() -> bool,
    ) -> Result<RenderOutput> {
        self.render_realtime_with_passes(workbench,size,samples,gpu,viewport,space,&[],None,None,cancelled).map(|(image,_)| image)
    }

    pub(crate) fn render_xr_realtime_output(
        &self, size: [u32; 2], camera: Camera, manager: Handle, transparent: bool, cancelled: impl FnMut() -> bool,
    ) -> Result<RenderOutput> {
        self.render_realtime(false, size, 1, true, Some(camera), Some(manager), &[], None, None, false, transparent, cancelled)
            .map(|(image, _)| image)
    }

    pub fn render_paint_view_output(
        &self, workbench: bool, size: [u32;2], samples: u32, gpu: bool,
        viewport: Camera, space: Handle, cancelled: impl FnMut() -> bool,
    ) -> Result<RenderOutput> {
        self.render_realtime(workbench,size,samples,gpu,Some(viewport),Some(space),&[],None,None,true,false,cancelled)
            .map(|(image,_)| image)
    }

    pub fn render_realtime_with_passes(
        &self, workbench: bool, size: [u32;2], samples: u32, gpu: bool,
        viewport: Option<Camera>, space: Option<Handle>, passes: &[super::RealtimePassSpec<'_>],
        motion_neighbors: Option<&[Arc<ba_scene_graph::Snapshot>; 2]>, shutter: Option<(f32,u32,u32)>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<(RenderOutput,super::RealtimePasses)> {
        self.render_realtime(workbench,size,samples,gpu,viewport,space,passes,motion_neighbors,shutter,false,false,cancelled)
    }

    fn render_realtime(
        &self, workbench: bool, [width,height]: [u32;2], samples: u32, gpu: bool,
        viewport: Option<Camera>, space: Option<Handle>, passes: &[super::RealtimePassSpec<'_>],
        motion_neighbors: Option<&[Arc<ba_scene_graph::Snapshot>; 2]>, shutter: Option<(f32,u32,u32)>,
        paint_capture: bool, transparent: bool, cancelled: impl FnMut() -> bool,
    ) -> Result<(RenderOutput,super::RealtimePasses)> {
        let lower_started = eevee::timings::start();
        let (snapshot, sidecar) = self.preview_snapshot_and_sidecar();
        let snapshot = if workbench { snapshot }
            else { eevee_shader_snapshot(snapshot, &sidecar, || self.file_path())? };
        let camera = viewport.map_or_else(|| snapshot_camera(&snapshot, width, height), Ok)?;
        let motion = if let Some(neighbors) = motion_neighbors {
            let cameras = [snapshot_camera(&neighbors[0], width, height)?, snapshot_camera(&neighbors[1], width, height)?];
            Some((neighbors, cameras))
        } else { None };
        let scene = self.value(self.active_scene()?)?;
        let viewport_shading = space.map(|space| self.value(space)).transpose()?.and_then(|space| {
            space.field(if space.ty() == "wmWindowManager" { "xr.session_settings.shading" } else { "shading" })
        });
        let shading = if workbench {
            Some(viewport_shading
                .or_else(|| scene.field("display.shading"))
                .ok_or_else(|| ShimError::missing("SceneDisplay.shading"))?)
        } else { None };
        let mut look = shading.map(|shading| eevee::workbench::Look::read(shading, scene)).transpose()?;
        let color_type = shading.map_or(0, |shade| shade.int("color_type"));
        let object_color = matches!(color_type, 1 | 4);
        let paint_group = if workbench && paint_capture {
            self.active_object().and_then(|handle| self.value(handle).ok()).filter(|ob| ob.int("type") == 1 && ob.int("mode") & (1 << 4) != 0)
                .and_then(|ob| {
                    let object = sidecar.object_key(ob.old());
                    crate::scene::entities(&snapshot).enumerate().find_map(|(i,e)| {
                        (e.id == object && snapshot.mesh_view(e.geometry).is_some_and(|mesh| mesh.uv.is_some()))
                            .then_some(i + 1)
                    })
                })
        } else { None };
        let grouped = !workbench || object_color || color_type == 3 || paint_group.is_some() || look.as_ref().is_some_and(|look| look.needs_groups());
        let geometry = realtime_mesh(&snapshot,&sidecar,grouped,color_type == 5,!workbench,workbench.then_some(camera))?;
        let (ids,groups) = (geometry.materials.as_slice(),geometry.groups.as_slice());
        let mut materials = Vec::new();
        let xray = look.as_ref().and_then(|look| look.xray).unwrap_or(1.);
        let background = shading.and_then(|shading| {
            if shading.int("background_type") == 2 {
                Some(Vec3::from_array(shading.floats("background_color")))
            } else {
                scene.follow("world").map(|world| {
                    Vec3::new(world.float("horr"), world.float("horg"), world.float("horb"))
                })
            }
        });
        if let Some(shading) = shading {
            let single = color_type == 2;
            let neutral = if single { shading.floats("single_color") } else { [0.8; 3] };
            materials.resize(ids.len(), Material::workbench(neutral, 1., 0., 0.4, xray));
            if object_color {
                let by_id: rustc_hash::FxHashMap<_, _> = sidecar.blend().ids("OB").map(|object| (sidecar.object_key(object.old()), object)).collect();
                let by_group: Vec<_> = std::iter::once(None).chain(crate::scene::entities(&snapshot).map(|entity| {
                    let object = by_id.get(&entity.id)?;
                    let [r, g, b, opacity] = object.floats("color");
                    let color = if color_type == 1 {
                        eevee::workbench::random_color(object.string("id.name"), object.follow("id.lib").map(|lib| lib.string("filepath")))
                    } else { [r,g,b] };
                    Some(Material::workbench(color, opacity, 0., 0.4, xray))
                })).collect();
                for (&group,material) in groups.iter().zip(&mut materials) {
                    if let Some(value) = by_group.get(geometry.native_groups.source(group)).copied().flatten() { *material = value; }
                }
            } else if !single && ids.len() > 1 {
                let by_id: rustc_hash::FxHashMap<_, _> = sidecar.material_ids().into_iter().filter_map(|(name, id)| {
                    let material = self.find(Kind::Material, &name).and_then(|handle| self.value(handle)).ok()?;
                    Some((id, Material::workbench(
                        [material.float("r"), material.float("g"), material.float("b")],
                        material.float("a"), material.float("metallic"), material.float("roughness"), xray,
                    )))
                }).collect();
                for (&id, material) in ids.iter().zip(&mut materials) {
                    if let Some(&surface) = by_id.get(&id) { *material = surface; }
                }
            }
        }
        let mut textures = eevee::workbench::TextureBindings::default();
        if color_type == 3 || paint_group.is_some() {
            let has_uv: Vec<_> = if color_type == 3 {
                let by_object: rustc_hash::FxHashMap<_,_> = sidecar.blend().ids("OB")
                    .map(|object| (sidecar.object_key(object.old()),object.int("dt") >= 5)).collect();
                std::iter::once(false).chain(crate::scene::entities(&snapshot).map(|entity| {
                    by_object.get(&entity.id).copied().unwrap_or(true)
                        && snapshot.mesh_view(entity.geometry).is_some_and(|mesh| mesh.uv.is_some())
                })).collect()
            } else { Vec::new() };
            let material_ids = sidecar.material_ids();
            let by_id: rustc_hash::FxHashMap<_,_> = material_ids.iter().map(|(name,&id)| (id,name)).collect();
            let view = super::active_render_view(Some(scene));
            let mut selected = rustc_hash::FxHashMap::default();
            let paint = paint_group.and_then(|_| scene.follow("toolsettings")).filter(|settings| settings.int("imapaint.mode") == 1);
            let missing_texture=Material::workbench([1.,0.,1.], 1., 0., 0.4, xray);
            for (slot,(&group,&id)) in groups.iter().zip(ids).enumerate() {
                let active_paint = paint_group == Some(group as usize);
                let uv = geometry.native_groups.has_uv(group).unwrap_or_else(|| has_uv.get(group as usize).copied().unwrap_or(false));
                if !active_paint && (color_type != 3 || !uv) { continue; }
                let (image, ext, nearest) = if let Some(settings) = paint.filter(|_| active_paint) {
                    let Some(image) = settings.follow("imapaint.canvas") else {
                        materials[slot] = missing_texture;
                        continue;
                    };
                    (image, 0, settings.int("imapaint.interp") == 1)
                } else {
                    let node = *selected.entry(id).or_insert_with(|| {
                        let material = self.find(Kind::Material,by_id.get(&id)?).ok()?;
                        let tree = self.value(material).ok()?.follow("nodetree")?;
                        active_image_node(tree,&mut rustc_hash::FxHashSet::default())
                    });
                    let Some(node) = node else {
                        if active_paint {materials[slot]=missing_texture;}
                        continue;
                    };
                    let Some(image) = node.follow("id").filter(|id| id.ty() == "Image") else {
                        if active_paint {materials[slot]=missing_texture;}
                        continue;
                    };
                    let storage = node.follow("storage");
                    let ext = storage.map_or(1,|s| if node.string("idname") == "ShaderNodeTexEnvironment" { 1 } else { s.int("extension") as usize });
                    let nearest = storage.is_some_and(|s| s.int("interpolation") == 1);
                    (image, ext, nearest)
                };
                let handle = self.find(Kind::Image,image.id_name())?;
                textures.bind(slot,image,ext,nearest,|tile| {
                let resolve = |path: &str| -> Result<Option<std::path::PathBuf>> {
                    if path.is_empty() { return Ok(None); }
                    use crate::blend_bridge::eval::{external_path,external_reads_confined};
                    use std::path::Path;
                    let file = self.file_path();
                    let file = Path::new(&file);
                    if !external_reads_confined() { return crate::dom::media::resolve_document_image(file,path); }
                    let given = Path::new(path.strip_prefix("//").unwrap_or(path));
                    let candidate = if !path.starts_with("//") && given.is_absolute() { given.to_path_buf() }
                        else { file.parent().unwrap_or(Path::new(".")).join(given) };
                    external_path(&candidate).map(|path| Some(path.into_owned())).map_err(Into::into)
                };
                Ok(match tile {
                    Some(tile) => self.image_tile_pixels_for_view_with(handle,tile,view,resolve)?,
                    None => self.image_pixels_for_view_with(handle,view,resolve)?,
                })
                })?;
            }
        }
        let aa = if space.is_some() { scene.int("display.viewport_aa") } else { scene.int("display.render_aa") };
        let workbench_aa = workbench && (samples != 0 || aa > 0);
        let samples = if samples != 0 { samples }
            else if workbench { aa.max(1) as u32 }
            else { scene.int("eevee.taa_render_samples").max(1) as u32 };
        let scene_camera = || snapshot.camera(snapshot.render_settings().camera)
            .or_else(|| crate::scene::ids(&snapshot, snapshot.root_record().cameras).next().and_then(|id| snapshot.camera(id)));
        if viewport.is_none() && let Some(look) = &mut look
            && look.xray.is_none() && shading.is_some_and(|shade| shade.int("flag") & (1 << 11) != 0)
        {
            look.dof = scene_camera().and_then(|camera| eevee::workbench::dof::Dof::new(camera, width));
        }
        let aperture = if viewport.is_none() && !workbench {
            scene_camera().filter(|c| c.fstop > 0.).map(|c| (c.lens_mm * 0.0005 / c.fstop, c.focus_m))
        } else { None };
        let preview_shading = viewport_shading.filter(|shade| !workbench && matches!(shade.int("type"),4|6));
        let scene_flag = |shade: ba_blend::Value<'_>, material: i64, rendered: i64| {
            let bit = if shade.int("type") == 6 { rendered } else { material };
            shade.int("flag") & bit != 0
        };
        let studio_environment = preview_shading.filter(|shade| !scene_flag(*shade,1<<7,1<<13)).map(|shade| eevee::StudioEnvironment {
            name:shade.string("lookdev_light"), rotation:shade.float("studiolight_rot_z"),
            camera_space:shade.int("flag") & (1<<14) != 0, background_opacity:shade.float("studiolight_background"),
            intensity:shade.float("studiolight_intensity"), blur:shade.float("studiolight_blur"),
        });
        let clipping = space.and_then(|space| viewport_clipping(self,space));
        let media = geometry.media(&snapshot)?;
        let panorama = if !workbench && viewport.is_none() {
            let object = scene.follow("camera");
            let object = if object.is_none()
                || (scene.int("r.views_format") == 1 && super::active_render_view(Some(scene)).is_some())
            {
                let camera_id = snapshot.render_settings().camera;
                let camera_id = if snapshot.camera(camera_id).is_some() { Some(camera_id) }
                    else { crate::scene::ids(&snapshot, snapshot.root_record().cameras).next() };
                camera_id.and_then(|id| sidecar.blend().ids("OB")
                    .find(|ob| ob.int("type") == 11 && sidecar.object_key(ob.old()) == id))
                    .or(object)
            } else { object };
            object.and_then(|ob| ob.follow("data"))
                .filter(|data| data.ty() == "Camera" && data.int("type") == 2)
                .map(|data| {
                    let data = sidecar.blend().get(data.old()).unwrap_or(data);
                    let aspect = scene.int("r.xsch") as f32 / scene.int("r.ysch") as f32;
                    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { width as f32 / height as f32 };
                    let overscan = if scene.int("eevee.flag") & (1 << 21) != 0 { scene.float("eevee.overscan") / 100.0 } else { 0.0 };
                    let pixel_aspect = scene.float("r.xasp") / scene.float("r.yasp");
                    let pixel_aspect = if pixel_aspect.is_finite() && pixel_aspect > 0.0 { pixel_aspect } else { camera.pixel_aspect };
                    eevee::panorama::Panorama::read(data, aspect * pixel_aspect, overscan)
                })
        } else { None };
        eevee::timings::report("lower",lower_started);
        let options = eevee::Options {
            size:[width as usize,height as usize],samples,gpu,workbench:look.as_ref(),groups,
            transparent: transparent || paint_capture || scene.int("r.alphamode") == 1
                || (workbench && background.is_none()),
            hash_stroke_alpha:false,
            background: background.unwrap_or(Vec3::ZERO), aperture, studio_environment, vertex_colors:&geometry.colors, normals:&geometry.normals,face_sources:&geometry.face_sources,
            object_media:&media,capture:&geometry.capture,raster_cache:Some(&geometry.raster),textures:&textures,
            trace:(!workbench).then(|| eevee::TraceOptions::read(scene)).flatten(),
            passes,
            motion,shutter,
            mist: scene.follow("world").map_or([camera.near, (camera.far-camera.near).abs(), 1.], |world| [
                world.float("miststa"), world.float("mistdist"), match world.int("mistype") { 0 => 2., 2 => 0.5, _ => 1. },
            ]),
            denoise_weight_roughness: self.view_layer().ok().and_then(|layer| self.value(layer).ok())
                .is_some_and(|layer| layer.int("eevee.denoising_pass_flags") & 2 != 0),
            ao: eevee::AoOptions::read(scene,self.view_layer().ok().and_then(|layer| self.value(layer).ok())),
            clipping:clipping.as_ref().map_or(&[][..],|p| p.as_slice()),
            scene_lights:preview_shading.is_none_or(|shade| scene_flag(shade,1<<3,1<<12)),
            shadow_rays:scene.int("eevee.shadow_ray_count").clamp(1,4) as u32,
            volume_range: if scene.int("eevee.flag") & (1 << 27) != 0 {
                [camera.near.max(scene.float("eevee.volumetric_start")), camera.far.min(scene.float("eevee.volumetric_end"))]
            } else { [camera.near, camera.far] },
            volume_samples: scene.int("eevee.volumetric_samples").clamp(1,256) as u32,
            volume_distribution: scene.float("eevee.volumetric_sample_distribution"),
            volume_tile_size: scene.int("eevee.volumetric_tile_size").clamp(1,16) as usize,
            volume_self_shadow: scene.int("eevee.flag")&(1<<2)!=0 && scene.int("eevee.volumetric_shadow_samples")>0,
            light_threshold: if scene.field("eevee.light_threshold").is_some() { scene.float("eevee.light_threshold") } else { 0.01 },
            workbench_aa,
            filter_radius: scene.float("r.gauss"),
            // The film uses squared exposure for its luma weight, not display exposure gain.
            exposure: scene.float("view_settings.exposure").powi(2),
        };
        let mut cancelled = cancelled;
        let film = if let Some(panorama) = panorama {
            panorama.render(camera, options, |camera, options, samples| {
                eevee::render_sampled(&geometry.mesh, &snapshot, ids, &materials, camera, options, &sidecar, &mut cancelled, samples)
            })?
        } else {
            eevee::render(&geometry.mesh, &snapshot, ids, &materials, camera, options, &sidecar, &mut cancelled)?
        };
        let mut out = RenderOutput {
            width, height, rgba: Vec::new(), depth: film.depth, linear: film.pixels,
            frame: snapshot.root_record().frame, revision: snapshot.revision(), samples: film.samples,
            render_ms: film.milliseconds, elapsed_ms: film.milliseconds,
            engine: if workbench { "BLENDER_WORKBENCH" } else { "BLENDER_EEVEE" }.into(),
            preview_backend: workbench.then_some(if film.used_gpu {
                crate::preview_raster::Backend::Gpu
            } else {
                crate::preview_raster::Backend::Cpu
            }),
        };
        let mut warnings = Vec::new();
        super::grease_pencil::composite_linear(self, &sidecar, &snapshot, camera, space.is_some(), &mut out, &mut warnings)?;
        for warning in warnings { eprintln!("{warning}"); }
        Ok((out,film.passes))
    }
}
