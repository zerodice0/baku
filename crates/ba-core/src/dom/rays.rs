//! Object-local and depsgraph scene surface queries.
use super::geom::{bvh::TriBvh, math::V3};
use super::{Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Value, mesh::Mesh, scene::InstanceMode};
use glam::{DMat4, DVec3, DVec4};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

mod index;
mod edit_selection;
pub use edit_selection::EditSelectionCage;
pub(super) use index::SceneCache;

#[derive(Clone, Copy)]
struct RayBounds {
    min: DVec3,
    max: DVec3,
}

impl RayBounds {
    fn of(mut points: impl Iterator<Item = DVec3>) -> Option<Self> {
        let first = points.next()?;
        let bounds = points.fold(Self { min: first, max: first }, |b, p| {
            b.union(Self { min: p, max: p })
        });
        bounds.is_finite().then_some(bounds)
    }

    fn is_finite(self) -> bool {
        self.min.is_finite() && self.max.is_finite()
    }

    fn arrays(self) -> (V3, V3) {
        (self.min.to_array(), self.max.to_array())
    }

    fn union(self, other: Self) -> Self {
        Self { min: self.min.min(other.min), max: self.max.max(other.max) }
    }

    fn world(self, rows: [f32; 16]) -> Self {
        let m = DMat4::from_cols_array(&rows.map(f64::from));
        let centre = m.transform_point3((self.min + self.max) * 0.5);
        let half = (self.max - self.min) * 0.5;
        let ax = m.x_axis.truncate().abs();
        let ay = m.y_axis.truncate().abs();
        let az = m.z_axis.truncate().abs();
        let extent = ax * half.x + ay * half.y + az * half.z;
        // Expand in world units, including axes parallel to the ray and translation cancellation.
        let max_abs = self.max.abs().max(self.min.abs());
        let error = (ax * max_abs.x + ay * max_abs.y + az * max_abs.z
            + m.w_axis.truncate().abs() + DVec3::ONE) * 1e-12;
        Self { min: centre - extent - error, max: centre + extent + error }
    }
}

type MeshRevision = (u64, u64);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum BoundsRevision {
    Authored(MeshRevision),
    PositionSlab(ba_scene_graph::H),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SurfaceKey {
    Authored(MeshRevision),
    Evaluated(u64),
    EditCage(u64,u64),
}

struct CachedSurface {
    surface: Arc<Surface>,
    cage: Option<Weak<Mesh>>,
}

#[derive(Default)]
pub(super) struct MeshCache {
    bounds: HashMap<BoundsRevision, Option<RayBounds>>,
    surfaces: HashMap<SurfaceKey, CachedSurface>,
    edit_selection: HashMap<u64,(u64,Arc<EditSelectionCage>)>,
    triangles: usize,
}

impl MeshCache {
    fn remember(&mut self, key: SurfaceKey, surface: Arc<Surface>, cage: Option<Weak<Mesh>>) {
        const MAX_TRIANGLES: usize = 250_000;
        if surface.faces.len() > MAX_TRIANGLES { return; }
        if let Some(old) = self.surfaces.remove(&key) {
            self.triangles -= old.surface.faces.len();
        }
        if self.surfaces.len() >= 8192 || self.triangles + surface.faces.len() > MAX_TRIANGLES {
            self.surfaces.clear();
            self.triangles = 0;
        }
        self.triangles += surface.faces.len();
        self.surfaces.insert(key, CachedSurface { surface, cage });
    }

    fn bounds(&mut self, key: BoundsRevision, read: impl FnOnce() -> Option<RayBounds>) -> Option<RayBounds> {
        if let Some(bounds) = self.bounds.get(&key) { return *bounds; }
        if self.bounds.len() >= 16_384 { self.bounds.clear(); }
        let bounds = read();
        self.bounds.insert(key, bounds);
        bounds
    }
}

type LocalHit = (bool, [f32; 3], [f32; 3], i32);
const MISS: LocalHit = (false, [0.; 3], [0.; 3], -1);

struct Surface {
    bvh: TriBvh,
    faces: Vec<i32>,
}

impl Surface {
    fn of(mesh: &Mesh) -> Result<Self> {Self::with_hidden(mesh,&[], |i|Some(i))}

    fn with_hidden(mesh:&Mesh,hidden:&[i32],original:impl Fn(usize)->Option<usize>)->Result<Self> {
        let positions: Vec<_> = mesh.positions.iter().map(|v| v.map(f64::from)).collect();
        let mut triangles = Vec::new();
        let mut faces = Vec::new();
        let mut corners = Vec::new();
        for (face, bounds) in mesh.face_offsets.windows(2).enumerate() {
            let source=original(face);
            if source.and_then(|i|hidden.get(i)).is_some_and(|&value|value!=0) {continue;}
            let Some(verts) = mesh
                .corner_verts
                .get(bounds[0] as usize..bounds[1] as usize)
            else {
                continue;
            };
            if verts.len() < 3 || verts.iter().any(|&v| v as usize >= positions.len()) {
                continue;
            }
            crate::triangulate::triangles(
                verts.len(),
                |i| mesh.positions[verts[i] as usize],
                &mut corners,
            )?;
            for tri in &corners {
                triangles.push(tri.map(|i| verts[i] as u32));
                faces.push(source.map_or(-1, |i|i as i32));
            }
        }
        Ok(Self {
            bvh: TriBvh::build(&positions, &triangles),
            faces,
        })
    }
}

/// Clip a triangle to the view volume before taking its nearest projected depth.
fn clipped_triangle_depth(tri:&[V3;3],planes:&[DVec4],projection:DMat4,best:f64)->f64 {
    let mut src=[DVec4::ZERO;15];
    let mut dst=[DVec4::ZERO;15];
    for (to,&p) in src.iter_mut().zip(tri) {*to=DVec3::from_array(p).extend(1.);}
    let mut count=3;
    for &plane in planes {
        let mut n=0;
        let mut before=src[count-1];
        let mut a=plane.dot(before);
        for &point in &src[..count] {
            let b=plane.dot(point);
            if (a<0.&&b>0.)||(a>0.&&b<0.) {
                dst[n]=before.lerp(point,a/(a-b)); n+=1;
            }
            if b>=0. {dst[n]=point;n+=1;}
            before=point;
            a=b;
        }
        if n==0 {return best;}
        std::mem::swap(&mut src,&mut dst);
        count=n;
    }
    src[..count].iter().fold(best,|depth,&point|{
        let p=projection*point;
        if p.w>0. {depth.min(p.z/p.w)}else{depth}
    })
}

pub struct SceneSurfaceHit {
    pub object: Handle,
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub polygon: i32,
    pub matrix: [f32; 16],
}

fn point(p: [f32; 3]) -> DVec3 {
    DVec3::from_array(p.map(f64::from))
}
fn narrow(p: [f64; 3]) -> [f32; 3] {
    p.map(|x| x as f32)
}

impl NativeEngine {
    /// Nearest evaluated surface in an NDC rectangle, including clipped triangles
    /// whose original vertices are all outside the rectangle.
    pub fn viewport_nearest_depth(
        &self, objects:&[Handle], world_to_clip:[f32;16], bounds:[f32;4], clips:Option<[f32;24]>,
    )->Result<Option<f32>> {
        let world_to_clip=DMat4::from_cols_array(&world_to_clip.map(f64::from));
        let [x0,x1,y0,y1]=bounds.map(f64::from);
        let best=std::cell::Cell::new(f64::INFINITY);
        let mut surfaces=HashMap::<Handle,Option<Arc<Surface>>>::new();
        let mut visit=|object:Handle,matrix:[f32;16]|->Result<()> {
            let surface=match surfaces.entry(object) {
                std::collections::hash_map::Entry::Occupied(entry)=>entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry)=>entry.insert(self.ray_surface(object)?),
            };
            let Some(surface)=surface else {return Ok(());};
            let matrix=DMat4::from_cols_array(&matrix.map(f64::from));
            let projection=world_to_clip*matrix;
            let rows=projection.transpose();
            let [x,y,z,w]=[rows.x_axis,rows.y_axis,rows.z_axis,rows.w_axis];
            let mut planes=[DVec4::ZERO;12];
            planes[..6].copy_from_slice(&[x-w*x0,w*x1-x,y-w*y0,w*y1-y,w+z,w-z]);
            let count=if let Some(clips)=clips {
                let transpose=matrix.transpose();
                for (to,p) in planes[6..].iter_mut().zip(clips.chunks_exact(4)) {
                    *to=transpose*DVec4::from_slice(&[p[0] as f64,p[1] as f64,p[2] as f64,p[3] as f64]);
                }
                12
            }else{6};
            let planes=&planes[..count];
            let outside=|p:DVec4,lo:V3,hi:V3|{
                p.w+(0..3).map(|i|p[i]*if p[i]>=0. {hi[i]}else{lo[i]}).sum::<f64>()<0.
            };
            surface.bvh.visit_bounds(
                |lo,hi|!planes.iter().any(|&p|outside(p,lo,hi)) &&
                    (!best.get().is_finite()||!outside(w*best.get()-z,lo,hi)),
                |_,triangle|best.set(clipped_triangle_depth(triangle,planes,projection,best.get())),
            );
            Ok(())
        };
        for &object in objects {
            if matches!(self.value(object)?.int("type"),1..=5) {visit(object,self.ray_matrix(object)?)?;}
        }
        if objects.iter().any(|&object|self.value(object).is_ok_and(|v|v.int("transflag")&(1<<8)!=0)) {
            let file=self.document();
            let all=file.objects().collect::<Vec<_>>();
            let roots=objects.iter().map(|object|object.old()).collect::<HashSet<_>>();
            for instance in file.collection_instances_with(&all,&roots,InstanceMode::Viewport,Default::default())? {
                if instance.visibility.hide_viewport||instance.visibility.hide_surface_pick||instance.visibility.hide_raycast {continue;}
                let object=self.handle(Key::id(instance.object_old()))?;
                if self.kind(object)?==Kind::Object {
                    let rows=*instance.matrix.as_flattened().first_chunk::<16>().expect("4x4 transform");
                    visit(object,rows)?;
                }
            }
        }
        Ok(best.get().is_finite().then_some(best.get() as f32))
    }

    fn ray_cage(&self, object: Value<'_>) -> Option<MeshRevision> {
        if object.ty() != "Object" || object.int("type") != 1 || object.ptr("modifiers.first") != 0 {
            return None;
        }
        let data = object.follow("data")?;
        if data.ty() != "Mesh" || data.ptr("key") != 0 { return None; }
        Some((data.old(), self.document().id_revision(data.old())?))
    }

    fn ray_surface(&self, object: Handle) -> Result<Option<Arc<Surface>>> {
        if let Some(revision) = self.ray_cage(self.value(object)?) {
            let key = SurfaceKey::Authored(revision);
            let mut cache = self.doc.cache.ray_meshes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = cache.surfaces.get(&key) {
                return Ok(Some(Arc::clone(&cached.surface)));
            }
            let surface = Arc::new(Surface::of(&self.mesh_read(object)?)?);
            cache.remember(key, Arc::clone(&surface), None);
            return Ok(Some(surface));
        }
        let Some(read) = self.object_polygon_columns(object, true, &mut Vec::new(), None)?
        else { return Ok(None); };
        let key = SurfaceKey::Evaluated(object.old());
        let mut cache = self.doc.cache.ray_meshes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.surfaces.get(&key)
            && cached.cage.as_ref().is_some_and(|cage| cage.as_ptr() == Arc::as_ptr(&read.mesh))
        {
            return Ok(Some(Arc::clone(&cached.surface)));
        }
        let surface = Arc::new(Surface::of(&read.mesh)?);
        cache.remember(key, Arc::clone(&surface), Some(Arc::downgrade(&read.mesh)));
        Ok(Some(surface))
    }

    pub fn mesh_edit_source_columns(&self,object:Handle)->Result<Mesh> {
        let raw=self.value(object)?;
        let mut mesh=self.mesh_read_columns(object)?;
        if let Some(data)=raw.follow("data").and_then(|v|v.follow("key"))
            && let Some(block)=data.list("block").nth(raw.int("shapenr").max(1) as usize-1)
        {
            let shape=self.key_block_points(self.handle(Key::data(data.old(),block.old()))?)?;
            if shape.len()==mesh.positions.len() {mesh.positions=shape.into();}
        }
        Ok(mesh)
    }

    pub fn authored_edit_face_columns(&self, object: Handle) -> Result<Option<super::AuthoredMeshColumns>> {
        let raw = self.value(object)?;
        if raw.ptr("modifiers.first") != 0 { return Ok(None); }
        let Some(mesh) = raw.follow("data").filter(|mesh| mesh.ty() == "Mesh" && mesh.ptr("key") == 0) else {
            return Ok(None);
        };
        Ok(super::AuthoredMeshColumns::new(mesh))
    }

    fn edit_selection_geometry(&self,object:Handle)->Result<EditSelectionCage> {
        use crate::blend_bridge::eval::{edit_cage_aligned,evaluated_edit_cage,mapped_edit_cage_positions};
        let mut mesh=self.mesh_edit_source_columns(object)?;
        let mut surface=None;
        if self.value(object)?.ptr("modifiers.first")!=0
            &&let Some(evaluated)=evaluated_edit_cage(self.document(),object.old(),&mesh)?
        {
            if edit_cage_aligned(&mesh,&evaluated) {
                mesh.positions=evaluated.positions;
            }else{
                if let Some(points)=mapped_edit_cage_positions(&mesh,&evaluated) {mesh.positions=points.into();}
                surface=Some(evaluated);
            }
        }
        Ok(EditSelectionCage::new(mesh,surface))
    }

    pub fn edit_selection_cage(&self,object:Handle)->Result<Arc<EditSelectionCage>> {
        let revision=self.doc_generation();
        let mut cache=self.doc.cache.ray_meshes.lock().unwrap_or_else(|e|e.into_inner());
        if let Some((generation,cage))=cache.edit_selection.get(&object.old())&&*generation==revision {
            return Ok(Arc::clone(cage));
        }
        drop(cache);
        let cage=Arc::new(self.edit_selection_geometry(object)?);
        cache=self.doc.cache.ray_meshes.lock().unwrap_or_else(|e|e.into_inner());
        let resident:usize=cache.edit_selection.values().map(|(_,c)|c.mesh.positions.len()).sum();
        if resident.saturating_add(cage.mesh.positions.len())>2_000_000||cache.edit_selection.len()>=64 {cache.edit_selection.clear();}
        cache.edit_selection.insert(object.old(),(revision,Arc::clone(&cage)));
        Ok(cage)
    }

    pub(super) fn retain_edit_selection_cage(&self,object:Handle,previous:u64) {
        let Ok(raw)=self.value(object) else {return;};
        if raw.ptr("modifiers.first")!=0||raw.follow("data").is_some_and(|m|m.ptr("key")!=0) {return;}
        let mut cache=self.doc.cache.ray_meshes.lock().unwrap_or_else(|e|e.into_inner());
        let revision=self.doc_generation();
        if let Some((generation,_))=cache.edit_selection.get_mut(&object.old())&&*generation==previous {
            *generation=revision;
        }
        if let Some(surface)=cache.surfaces.remove(&SurfaceKey::EditCage(object.old(),previous)) {
            cache.surfaces.insert(SurfaceKey::EditCage(object.old(),revision),surface);
        }
    }

    /// Edit picking uses original face IDs and omits hidden faces from the depth buffer.
    fn edit_cage_surface(&self,object:Handle)->Result<Option<Arc<Surface>>> {
        let raw=self.value(object)?;
        if raw.int("type")!=1||raw.int("mode")&1==0 {return self.ray_surface(object);}
        let key=SurfaceKey::EditCage(object.old(),self.doc_generation());
        if let Some(cached)=self.doc.cache.ray_meshes.lock().unwrap_or_else(|e|e.into_inner()).surfaces.get(&key) {
            return Ok(Some(Arc::clone(&cached.surface)));
        }
        let hidden=self.foreach_get_ints(object,"polygons","hide",1)?;
        let cage=self.edit_selection_cage(object)?;
        let surface=Arc::new(if let Some(evaluated)=cage.evaluated_surface.as_ref() {
            let tags=crate::blend_bridge::eval::paint_provenance_columns(evaluated).1;
            Surface::with_hidden(evaluated,&hidden,|i| {
                tags.and_then(|rows|rows.get(i)).and_then(|tag|tag[0].to_bits().checked_sub(1))
                    .map(|i|i as usize).filter(|&i|i<cage.mesh.face_count())
            })?
        }else{
            Surface::with_hidden(&cage.mesh,&hidden,Some)?
        });
        self.doc.cache.ray_meshes.lock().unwrap_or_else(|e|e.into_inner()).remember(key,Arc::clone(&surface),None);
        Ok(Some(surface))
    }

    fn ray_index_item(
        &self, doc: &super::Document, cache: &mut MeshCache, object: Handle, v: Value<'_>, order: usize,
    ) -> Option<index::Item> {
        let key = self.ray_cage(v)?;
        if v.ptr("parent") != 0 || v.ptr("adt") != 0 || v.ptr("constraints.first") != 0
            || v.ptr("rigidbody_object") != 0 || v.ptr("id.lib") != 0
        {
            return None;
        }
        let entity = doc.graph.entity(doc.evaluated().object_key(object.old()));
        let positions = if doc.evaluated.is_none() && doc.stacks.is_empty() {
            // With no modifier, shape key, sampled document or stack hook,
            // lowering copies authored positions unchanged into the graph.
            entity.as_ref().and_then(|e| doc.graph.mesh(e.geometry)).map(|mesh| mesh.positions)
        } else { None };
        let bounds = if let Some(positions) = positions {
            cache.bounds(BoundsRevision::PositionSlab(positions), || {
                let rows = doc.graph.bytes(positions)?.as_chunks::<12>().0;
                RayBounds::of(rows.iter().map(|row| {
                    let (words, _) = row.as_chunks::<4>();
                    point(std::array::from_fn(|axis| f32::from_le_bytes(words[axis])))
                }))
            })
        } else {
            cache.bounds(BoundsRevision::Authored(key), || {
                // A lowered surface already passed topology decoding. Keep
                // the normal reader for legacy or rejected Blender records.
                if entity.as_ref().is_some_and(|e| e.geometry != [0; 16])
                    && let Ok((min, max)) = self.document().mesh_position_bounds(key.0)
                {
                    let bounds = RayBounds { min: point(min), max: point(max) };
                    if bounds.is_finite() {
                        return Some(bounds);
                    }
                }
                RayBounds::of(self.document().mesh(key.0).ok()?.positions.iter().copied().map(point))
            })
        }?;
        let rows = self.ray_matrix_for(object, entity);
        let bounds = bounds.world(rows);
        bounds.is_finite().then_some(index::Item { object, order, rows, bounds })
    }

    fn ray_matrix(&self, object: Handle) -> Result<[f32; 16]> {
        let doc = self.doc.evaluation()?;
        Ok(self.ray_matrix_for(object, doc.graph.entity(doc.evaluated().object_key(object.old()))))
    }

    fn ray_matrix_for(&self, object: Handle, entity: Option<ba_scene_graph::Entity>) -> [f32; 16] {
        let Some(entity) = entity else {
            return glam::Mat4::IDENTITY.to_cols_array();
        };
        if let Some(matrix) = self.world_matrix_with_held_animation(object) {
            return matrix.to_cols_array().map(|x| if x.is_finite() { x } else { 0. });
        }
        let a = entity.transform;
        [a[0], a[4], a[8], 0., a[1], a[5], a[9], 0., a[2], a[6], a[10], 0., a[3], a[7], a[11], 1.]
    }

    fn build_ray_index(&self, layer: Handle, visibility: Option<([u16;2],u32)>) -> Result<index::SceneIndex> {
        let view = self.value(layer)?;
        if view.ty() != "ViewLayer" {
            return Err(ShimError::value("expected a ViewLayer"));
        }
        let mut roots = HashSet::new();
        let mut has_instances = false;
        let mut items = Vec::new();
        let mut fallback = Vec::new();
        let mut evaluated = None;
        let mut cache = self.doc.cache.ray_meshes.lock().unwrap_or_else(|e| e.into_inner());
        for (order, base) in view.list("object_bases").enumerate() {
            let base_flags=base.int("flag");
            let Some(v) = base.follow("object") else { continue; };
            if let Some(([local_view,local_collections],exclude))=visibility {
                let kind=1u32.checked_shl(v.int("type") as u32).unwrap_or(0);
                if base_flags&2==0 || exclude&kind!=0
                    || local_view!=0 && base.int("local_view_bits") as u16&local_view==0
                    || if local_collections!=0 {base.int("local_collections_bits") as u16&local_collections==0}else{base_flags&(1<<4)==0}
                {continue;}
            } else if base_flags&(1<<6)==0 {continue;}
            let flags = if v.field("visibility_flag").is_some() {
                v.int("visibility_flag")
            } else {
                v.int("restrictflag")
            };
            if flags & 1 != 0 { continue; }
            let object = self.handle(Key::id(v.old()))?;
            if flags & ((1 << 14) | (1 << 15)) != 0 { continue; }
            roots.insert(object.old());
            has_instances |= v.int("transflag") & (1 << 8) != 0;
            if !matches!(v.int("type"), 1..=5) { continue; }
            let doc = match evaluated {
                Some(doc) => doc,
                None => *evaluated.insert(self.doc.evaluation()?),
            };
            if let Some(item) = self.ray_index_item(doc, &mut cache, object, v, order) {
                items.push(item);
            } else {
                fallback.push((order, object));
            }
        }
        drop(cache);
        let incremental = fallback.is_empty() && !has_instances;
        Ok(index::SceneIndex::new(layer, visibility, items, roots, has_instances, fallback, incremental))
    }

    fn refit_ray_index(&self, scene: &mut index::SceneIndex, moved: &HashSet<u64>) -> Result<bool> {
        let mut evaluated = None;
        let mut cache = self.doc.cache.ray_meshes.lock().unwrap_or_else(|e| e.into_inner());
        for &old in moved {
            let Some(object) = scene.can_refit(old) else { continue; };
            let doc = match evaluated {
                Some(doc) => doc,
                None => *evaluated.insert(self.doc.evaluation()?),
            };
            let Some(item) = self.ray_index_item(doc, &mut cache, object, self.value(object)?, 0) else {
                return Ok(false);
            };
            scene.refit(old, item.rows, item.bounds);
        }
        Ok(true)
    }

    fn object_surface(&self, object: Handle) -> Result<Arc<Surface>> {
        self.ray_surface(object)?.ok_or_else(|| {
            ShimError::value(format!(
                "Object '{}' has no evaluated mesh data",
                self.value(object).map_or("", |v| v.id_name())
            ))
        })
    }

    pub fn object_ray_cast(
        &self,
        object: Handle,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
    ) -> Result<LocalHit> {
        let surface = self.object_surface(object)?;
        let Some(dir) = point(direction).try_normalize() else {
            return Ok(MISS);
        };
        let Some(hit) =
            surface
                .bvh
                .raycast(origin.map(f64::from), dir.to_array(), f64::from(distance))
        else {
            return Ok(MISS);
        };
        Ok((
            true,
            narrow(hit.point),
            narrow(hit.normal),
            surface.faces[hit.triangle as usize],
        ))
    }

    pub fn object_closest_point(
        &self,
        object: Handle,
        origin: [f32; 3],
        distance: f32,
    ) -> Result<LocalHit> {
        let surface = self.object_surface(object)?;
        let Some(hit) = surface
            .bvh
            .closest_point(origin.map(f64::from))
            .filter(|hit| hit.distance <= f64::from(distance))
        else {
            return Ok(MISS);
        };
        let [a, b, c] = surface
            .bvh
            .triangle(hit.triangle)
            .expect("hit belongs to its BVH")
            .map(DVec3::from_array);
        let normal = (b - a).cross(c - a).normalize_or_zero().to_array();
        Ok((
            true,
            narrow(hit.point),
            narrow(normal),
            surface.faces[hit.triangle as usize],
        ))
    }

    /// Ray cast against the session's active view layer.
    pub fn scene_ray_cast(
        &self,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
    ) -> Result<Option<SceneSurfaceHit>> {
        self.scene_ray_cast_layer(self.view_layer()?, origin, direction, distance)
    }
    pub fn scene_ray_cast_layer(
        &self,
        view_layer: Handle,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
    ) -> Result<Option<SceneSurfaceHit>> {
        self.cast_layer(view_layer, None, origin, direction, distance, false, |_| true)
    }

    /// Ray cast with optional viewport visibility: local view/collection bits and excluded object types.
    pub fn scene_ray_cast_layer_view(
        &self,
        view_layer: Handle,
        visibility: Option<([u16;2],u32)>,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
    ) -> Result<Option<SceneSurfaceHit>> {
        self.cast_layer(view_layer, visibility, origin, direction, distance, false, |_| true)
    }

    pub fn scene_ray_cast_edit_view(
        &self,
        view_layer:Handle,
        visibility:Option<([u16;2],u32)>,
        origin:[f32;3],
        direction:[f32;3],
        distance:f32,
    )->Result<Option<SceneSurfaceHit>> {
        self.cast_layer(view_layer,visibility,origin,direction,distance,true, |_| true)
    }

    /// Pick from the viewport index without allowing rejected bases to occlude eligible ones.
    pub fn scene_ray_pick_layer_view(
        &self, view_layer: Handle, visibility: Option<([u16; 2], u32)>,
        origin: [f32; 3], direction: [f32; 3], distance: f32,
        accept: impl FnMut(Handle) -> bool,
    ) -> Result<Option<SceneSurfaceHit>> {
        self.cast_layer(view_layer, visibility, origin, direction, distance, false, accept)
    }

    /// Use the same evaluated scene BVH, restricted to bases in the requested pass.
    /// An instance is filtered by its outermost instancer, like a viewport draw pass.
    pub fn scene_ray_cast_layer_filtered(
        &self,
        view_layer: Handle,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
        accept: impl FnMut(Handle) -> bool,
    ) -> Result<Option<SceneSurfaceHit>> {
        self.cast_layer(view_layer, None, origin, direction, distance, false, accept)
    }

    fn cast_layer(
        &self,
        view_layer: Handle,
        visibility: Option<([u16;2],u32)>,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
        edit_cage:bool,
        mut accept: impl FnMut(Handle) -> bool,
    ) -> Result<Option<SceneSurfaceHit>> {
        let Some(dir) = point(direction).try_normalize() else {
            return Ok(None);
        };
        let origin = point(origin);
        let mut cache = std::mem::take(&mut *self.doc.cache.ray_scene.lock().unwrap_or_else(|e| e.into_inner()));
        cache.select(self.doc_generation(), view_layer, visibility);
        let SceneCache { scene, moved, .. } = &mut cache;
        if let Some(index) = scene
            && !self.refit_ray_index(index, moved)?
        {
            *scene = None;
        }
        moved.clear();
        if scene.is_none() {
            *scene = Some(self.build_ray_index(view_layer, visibility)?);
        }
        let scene = scene.as_ref().expect("ray index was built");
        let mut surfaces = HashMap::<Handle, Option<Arc<Surface>>>::new();
        let mut closest = None;
        let mut limit = f64::from(distance);
        let mut test = |object: Handle, rows: [f32; 16]| -> Result<()> {
            let matrix = DMat4::from_cols_array(&rows.map(f64::from));
            if matrix.determinant() == 0. {
                return Ok(());
            }
            let inverse = matrix.inverse();
            let local_origin = inverse.transform_point3(origin);
            // Retaining the direction's length keeps the ray's t in world-space units.
            let local_dir = inverse.transform_vector3(dir);
            if !local_dir.is_finite() || !local_origin.is_finite() {
                return Ok(());
            }
            let surface = match surfaces.entry(object) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(if edit_cage {self.edit_cage_surface(object)?}else{self.ray_surface(object)?})
                }
            };
            let Some(surface) = surface else {
                return Ok(());
            };
            let Some(hit) =
                surface
                    .bvh
                    .raycast(local_origin.to_array(), local_dir.to_array(), limit)
            else {
                return Ok(());
            };
            if hit.t < limit {
                limit = hit.t;
                let normal = inverse
                    .transpose()
                    .transform_vector3(DVec3::from_array(hit.normal))
                    .normalize_or_zero();
                closest = Some(SceneSurfaceHit {
                    object,
                    position: narrow((origin + hit.t * dir).to_array()),
                    normal: narrow(normal.to_array()),
                    polygon: surface.faces[hit.triangle as usize],
                    matrix: rows,
                });
            }
            Ok(())
        };
        let candidates = scene.candidates(origin.to_array(), dir.to_array(), f64::from(distance));
        let mut fallback = scene.fallback.iter().peekable();
        for i in candidates {
            let item = scene.items[i];
            while let Some(&&(order, object)) = fallback.peek() {
                if order >= item.order { break; }
                fallback.next();
                if accept(object) { test(object, self.ray_matrix(object)?)?; }
            }
            if accept(item.object) { test(item.object, item.rows)?; }
        }
        for &(_, object) in fallback {
            if accept(object) { test(object, self.ray_matrix(object)?)?; }
        }
        if scene.has_instances {
            let file = self.document();
            let all: Vec<_> = file.objects().collect();
            for instance in file.collection_instances_with(
                &all,
                &scene.root_objects,
                InstanceMode::Viewport,
                Default::default(),
            )? {
                if instance.visibility.hide_viewport
                    || instance.visibility.hide_surface_pick
                    || instance.visibility.hide_raycast
                {
                    continue;
                }
                let root=self.handle(Key::id(instance.path[0]))?;
                if !accept(root) {continue;}
                let object = self.handle(Key::id(instance.object_old()))?;
                if self.kind(object)? == Kind::Object {
                    test(
                        object,
                        *instance
                            .matrix
                            .as_flattened()
                            .first_chunk::<16>()
                            .expect("4x4 matrix"),
                    )?;
                }
            }
        }
        *self.doc.cache.ray_scene.lock().unwrap_or_else(|e| e.into_inner()) = cache;
        Ok(closest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::ResetSpec;

    type Hit = (String, [f32; 3], [f32; 3], i32, [f32; 16]);

    fn hit(engine: &NativeEngine, x: f32, y: f32) -> Result<Option<Hit>> {
        let hit = engine.scene_ray_cast([x, y, 8.], [0., 0., -1.], 20.)?;
        hit.map(|h| {
            let name = engine.value(h.object)?.id_name().to_string();
            Ok((name, h.position, h.normal, h.polygon, h.matrix))
        }).transpose()
    }

    #[test]
    fn evaluated_rays_follow_changed_bevel_and_keep_diagnostics() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(&ResetSpec {
            factory: true,
            ..Default::default()
        }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let bevel = engine.create_modifier(cube, "BEVEL", "Round")?;
        engine.set_json(bevel, "width", 0.08.into())?;
        let first = hit(&engine, 0.9, 0.9)?;
        assert!(first.is_some());
        assert_eq!(hit(&engine, 0.9, 0.9)?, first);

        engine.set_json(bevel, "width", 0.4.into())?;
        let moved = hit(&engine, 0.9, 0.9)?;
        assert_ne!(first, moved);
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        assert_eq!(moved, hit(&reopened, 0.9, 0.9)?);

        let directory = tempfile::tempdir()?;
        super::super::eval::missing_dynamic_paint_cache(&mut engine, cube, directory.path())?;
        let sampled = |engine: &NativeEngine, object| -> Result<Vec<String>> {
            let mut warnings = Vec::new();
            engine.object_polygon_mesh_in(object, true, &mut warnings, None)?;
            Ok(warnings)
        };
        let warnings = sampled(&engine, cube)?;
        assert!(warnings.iter().any(|warning| warning.contains("Cube")
            && warning.contains("missing Dynamic Paint cache")));
        assert_eq!(sampled(&engine, cube)?, warnings);
        engine.set_json(cube, "name", "Rounded".into())?;
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let after = sampled(&engine, cube)?;
        assert_eq!(after, sampled(&reopened, reopened.find(Kind::Object, "Rounded")?)?);
        assert!(after.iter().any(|warning| warning.contains("Rounded")));
        Ok(())
    }

    #[test]
    fn refitted_scene_rays_match_fresh_evaluation() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(&ResetSpec {
            factory: true,
            ..Default::default()
        }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let data = engine.ptr(cube, "data")?.unwrap();
        let copy = engine.create_object("Other", Some(data))?;
        engine.set_vec(copy, "location", &[5., 0., 0.])?;
        assert_eq!(hit(&engine, 0., 0.)?.unwrap().0, "Cube");
        let start = engine.checkpoint();
        let mut seed = 19_u32;
        for _ in 0..16 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let x = ((seed >> 24) % 11) as f32 - 5.;
            engine.set_vec(cube, "location", &[x, 0., 0.])?;
            engine.set_vec(cube, "scale", &[2., 0.5, 1.])?;
            let reopened = NativeEngine::from_bytes(engine.exact_save())?;
            for p in [-5.0, -2.0, 0.0, 2.0, 5.0] {
                assert_eq!(hit(&engine, p, 0.)?, hit(&reopened, p, 0.)?);
            }
        }
        engine.restore(&start)?;
        assert_eq!(hit(&engine, 0., 0.)?.unwrap().0, "Cube");
        assert_eq!(hit(&engine, 5., 0.)?.unwrap().0, "Other");
        Ok(())
    }
}
