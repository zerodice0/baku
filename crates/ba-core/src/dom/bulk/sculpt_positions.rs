use super::*;
use std::collections::HashMap;

#[path="sculpt_multires.rs"]
mod multires;
#[path="sculpt_dyntopo.rs"]
mod dyntopo;
use multires::{SculptGridColumns,SculptMultires};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SculptEvaluation {
    DirectMultires(Handle, ba_blend::multires::MultiresSettings),
    Derived { object: Handle, plan: u64, frame: i32, subframe: u32 },
}

fn tessellate_sculpt_faces(
    geometry: &ba_blend::mesh::Mesh, starts: &[usize], first: usize, triangles: &mut [[i32; 3]],
    hidden: &[i32],
) -> Result<()> {
    let count = starts.len() - 1;
    let base = starts[0];
    if count >= 8192 {
        let mid = count / 2;
        let (left, right) = triangles.split_at_mut(starts[mid] - base);
        let (a, b) = rayon::join(
            || tessellate_sculpt_faces(geometry, &starts[..=mid], first, left, hidden),
            || tessellate_sculpt_faces(geometry, &starts[mid..], first + mid, right, hidden),
        );
        return a.and(b);
    }
    let mut scratch = Vec::new();
    for (i, span) in starts.windows(2).enumerate() {
        let f = first + i;
        if hidden[f] != 0 { continue; }
        let corners = &geometry.corner_verts[geometry.face_offsets[f] as usize..geometry.face_offsets[f + 1] as usize];
        let out = &mut triangles[span[0] - base..span[1] - base];
        if let [a, b, c] = *corners {
            out[0] = [a, b, c];
        } else {
            if !crate::blend_bridge::apimesh_corner_tris(corners.len(), |i| geometry.positions[corners[i] as usize], &mut scratch) {
                return Err(ShimError::range("polygon tessellation work limit exceeded"));
            }
            for (dst, &tri) in out.iter_mut().zip(&scratch) {
                *dst = tri.map(|v| corners[v]);
            }
        }
    }
    Ok(())
}

pub(in crate::dom) struct SculptSurfaceCache {
    mesh: Handle,
    revision: Option<u64>,
    shape: Option<(u64,i64,Option<u64>)>,
    evaluation:Option<SculptEvaluation>,
    inverse_deform:Vec<glam::Mat3>,
    multires:Option<SculptMultires>,
    surface: ba_sculpt::SculptSurface,
}

impl NativeEngine {
    fn make_sculpt_surface(&self,h:Handle,revision:Option<u64>,shape:Option<(u64,i64,Option<u64>)>,
        evaluation:Option<SculptEvaluation>) -> Result<SculptSurfaceCache> {
        let _phase = ba_sculpt::trace_sculpt("surface construction");
        let (mesh, _) = self.mesh_and_object(h)?;
        let mesh = self.handle(Key::id(mesh.old()))?;
        let dyntopo=self.value(mesh)?.int("flag")&(1<<10)!=0;
        if dyntopo && shape.is_none() {
            let topology = self.make_sculpt_dynamic_topology(h, 1.)?;
            let surface = ba_sculpt::SculptSurface::from_dynamic_topology(&topology);
            return Ok(SculptSurfaceCache {mesh, revision, shape, evaluation,
                inverse_deform:Vec::new(), multires:None, surface});
        }
        let (mut geometry, grids) = {
            let _phase = ba_sculpt::trace_sculpt("surface geometry columns");
            let geometry = self.mesh_read_columns(mesh)?;
            let grids=if evaluation.is_some() && !dyntopo {self.sculpt_multires_columns(h,&geometry)?}else{None};
            (geometry, grids)
        };
        let (multires,coarse,hidden,hide_face,mask)=if let Some(columns)=grids {
            let SculptGridColumns{geometry:subdivided,grid,mask,hidden,hide_face}=columns;
            let topology=if let Some(cage)=&grid.cage {
                (cage.face_offsets.clone(),cage.corner_verts.clone())
            }else{
                (geometry.face_offsets,geometry.corner_verts)
            };
            geometry=subdivided;
            (Some(grid),Some(topology),hidden,hide_face,mask)
        }else{
            (None,None,self.foreach_get_ints(mesh,"vertices","hide",1)?,self.foreach_get_ints(mesh,"polygons","hide",1)?,
                self.mesh_paint_float_column(mesh,".sculpt_mask",MeshAttributeDomain::Point)?.unwrap_or_default())
        };
        if shape.is_some() && multires.is_none() {
            let points=self.mesh_shape_key_mix(h,mesh)?;
            if points.len()!=geometry.positions.len() {return Err(ShimError::value("shape key vertex count does not match sculpt mesh"));}
            geometry.positions=points.into();
        }
        let mut inverse_deform=Vec::new();
        if evaluation.is_some() && multires.is_none() && !dyntopo && let Some((positions,mut matrices))=
            self.object_crazyspace_cage(h,&geometry,shape.is_some(),&mut Vec::new())? {
            for matrix in &mut matrices {
                *matrix=matrix.inverse();
                if !matrix.is_finite(){return Err(ShimError::value("singular sculpt deformation matrix"));}
            }
            geometry.positions=positions.into();
            inverse_deform=matrices;
        }
        let tessellation = ba_sculpt::trace_sculpt("surface tessellation");
        let mut face_triangles = Vec::with_capacity(hide_face.len() + 1);
        let mut count = 0;
        for (span, &hidden) in geometry.face_offsets.windows(2).zip(&hide_face) {
            face_triangles.push(count);
            if hidden == 0 { count += (span[1] as usize - span[0] as usize).saturating_sub(2); }
        }
        face_triangles.push(count);
        let mut triangles = vec![[0; 3]; count];
        tessellate_sculpt_faces(&geometry, &face_triangles, 0, &mut triangles, &hide_face)?;
        drop(tessellation);
        let mut surface=ba_sculpt::SculptSurface::new(geometry.positions.into_vec(), geometry.face_offsets.into_vec(),
            geometry.corner_verts.into_vec(),hidden,mask,triangles,face_triangles,geometry.edges.into_vec());
        surface.set_face_materials(geometry.material_indices.into_vec());
        surface.set_smooth_corner_edges(&geometry.corner_edges);
        if let (Some(grid),Some((faces,corners)))=(&multires,coarse) {
            surface.set_grid_layout(grid.side,grid.vertices.clone(),faces.into_vec(),corners.into_vec());
        }
        Ok(SculptSurfaceCache {mesh,revision,shape,evaluation,inverse_deform,multires,surface})
    }

    pub fn sculpt_triangle_surface(&self,h:Handle,transform:glam::Mat4,evaluated:bool,
        warnings:&mut Vec<String>)->Result<Option<ba_sculpt::TriangleSurface>> {
        let mesh=if evaluated {
            let Some(mesh)=self.evaluated_polygon_mesh(h,warnings)? else{return Ok(None);};
            mesh
        }else{
            let mut mesh=self.mesh_read(h)?;
            let (data,_)=self.mesh_and_object(h)?;
            if data.ptr("key")!=0 {
                mesh.positions=self.mesh_shape_key_mix(h,self.handle(Key::id(data.old()))?)?.into();
            }
            mesh
        };
        triangle_surface(mesh,transform,None)
    }

    pub fn sculpt_collision_surfaces(&self,scene:Handle,target:Handle,roots:&HashSet<u64>,
        objects:impl IntoIterator<Item=(Handle,glam::Mat4)>) -> Result<Vec<ba_sculpt::TriangleSurface>> {
        let objects=objects.into_iter();
        let file=self.document();
        let has_instances=file.objects().any(|o|roots.contains(&o.old) && o.instance_collection!=0);
        if objects.size_hint().1==Some(0) && !has_instances{return Ok(Vec::new());}
        let file=file.clone_shared().with_evaluation(ba_blend::scene::InstanceMode::Viewport);
        let path=self.file_path();
        let directory=std::path::Path::new(&path).parent().unwrap_or_else(||std::path::Path::new("."));
        let data=self.value(scene)?;
        let frame=data.int("r.cfra") as f32+data.float("r.subframe");
        let previous_frame=self.sculpt_collider_times.filter(|&(s,time,_)|s==scene && time==frame)
            .and_then(|(_,_,previous)|previous);
        let mut history=crate::blend_bridge::PhysicsHistory::new(&file,directory);
        let error=|e:anyhow::Error|ShimError::invalid(format!("sculpt collision mesh: {e:#}"));
        let current=history.sample(frame).map_err(error)?;
        let previous=previous_frame.map(|time|history.sample(time).map_err(error)).transpose()?;
        let collision=|h:Handle|{
            let o=file.get(h.old())?;
            if o.int("type")!=1 || o.follow("pd").is_none_or(|v|v.int("deflect")==0){return None;}
            o.list("modifiers").find(|m|m.ty()=="CollisionModifierData")
                .filter(|m|m.int("modifier.mode")&1!=0).map(|m|m.old())
        };
        let mut colliders=Vec::new();
        let build=|h:Handle,m:u64,current_world:glam::Mat4,previous_world:Option<glam::Mat4>|->Result<_>{
            let mesh=current.cage(&file,h.old(),m).map_err(error)?;
            if let Some((previous,world))=previous.as_ref().zip(previous_world) {
                let old=previous.cage(&file,h.old(),m).map_err(error)?;
                if old.positions.len()==mesh.positions.len() && old.face_offsets.len()>1 {
                    let mut end=mesh.positions;
                    transform_points(&mut end,current_world);
                    return triangle_surface(old,world,Some(end.into_vec()));
                }
            }
            triangle_surface(mesh,current_world,None)
        };
        for (h,world) in objects {
            if h==target{continue;}
            if let Some(m)=collision(h){
                let prior=previous.as_ref().map(|f|f.world(&file,h.old()));
                colliders.extend(build(h,m,world,prior)?);
            }
        }
        if has_instances {
            let current_objects:Vec<_>=current.objects().collect();
            let instances=|objects:&[_]|file.collection_instances_with(objects,roots,ba_blend::scene::InstanceMode::Viewport,Default::default());
            let mut previous_instances=HashMap::new();
            if let Some(prior)=&previous {
                for instance in instances(&prior.objects().collect::<Vec<_>>())? {
                    previous_instances.insert((instance.path_files,instance.path),glam::Mat4::from_cols_array_2d(&instance.matrix));
                }
            }
            for instance in instances(&current_objects)? {
                if instance.visibility.hide_viewport || instance.object_old()==target.old(){continue;}
                let h=self.handle(Key::id(instance.object_old()))?;
                if let Some(m)=collision(h) {
                    let prior=previous_instances.remove(&(instance.path_files,instance.path));
                    colliders.extend(build(h,m,glam::Mat4::from_cols_array_2d(&instance.matrix),prior)?);
                }
            }
        }
        Ok(colliders)
    }

}

fn transform_points(positions:&mut[[f32;3]],transform:glam::Mat4) {
    for point in positions {*point=transform.transform_point3(glam::Vec3::from(*point)).to_array();}
}

fn triangle_surface(mut mesh:ba_blend::mesh::Mesh,transform:glam::Mat4,end:Option<Vec<[f32;3]>>)->Result<Option<ba_sculpt::TriangleSurface>> {
        let faces=mesh.face_offsets.len().saturating_sub(1);
        if faces==0{return Ok(None);}
        let mut triangles=Vec::with_capacity(mesh.corner_verts.len().saturating_sub(faces*2));
        let mut scratch=Vec::new();
        for w in mesh.face_offsets.windows(2) {
            let corners=&mesh.corner_verts[w[0] as usize..w[1] as usize];
            scratch.clear();
            if !crate::blend_bridge::apimesh_corner_tris(corners.len(),&|i|mesh.positions[corners[i] as usize],&mut scratch) {
                return Err(ShimError::range("sculpt target polygon tessellation work limit exceeded"));
            }
            triangles.extend(scratch.iter().map(|tri|tri.map(|i|corners[i])));
        }
        transform_points(&mut mesh.positions,transform);
        Ok(Some(if let Some(end)=end.filter(|end|*end!=mesh.positions){
            ba_sculpt::TriangleSurface::swept(mesh.positions.into_vec(),triangles,&end)
        }else{ba_sculpt::TriangleSurface::new(mesh.positions.into_vec(),triangles)}))
}

impl NativeEngine {
    pub fn sculpt_store_texture_sampling(&mut self,scene:Handle,sampling:ba_sculpt::TextureSampling) {
        self.sculpt_texture_sampling.insert(scene,sampling);
    }

    pub fn sculpt_brush_texture(&self,scene:Handle,brush:Handle)->Result<Option<impl Fn(glam::Vec3)->f32+use<>>> {
        let state=self.sculpt_texture_sampling.get(&scene).copied().unwrap_or_default();
        Ok(self.paint_brush_texture_slot(brush,false,false)?.map(|texture|move|p|texture.expand_intensity(p,state)))
    }

    pub fn paint_brush_texture(&self,brush:Handle,secondary:bool)->Result<Option<ba_sculpt::BrushTexture>> {
        self.paint_brush_texture_slot(brush,secondary,true)
    }

    fn paint_brush_texture_slot(&self,brush:Handle,secondary:bool,paint_area:bool)->Result<Option<ba_sculpt::BrushTexture>> {
        let brush=self.value(brush)?;
        let Some(mtex)=brush.field(if secondary{"mask_mtex"}else{"mtex"})else{return Ok(None);};
        let Some(tex)=mtex.follow("tex")else{return Ok(None);};
        let path=self.file_path();
        let dir=std::path::Path::new(&path).parent().unwrap_or(std::path::Path::new("."));
        let sample=crate::blend_bridge::paint_texture(tex,dir)
            .ok_or_else(||ShimError::unsupported("sculpt brush texture type"))?;
        let size=glam::Vec3::from(mtex.floats::<3>("size"));
        let offset=glam::Vec3::from(mtex.floats::<3>("ofs"));
        let axes=["projx","projy","projz"].map(|name|mtex.int(name).clamp(0,3) as usize);
        let bias=brush.float("texture_sample_bias");
        let mapping=mtex.int("brush_map_mode");
        let area=paint_area && mapping==3;
        Ok(Some(ba_sculpt::BrushTexture{
            mapping,rotation:mtex.float("rot"),angle_flags:mtex.int("brush_angle_mode"),random_angle:mtex.float("random_angle"),
            stencil_position:glam::Vec2::from(brush.floats::<2>(if secondary{"mask_stencil_pos"}else{"stencil_pos"})),
            stencil_size:glam::Vec2::from(brush.floats::<2>(if secondary{"mask_stencil_dimension"}else{"stencil_dimension"})),
            stroke_random:Vec::new(),
            sample:Box::new(move|p:glam::Vec3|{
                let p=if area {(p*size+offset).truncate().extend(0.)}else{p};
                let source=[0.,p.x,p.y,p.z];
                let projected=glam::Vec3::from(axes.map(|axis|source[axis]));
                let color=sample((projected+offset)*size);
                if area {
                    (color.truncate()+glam::Vec3::splat(bias)).extend(color.w-bias)
                }else{color.truncate().extend(color.w+bias)}
            }),
        }))
    }

    pub fn sculpt_gradient(&self,brush:Handle)->Result<Option<impl Fn(f32)->[f32;4]+use<>>> {
        let Some(storage)=self.value(brush)?.follow("gradient")else{return Ok(None);};
        let ramp=ba_blend::material::ColorRamp::from_storage(storage);
        let evaluator=crate::blend_bridge::ramp::Evaluator::new(&ramp)
            .map_err(|e|ShimError::invalid(format!("sculpt color gradient: {e}")))?;
        Ok(Some(move|t|evaluator.sample(t)))
    }

    pub fn sculpt_layer_base(&self,h:Handle)->Result<Option<ba_sculpt::LayerBase>> {
        let (mesh,_)=self.mesh_and_object(h)?;
        let attrs=collect_attrs(mesh,&mesh_counts(mesh)?)?;
        let Some(positions)=find_attr(&attrs,".sculpt_persistent_co",Some(DOMAIN_POINT),Some(DT_FLOAT3)) else{return Ok(None);};
        let Some(normals)=find_attr(&attrs,".sculpt_persistent_no",Some(DOMAIN_POINT),Some(DT_FLOAT3)) else{return Ok(None);};
        let displacement=find_attr(&attrs,".sculpt_persistent_disp",Some(DOMAIN_POINT),Some(DT_FLOAT))
            .map(|a|read_attr_floats(mesh,&a,None,1)).transpose()?.unwrap_or_default();
        Ok(Some(ba_sculpt::LayerBase{
            positions:read_attr_floats(mesh,&positions,None,3)?,
            normals:read_attr_floats(mesh,&normals,None,3)?,
            displacement,
        }))
    }

    pub fn sculpt_rebuild_index(&mut self, h: Handle) -> Result<()> {
        let (mesh, _) = self.mesh_and_object(h)?;
        if self.sculpt_surface_cache.as_ref().is_some_and(|cache|cache.mesh.old()==mesh.old()) {
            self.sculpt_surface_cache = None;
        }
        Ok(())
    }

    pub fn prepare_sculpt_surface(&mut self, h: Handle) {
        // Mode entry is also legal for meshes whose evaluated surface cannot
        // be sculpted. Report that evaluation error only at the requesting tool.
        if let Ok(cache) = self.sculpt_surface(h) {
            self.sculpt_surface_cache = Some(cache);
        }
    }

    fn sculpt_surface(&mut self, h: Handle) -> Result<SculptSurfaceCache> {
        let (mesh, object) = self.mesh_and_object(h)?;
        let mesh_handle = self.handle(Key::id(mesh.old()))?;
        let revision = mesh.file().id_revision(mesh.old());
        let shape=mesh.follow("key").map(|k|(
            k.old(),object.map_or(0,|o|o.int("shapenr")|(o.int("shapeflag")<<32)),k.file().id_revision(k.old()),
        ));
        let evaluation = if let Some((modifier, settings)) = self.direct_sculpt_multires_stage(h)? {
            // Without a modifier prefix the sculpt grids only depend on the
            // mesh columns and this modifier, not paint or scene metadata.
            Some(SculptEvaluation::DirectMultires(modifier, settings))
        } else {
            object.is_some_and(|ob|ob.list("modifiers").any(|m|m.int("modifier.mode")&1!=0))
                .then(||SculptEvaluation::Derived { object: h, plan: self.doc.plan_rev,
                    frame: self.frame(), subframe: self.subframe().to_bits() })
        };
        match self.sculpt_surface_cache.take() {
            Some(cache) if cache.mesh==mesh_handle && cache.revision==revision &&
                cache.shape==shape && cache.evaluation==evaluation=>Ok(cache),
            _=>self.make_sculpt_surface(h,revision,shape,evaluation),
        }
    }

    pub fn sculpt_mask_filter(&mut self, h: Handle, kind: &str, iterations: Option<usize>) -> Result<()> {
        let hidden = self.mesh_paint_int_column(h, ".hide_poly", MeshAttributeDomain::Face, true)?.unwrap_or_default();
        if !self.sculpt_uses_multires(h)?
            && let Ok(mut cache) = self.sculpt_surface(h)
        {
            let steps = iterations.unwrap_or_else(|| cache.surface.points().len() / 50_000 + 1);
            let mask = cache.surface.filter_mask(&hidden, kind, steps);
            self.mesh_attribute_set(h, ".sculpt_mask", MeshAttributeDomain::Point, MeshAttributeType::Float, MeshAttributeValues::Floats(mask))?;
            cache.revision = self.document().id_revision(cache.mesh.old());
            self.sculpt_surface_cache = Some(cache);
        } else {
            // Mask filtering uses the authored mesh for Multires and also
            // works on a base mesh that could not produce a sculpt surface.
            let mesh = self.mesh_read_columns(h)?;
            let steps = iterations.unwrap_or(mesh.positions.len() / 50_000 + 1);
            let hidden_vert = self.mesh_paint_int_column(h, ".hide_vert", MeshAttributeDomain::Point, true)?.unwrap_or_default();
            let mut mask = self.mesh_paint_float_column(h, ".sculpt_mask", MeshAttributeDomain::Point)?
                .unwrap_or_else(|| vec![0.; mesh.positions.len()]);
            ba_sculpt::filter_mask(ba_sculpt::Faces { offsets: &mesh.face_offsets, verts: &mesh.corner_verts },
                &hidden, &hidden_vert, &mut mask, kind, steps);
            self.mesh_attribute_set(h, ".sculpt_mask", MeshAttributeDomain::Point, MeshAttributeType::Float, MeshAttributeValues::Floats(&mask))?;
        }
        Ok(())
    }

    pub fn sculpt_edit_face_sets(&mut self, h: Handle, sets: &[i32], active: i32, grow: bool, all: bool) -> Result<()> {
        let hidden = if all { Vec::new() } else {
            self.mesh_paint_int_column(h, ".hide_poly", MeshAttributeDomain::Face, true)?.unwrap_or_default()
        };
        let (updated, cache) = if !self.sculpt_uses_multires(h)? && let Ok(cache) = self.sculpt_surface(h) {
            (cache.surface.edit_face_sets(sets, &hidden, active, grow, all), Some(cache))
        } else {
            let mesh = self.mesh_read_columns(h)?;
            let faces = ba_sculpt::Faces { offsets: &mesh.face_offsets, verts: &mesh.corner_verts };
            (ba_sculpt::edit_face_sets(faces, mesh.positions.len(), sets, &hidden, active, grow, all), None)
        };
        if updated != sets {
            self.mesh_attribute_set(h, ".sculpt_face_set", MeshAttributeDomain::Face, MeshAttributeType::Int, MeshAttributeValues::Ints(&updated))?;
        }
        if let Some(mut cache) = cache {
            cache.revision = self.document().id_revision(cache.mesh.old());
            self.sculpt_surface_cache = Some(cache);
        }
        Ok(())
    }

    pub fn sculpt_surface_replace_mask(&mut self,h:Handle,mask:&[f32])->Result<()> {
        self.sculpt_apply_stroke(h,|surface,attributes|{
            attributes.masks=surface.replace_mask(mask);
            Vec::new()
        })
    }

    pub fn sculpt_surface_replace_sets(&mut self,h:Handle,before:&[i32],after:&[i32])->Result<()> {
        self.sculpt_apply_stroke(h,|_,attributes|{
            attributes.face_sets=after.iter().zip(before).enumerate().filter_map(|(f,(&v,&old))|
                (v!=old).then_some((f,v))).collect();
            Vec::new()
        })
    }

    pub fn sculpt_surface_mask(&mut self,h:Handle)->Result<Vec<f32>> {
        let cache=self.sculpt_surface(h)?;
        let mut masks=cache.surface.masks().to_vec();
        masks.resize(cache.surface.points().len(),0.);
        self.sculpt_surface_cache=Some(cache);
        Ok(masks)
    }

    pub fn sculpt_expand_preview(&mut self,h:Handle,s:&ba_sculpt::ExpandSettings<'_>,snap:bool)
        ->Result<(Vec<bool>,HashSet<i32>)> {
        let cache=self.sculpt_surface(h)?;
        let result=cache.surface.expand(s);
        let sets=if snap{cache.surface.expand_fully_enabled_sets(s.face_sets,&result.enabled)}else{HashSet::new()};
        self.sculpt_surface_cache=Some(cache);
        Ok((result.enabled,sets))
    }

    pub fn sculpt_expand(&mut self,h:Handle,s:&ba_sculpt::ExpandSettings<'_>)->Result<ba_sculpt::Expanded> {
        let cache=self.sculpt_surface(h)?;
        let output=cache.surface.expand(s);
        if let Some(p)=output.pivot {self.sculpt_pivots.insert(h,p);}
        self.sculpt_surface_cache=Some(cache);
        Ok(output)
    }

    pub fn sculpt_position_pivot(&mut self,h:Handle,run:impl FnOnce(&ba_sculpt::SculptSurface,[f32;3])->Option<[f32;3]>)->Result<()> {
        let cache=self.sculpt_surface(h)?;
        let previous=self.sculpt_pivots.get(&h).copied().unwrap_or_default();
        if let Some(next)=run(&cache.surface,previous) {
            self.sculpt_pivots.insert(h,next);
        }
        self.sculpt_surface_cache=Some(cache);
        Ok(())
    }

    pub fn sculpt_surface_elements(&mut self,h:Handle,start:glam::Vec3,end:glam::Vec3,accept:impl Fn(glam::Vec3)->bool)->Result<Option<(usize,usize)>> {
        let mut cache=self.sculpt_surface(h)?;
        let hit=cache.surface.elements_under_ray(start,end,accept);
        if let Some(hit)=hit {cache.surface.set_active_element(hit);}
        self.sculpt_surface_cache=Some(cache);
        Ok(hit)
    }

    pub fn sculpt_surface_ray_geometry(&mut self,h:Handle,start:glam::Vec3,end:glam::Vec3,
        accept:impl Fn(glam::Vec3)->bool)->Result<Option<(glam::Vec3,glam::Vec3)>> {
        let cache=self.sculpt_surface(h)?;
        let hit=cache.surface.ray_geometry(start,end,accept);
        self.sculpt_surface_cache=Some(cache);
        Ok(hit)
    }

    pub fn sculpt_surface_bounds(&mut self,h:Handle)->Result<Option<(glam::Vec3,glam::Vec3)>> {
        let cache=self.sculpt_surface(h)?;
        let points=cache.surface.points();
        let bounds=points.first().map(|&p|{
            let p=glam::Vec3::from(p);
            points[1..].iter().fold((p,p),|(min,max),&p|{
                let p=glam::Vec3::from(p);
                (min.min(p),max.max(p))
            })
        });
        self.sculpt_surface_cache=Some(cache);
        Ok(bounds)
    }

    pub fn sculpt_surface_depth(&mut self,h:Handle,coeff:glam::Vec3,offset:f32)->Result<(f32,f32)> {
        let cache=self.sculpt_surface(h)?;
        let result=cache.surface.points().iter().fold((f32::INFINITY,f32::NEG_INFINITY),|(lo,hi),&p|{
            let d=coeff.dot(glam::Vec3::from(p))+offset;
            (lo.min(d),hi.max(d))
        });
        self.sculpt_surface_cache=Some(cache);
        Ok(result)
    }

    pub fn sculpt_surface_point_position(&mut self,h:Handle,vertex:usize)->Result<Option<[f32;3]>> {
        let cache=self.sculpt_surface(h)?;
        let result=cache.surface.point_position(vertex);
        self.sculpt_surface_cache=Some(cache);
        Ok(result)
    }

    pub fn sculpt_last_active_element(&mut self,h:Handle)->Result<Option<(usize,usize)>> {
        let cache=self.sculpt_surface(h)?;
        let hit=cache.surface.last_active_element();
        self.sculpt_surface_cache=Some(cache);
        Ok(hit)
    }

    pub fn sculpt_filter_automask(&mut self,h:Handle,settings:&ba_sculpt::StrokeAutomask,hit:Option<(usize,usize)>,view:glam::Vec3)->Result<Vec<f32>> {
        let cache=self.sculpt_surface(h)?;
        let factors=cache.surface.filter_automask(settings,hit.or_else(||cache.surface.last_active_element()),view);
        self.sculpt_surface_cache=Some(cache);
        Ok(factors)
    }

    pub fn sculpt_vertex_under_ray(&mut self,h:Handle,start:glam::Vec3,end:glam::Vec3,accept:impl Fn(glam::Vec3)->bool)->Result<Option<usize>> {
        let cache=self.sculpt_surface(h)?;
        let hit=cache.surface.vertex_under_ray(start,end,accept);
        self.sculpt_surface_cache=Some(cache);
        Ok(hit)
    }

    /// Loan the indexed surface to a modal tool without changing the document.
    /// Returning it with no writes keeps the warm index after cancellation.
    pub fn sculpt_preview_surface(&mut self,h:Handle)->Result<(
        ba_sculpt::SculptSurface,
        impl FnOnce(&mut Self,ba_sculpt::SculptSurface,
            Option<(Vec<ba_sculpt::SculptPositionChange>,ba_sculpt::SculptStrokeAttributes)>)->Result<()>+Send+use<>,
    )> {
        let SculptSurfaceCache{mesh,revision,shape,evaluation,inverse_deform,multires,surface}=self.sculpt_surface(h)?;
        let finish=move|e:&mut Self,surface,writes|{
            let cache=SculptSurfaceCache{mesh,revision,shape,evaluation,inverse_deform,multires,surface};
            if let Some((rows,attributes))=writes {e.sculpt_write_stroke(h,cache,rows,attributes)}
            else {e.sculpt_surface_cache=Some(cache);Ok(())}
        };
        Ok((surface,finish))
    }

    pub fn sculpt_apply_positions(&mut self,h:Handle,run:impl FnOnce(&mut ba_sculpt::SculptSurface)->Vec<ba_sculpt::SculptPositionChange>)->Result<()> {
        self.sculpt_apply_stroke(h,|surface,_|run(surface))
    }

    pub fn sculpt_apply_stroke(&mut self,h:Handle,run:impl FnOnce(&mut ba_sculpt::SculptSurface,&mut ba_sculpt::SculptStrokeAttributes)->Vec<ba_sculpt::SculptPositionChange>)->Result<()> {
        self.sculpt_apply_dynamic_stroke(h,None,false,run)
    }

    pub fn sculpt_apply_dynamic_stroke(&mut self,h:Handle,detail:Option<(ba_sculpt::DyntopoDetail,f32)>,bmesh_boundary:bool,
        run:impl FnOnce(&mut ba_sculpt::SculptSurface,&mut ba_sculpt::SculptStrokeAttributes)->Vec<ba_sculpt::SculptPositionChange>)->Result<()> {
        let mut attributes=ba_sculpt::SculptStrokeAttributes::default();
        if let Some((detail,width))=detail{
            attributes.dynamic_topology=Some((self.make_sculpt_dynamic_topology(h,width.max(f32::EPSILON))?,detail));
        }
        let mut cache = {
            let _phase = ba_sculpt::trace_sculpt("surface acquisition");
            self.sculpt_surface(h)?
        };
        if bmesh_boundary && !cache.surface.has_bmesh_boundary() {
            let topology = self.make_sculpt_dynamic_topology(h, 1.)?;
            cache.surface.set_bmesh_boundary(&topology);
        }
        let rows=run(&mut cache.surface,&mut attributes);
        if attributes.dynamic_failed{return Err(ShimError::range("dynamic topology work overflow"));}
        if let Some((topology,_))=attributes.dynamic_topology.take() && topology.changed{
            return self.write_sculpt_dynamic_topology(h,topology);
        }
        self.sculpt_write_stroke(h,cache,rows,attributes)
    }

    fn sculpt_write_stroke(&mut self,h:Handle,mut cache:SculptSurfaceCache,
        rows:Vec<ba_sculpt::SculptPositionChange>,attributes:ba_sculpt::SculptStrokeAttributes)->Result<()> {
        let _phase = ba_sculpt::trace_sculpt("document stroke commit");
        if let Some(grid)=&cache.multires {
            if !rows.is_empty() || !attributes.masks.is_empty() || !attributes.face_sets.is_empty(){
            self.transaction(|e|{
                if !rows.is_empty() {
                    let patched = if let Some(frame) = &grid.displacement {
                        let _phase = ba_sculpt::trace_sculpt("multires sparse displacement");
                        e.object_multires_patch_sculpt_rows(cache.mesh, grid.modifier, grid.side, &grid.vertices, frame, &rows)?
                    } else { false };
                    if !patched {
                        let _phase = ba_sculpt::trace_sculpt("multires reshape");
                        if !e.object_multires_reshape_from_cage(h, grid.modifier, grid.level, cache.surface.points(), grid.cage.as_ref())? {
                            return Err(ShimError::invalid("multires reshape rejected the sculpt grid"));
                        }
                    }
                }
                e.sculpt_write_multires_mask(h,grid,&attributes.masks)?;
                let mut sets=std::collections::BTreeMap::new();
                for &(f,id) in &attributes.face_sets {
                    sets.insert(grid.face_offsets.partition_point(|&start|start as usize<=f)-1,id);
                }
                e.sculpt_patch_rows(h,".sculpt_face_set",MeshAttributeDomain::Face,MeshAttributeType::Int,
                    DT_INT32,&sets.into_iter().collect::<Vec<_>>(),1,
                    |mesh,attr|read_attr_ints(mesh,attr,None,1),|v|MeshAttributeValues::Ints(v),
                    |i:i32,endian|match endian{Endian::Little=>i.to_le_bytes(),Endian::Big=>i.to_be_bytes()})
            })?;
            }
            // At the top level each sculpt row maps directly to stored grid
            // displacements. Lower levels transport detail to a refined cage.
            if rows.is_empty() || grid.displacement.is_some() {
                cache.revision=self.document().id_revision(cache.mesh.old());
                if let Some(SculptEvaluation::Derived { plan, .. }) = &mut cache.evaluation {
                    *plan = self.doc.plan_rev;
                }
                self.sculpt_surface_cache=Some(cache);
            }
            return Ok(());
        }
        if !rows.is_empty() {
            if cache.shape.is_some() || !cache.inverse_deform.is_empty() {
                let deltas:Vec<_>=rows.into_iter().map(|row|{
                    let delta=glam::Vec3::from(row.after)-glam::Vec3::from(row.before);
                    let delta=cache.inverse_deform.get(row.vertex).map_or(delta,|m|*m*delta);
                    (row.vertex,delta.to_array())
                }).collect();
                if let Some((key,flags,_))=cache.shape {
                    self.sculpt_patch_shape_keys(h,key,flags as i32-1,&deltas)?;
                    cache.shape=Some((key,flags,self.document().id_revision(key)));
                }else{
                    self.sculpt_translate_mesh_rows(h,&deltas)?;
                }
            }else{
                self.mesh_patch_position_rows(h,rows.len(),|i|(rows[i].vertex,rows[i].after))?;
            }
        }
        self.sculpt_patch_rows(h,".sculpt_mask",MeshAttributeDomain::Point,MeshAttributeType::Float,
            DT_FLOAT,&attributes.masks,0.,
            |mesh,attr|read_attr_floats(mesh,attr,None,1),|v|MeshAttributeValues::Floats(v),
            |f:f32,endian|match endian{Endian::Little=>f.to_le_bytes(),Endian::Big=>f.to_be_bytes()})?;
        self.sculpt_patch_rows(h,".sculpt_face_set",MeshAttributeDomain::Face,MeshAttributeType::Int,
            DT_INT32,&attributes.face_sets,1,
            |mesh,attr|read_attr_ints(mesh,attr,None,1),|v|MeshAttributeValues::Ints(v),
            |i:i32,endian|match endian{Endian::Little=>i.to_le_bytes(),Endian::Big=>i.to_be_bytes()})?;
        self.sculpt_patch_rows(h,".sculpt_persistent_disp",MeshAttributeDomain::Point,MeshAttributeType::Float,
            DT_FLOAT,&attributes.layer,0.,
            |mesh,attr|read_attr_floats(mesh,attr,None,1),|v|MeshAttributeValues::Floats(v),
            |f:f32,endian|match endian{Endian::Little=>f.to_le_bytes(),Endian::Big=>f.to_be_bytes()})?;
        if attributes.ensure_color {self.sculpt_stroke_write_colors(h,&attributes.colors)?;}
        cache.revision = self.document().id_revision(cache.mesh.old());
        self.sculpt_surface_cache = Some(cache);
        Ok(())
    }
    pub(super) fn sculpt_patch_rows<T:Copy,const N:usize>(&mut self,h:Handle,name:&str,domain:MeshAttributeDomain,ty:MeshAttributeType,
        data_type:i64,rows:&[(usize,T)],default:T,read:impl Fn(ba_blend::Value<'_>,&AttrInfo)->Result<Vec<T>>,
        encode:impl for<'a> Fn(&'a [T])->MeshAttributeValues<'a>,bytes_for:impl Fn(T,Endian)->[u8;N])->Result<()> {
        if rows.is_empty(){return Ok(());}
        let (mesh,_)=self.mesh_and_object(h)?;
        let mesh_old=mesh.old();
        let counts=mesh_counts(mesh)?;
        let endian=mesh.header().endian;
        let attrs=collect_attrs(mesh,&counts)?;
        let attr=find_attr(&attrs,name,Some(domain.code()),Some(data_type));
        let attr=match attr {
            Some(attr) if !attr.single=>attr,
            attr=>{
                let mut values=attr.map_or_else(||Ok(vec![default;domain.count(&counts)]),|a|read(mesh,&a))?;
                for &(i,value) in rows {values[i]=value;}
                return self.mesh_attribute_set(h,name,domain,ty,encode(&values));
            }
        };
        let key=Key::data(mesh_old,attr.values_old);
        let raw=mesh.local_block_meta(attr.values_old).is_some_and(|v|v.sdna==0);
        let kind=mesh_row_kind(name,domain.code(),data_type);
        self.writable(h)?;
        self.writable(self.handle(Key::id(mesh_old))?)?;
        self.edit(|edit|{
            let mut bytes=Vec::new();
            let mut from=0;
            while from<rows.len() {
                let mut to=from+1;
                while to<rows.len() && rows[to].0==rows[to-1].0+1 {to+=1;}
                let first=rows[from].0;
                let last=rows[to-1].0+1;
                bytes.clear();
                for &(_,value) in &rows[from..to] {
                    bytes.extend_from_slice(&bytes_for(value,endian));
                }
                if raw {
                    edit.patch_data(key,first*N,&bytes)?;
                    if let Some(kind)=kind{edit.note_mesh_row(mesh_old,kind,first..last);}
                }else{
                    edit.bytes_mut(key)?.get_mut(first*N..last*N)
                        .ok_or_else(||ShimError::range("sculpt row exceeds attribute block"))?.copy_from_slice(&bytes);
                }
                from=to;
            }
            if attr.storage_type==0 {clear_array_sharing(edit,mesh_old,attr.data_ptr)?;}
            Ok(())
        })
    }

    /// Positions sculpt tools read when the mesh has shape keys: the displayed mix.
    pub fn sculpt_key_positions(&self,h:Handle)->Result<Option<Vec<[f32;3]>>> {
        let (mesh,_)=self.mesh_and_object(h)?;
        if mesh.ptr("key")==0{return Ok(None);}
        let mesh=self.handle(Key::id(mesh.old()))?;
        Ok(Some(self.mesh_shape_key_mix(h,mesh)?))
    }

    /// Move points of a mesh with shape keys by editing its active key and the keys that follow it.
    pub fn sculpt_translate_keys(&mut self,h:Handle,deltas:&[(usize,[f32;3])])->Result<()> {
        if deltas.is_empty(){return Ok(());}
        let (mesh,object)=self.mesh_and_object(h)?;
        let key=mesh.ptr("key");
        let active=object.map_or(0,|o|o.int("shapenr") as i32-1);
        self.sculpt_patch_shape_keys(h,key,active,deltas)
    }

    fn sculpt_translate_mesh_rows(&mut self,h:Handle,deltas:&[(usize,[f32;3])])->Result<()> {
        let (mesh,_)=self.mesh_and_object(h)?;
        let plan=resolve_write_target(mesh,"vertices","co")?;
        let Location::Existing{old,offset,stride,..}=plan.location else {
            return Err(ShimError::missing("mesh vertex positions"));
        };
        let positions=deltas.iter().map(|&(i,d)|{
            check_mesh_row(i,plan.count)?;
            let row=if plan.single{0}else{i};
            let mut bytes=[0;12];
            mesh.file().read_local_payload(mesh.old(),old,offset+row*stride,&mut bytes)
                .ok_or_else(||ShimError::range("mesh position row"))?;
            let position=std::array::from_fn(|a|{
                let raw=bytes.as_chunks::<4>().0[a];
                let p=match plan.endian{Endian::Little=>f32::from_le_bytes(raw),Endian::Big=>f32::from_be_bytes(raw)};
                p+d[a]
            });
            Ok((i,position))
        }).collect::<Result<Vec<_>>>()?;
        self.mesh_patch_positions(h,&positions)
    }

    pub(in crate::dom) fn sculpt_patch_shape_keys(&mut self,h:Handle,key:u64,active:i32,deltas:&[(usize,[f32;3])])->Result<()> {
        let key_h=self.handle(Key::id(key))?;
        let k=self.value(key_h)?;
        let blocks:Vec<_>=k.list("block").collect();
        let Some(&block)=usize::try_from(active).ok().and_then(|i|blocks.get(i))else{
            return self.sculpt_translate_mesh_rows(h,deltas);
        };
        let basis=k.ptr("refkey")==block.old();
        let mut change=vec![false;blocks.len()];
        change[active as usize]=true;
        if k.int("type")==1 {
            while {
                let mut added=false;
                for (i,b) in blocks.iter().enumerate() {
                    if !change[i] && change.get(b.int("relative") as usize)==Some(&true) {
                        change[i]=true;
                        added=true;
                    }
                }
                added
            } {}
        }
        let blocks=blocks.into_iter().zip(change).filter_map(|(b,edit)|edit.then_some(b.ptr("data"))).collect::<Vec<_>>();
        self.writable(key_h)?;
        if basis {self.sculpt_translate_mesh_rows(h,deltas)?;}
        let endian=self.document().header().endian;
        self.edit(|edit|{
            let mut bytes=Vec::new();
            for old in blocks {
                let mut from=0;
                while from<deltas.len() {
                    let mut to=from+1;
                    while to<deltas.len() && deltas[to].0==deltas[to-1].0+1 {to+=1;}
                    let first=deltas[from].0;
                    let block=edit.file.local_payload(key,old)
                        .ok_or_else(||ShimError::missing("shape key coordinate block"))?;
                    bytes.clear();
                    for &(i,delta) in &deltas[from..to] {
                        let row=block.get(12*i..12*i+12).ok_or_else(||ShimError::range("shape key vertex index"))?;
                        for (raw,d) in row.chunks_exact(4).zip(delta) {
                            let raw:[u8;4]=raw.try_into().unwrap();
                            let p=match endian{Endian::Little=>f32::from_le_bytes(raw),Endian::Big=>f32::from_be_bytes(raw)};
                            bytes.extend_from_slice(&match endian{Endian::Little=>(p+d).to_le_bytes(),Endian::Big=>(p+d).to_be_bytes()});
                        }
                    }
                    edit.patch_data(Key::data(key,old),12*first,&bytes)?;
                    from=to;
                }
            }
            Ok(())
        })
    }

    /// Apply sorted, unique point updates in one edit, copying only touched DATA pages.
    pub fn mesh_patch_positions(&mut self, h: Handle, rows: &[(usize, [f32;3])]) -> Result<()> {
        let mesh_old=self.mesh_and_object(h)?.0.old();
        let revision=self.mesh_revision(mesh_old);
        self.mesh_patch_rows(h,"vertices","co",rows.len(),|i|rows[i])?;
        self.carry_live_mesh(mesh_old,revision,true);
        Ok(())
    }

    pub(in crate::dom) fn mesh_patch_affine_positions(
        &mut self, h: Handle, rows: &[usize], coordinates: &[[f32; 3]],
    ) -> Result<()> {
        let mesh = self.mesh_and_object(h)?.0;
        let mesh_old = mesh.old();
        let revision = self.mesh_revision(mesh_old);
        if rows.len() == mesh_counts(mesh)?.verts && rows.iter().copied().eq(0..rows.len()) {
            self.foreach_set_floats(h, "vertices", "co", coordinates.as_flattened())?;
        } else {
            self.mesh_patch_position_rows(h, coordinates.len(), |i| (rows[i], coordinates[i]))?;
        }
        self.carry_live_mesh(mesh_old, revision, true);
        Ok(())
    }

    pub fn mesh_patch_uvs(&mut self, h: Handle, layer: &str, rows: &[(usize, [f32; 2])]) -> Result<()> {
        self.mesh_patch_rows(h,&format!("uv_layers.{layer}"),"uv",rows.len(),|i|rows[i])
    }

    fn mesh_patch_position_rows(&mut self,h:Handle,len:usize,row:impl Fn(usize)->(usize,[f32;3])) -> Result<()> {
        self.mesh_patch_rows(h,"vertices","co",len,row)
    }

    fn mesh_patch_rows<const WIDTH:usize>(&mut self,h:Handle,collection:&str,property:&str,len:usize,
        row:impl Fn(usize)->(usize,[f32;WIDTH])) -> Result<()> {
        if len==0 {return Ok(());}
        let prepare = ba_sculpt::trace_sculpt("coordinate write target");
        let (mesh, object) = self.mesh_and_object(h)?;
        let mesh_old = mesh.old();
        let plan = resolve_write_target(mesh, collection, property)?;
        let mut previous=None;
        for i in 0..len {
            let (v,p)=row(i);
            if previous.is_some_and(|prev|prev>=v) || !p.into_iter().all(f32::is_finite){
                return Err(ShimError::value("expected sorted unique position rows with finite coordinates"));
            }
            previous=Some(v);
        }
        check_mesh_row(row(len-1).0, plan.count)?;
        self.writable(h)?;
        self.writable(self.handle(Key::id(mesh_old))?)?;
        self.check_driven(h, &format!("{collection}.{property}"))?;
        drop(prepare);
        let _phase = ba_sculpt::trace_sculpt("coordinate edit transaction");
        if plan.single || !matches!(plan.location, Location::Existing { .. }) {
            let mut positions = read_floats(mesh, object, collection, property, WIDTH)?;
            for (i,p) in (0..len).map(&row) { positions[WIDTH*i..WIDTH*(i+1)].copy_from_slice(&p); }
            let payload = encode_column(&plan, ColumnInput::Floats(&positions))?;
            return apply_plan(self, mesh_old, plan, payload);
        }
        let Location::Existing { old, offset, stride, attr } = plan.location else { unreachable!() };
        self.edit(|edit| {
            let _phase = ba_sculpt::trace_sculpt("copy touched coordinate pages");
            let key = Key::data(mesh_old, old);
            let raw = edit.file.local_block_meta(mesh_old, old)
                .ok_or_else(|| ShimError::removed("mesh position block missing"))?.sdna == 0;
            let changed_kind = if raw { attr.and_then(|a| a.kind) } else { None };
            let mut bytes = Vec::new();
            let mut from = 0;
            while from < len {
                let mut to = from + 1;
                let first = row(from).0;
                if stride == WIDTH * 4 {
                    while to < len && row(to).0==first+(to-from) {to+=1;}
                }
                let at = first.checked_mul(stride).and_then(|v| v.checked_add(offset))
                    .ok_or_else(|| ShimError::range("mesh row offset overflow"))?;
                bytes.clear();
                for (_,position) in (from..to).map(&row) {
                    for v in position {
                        bytes.extend_from_slice(&match plan.endian { Endian::Little => v.to_le_bytes(), Endian::Big => v.to_be_bytes() });
                    }
                }
                edit.patch_data(key, at, &bytes)?;
                if let Some(kind) = changed_kind {
                    edit.note_mesh_row(mesh_old, kind, first..first+to-from);
                }
                from = to;
            }
            if let Some(attr) = attr.filter(|a| a.storage_type == 0) { clear_array_sharing(edit, mesh_old, attr.data_ptr)?; }
            Ok(())
        })
    }
}
