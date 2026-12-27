mod extract;
mod field;
mod flow;
mod integer;
mod math;
mod positions;
mod quotient;
mod subdivide;
mod surface;
mod topology;
mod trace;
mod voxel;

use super::{EdgeOrder, GeometrySharing, Handle, NativeEngine, Result, inspect_attrs, require_modern_mesh};
use super::remesh_attributes::{Projection, triangles};
use glam::DVec3;

pub struct QuadRemeshOptions {
    pub target_faces: i32,
    pub seed: u32,
    pub symmetry: bool,
    pub sharp: bool,
    pub boundary: bool,
    pub preserve_attributes: bool,
    pub smooth_normals: bool,
}

pub enum QuadRemeshOutcome { Complete, NonManifold, Failed }

/// Blender organizes the mesh after reprojecting onto it: each vertex keeps
/// its sampled entries and every group is rewritten with the moved values,
/// which creates entries for nonzero values only and leaves zeros behind.
fn organized(sampled:Vec<Vec<(u32,f32)>>,point:&[usize])->Vec<Vec<(u32,f32)>>{
    if point.is_empty()||sampled.is_empty(){return sampled;}
    sampled.iter().zip(point).map(|(kept,&from)|{
        let moved=&sampled[from];
        let value=|group:u32|moved.iter().find(|&&(g,_)|g==group).map_or(0.0,|&(_,w)|w);
        let mut row:Vec<_>=kept.iter().map(|&(g,_)|(g,value(g))).collect();
        row.extend(moved.iter().filter(|&&(g,_)|kept.iter().all(|&(h,_)|h!=g)));
        row
    }).collect()
}

impl NativeEngine {
    pub fn mesh_quadriflow(&mut self, object: Handle, options: QuadRemeshOptions) -> Result<QuadRemeshOutcome> {
        let mesh=self.mesh_target_write(object)?;
        let src=self.mesh_read_columns(mesh)?;
        if !surface::manifold(&src) {return Ok(QuadRemeshOutcome::NonManifold);}
        if src.face_offsets.len()<2 {return Ok(QuadRemeshOutcome::Failed);}
        let owner=self.value(mesh)?;
        let axes=if options.symmetry {owner.int("symmetry") as u8&7}else{0};
        let tess=(axes==0||options.preserve_attributes).then(||triangles(&src.positions,&src.corner_verts,&src.face_offsets,options.preserve_attributes));
        let face_count=options.target_faces/(1<<axes.count_ones());
        let bisected=(axes!=0).then(||surface::bisect(&src,axes));
        let other_tess=bisected.as_ref().map(|(p,c,f)|triangles(p,c,f,false));
        let (points,corners,verts)=if let (Some((p,c,_)),Some(tris))=(&bisected,&other_tess){
            (p.as_slice(),c.as_slice(),tris.corners.as_slice())
        }else{(src.positions.as_slice(),src.corner_verts.as_slice(),tess.as_ref().expect("unclipped tessellation").corners.as_slice())};
        let mut mapping=vec![usize::MAX;points.len()];
        let mut compact=Vec::with_capacity(points.len());
        let triangles=verts.iter().map(|t|t.map(|i|{
            let j=corners[i as usize] as usize;
            if mapping[j]==usize::MAX{mapping[j]=compact.len();compact.push(DVec3::from_array(points[j].map(f64::from)));}
            mapping[j]
        })).collect::<Vec<_>>();
        if triangles.is_empty() {return Ok(QuadRemeshOutcome::Failed);}
        let (low,high)=compact.iter().fold((DVec3::splat(1e30),DVec3::splat(-1e30)),|(lo,hi),&p|(lo.min(p),hi.max(p)));
        let normalize=(high-low).max_element()*0.5;
        let center=(high+low)*0.5;
        if !(normalize>0.0)||!normalize.is_finite(){return Ok(QuadRemeshOutcome::Failed);}
        for p in &mut compact{*p=(*p-center)/normalize;}
        let mut trace = trace::Trace::start("BAKU_TRACE_QUADRIFLOW");
        if let Some(t) = trace.as_mut() {
            let _ = t.fields("normalized", normalize, &triangles, &compact, &[], &[], &[]);
        }
        let Some(mut field)=field::optimize(compact,triangles,face_count,options.seed,options.sharp,options.boundary||options.symmetry,trace.as_mut()) else {
            return Ok(QuadRemeshOutcome::Failed);
        };
        let mut grid=integer::Grid::new(&field,options.seed);
        let mut trace = |name, field: &field::Field, grid: &integer::Grid, quads: Option<&extract::Quads>| {
            if let Some(t) = trace.as_mut() { let _ = t.stage(name, field, grid, quads); }
        };
        trace("grid", &field, &grid, None);
        grid.solve_flow();
        trace("flow", &field, &grid, None);
        if subdivide::run(&mut field,&mut grid).is_none(){return Ok(QuadRemeshOutcome::Failed);}
        trace("subdivision1", &field, &grid, None);
        quotient::fix(&mut grid);
        trace("quotient", &field, &grid, None);
        if subdivide::run(&mut field,&mut grid).is_none(){return Ok(QuadRemeshOutcome::Failed);}
        trace("subdivision2", &field, &grid, None);
        let sharp=positions::fixed(&mut field,&grid);
        trace("fixed", &field, &grid, None);
        let Some(mut quads)=extract::run(&field,&grid)else{return Ok(QuadRemeshOutcome::Failed);};
        trace("extract", &field, &grid, Some(&quads));
        positions::dynamic(&field,&grid,&mut quads,&sharp);
        trace("dynamic", &field, &grid, Some(&quads));
        let points=quads.positions.into_iter().map(|p|(p*normalize+center).as_vec3().to_array()).collect();
        let mut geometry=surface::polygon_geometry(points,quads.faces)?;
        if axes!=0{surface::mirror(&mut geometry,axes)?;}
        let mut attrs=Vec::new();
        let mut weights=Vec::new();
        let preserve=options.preserve_attributes;
        if preserve{
            let schema=require_modern_mesh(self.document(),owner)?;
            let inspect=inspect_attrs(owner,&schema)?;
            let mut domains=[false;4];
            for a in &inspect.attrs{
                if !a.known||a.is_core()||matches!(a.name.as_str(),"sharp_face"|"sharp_edge"){continue;}
                if let Some(d)=domains.get_mut(a.domain as usize){*d|=!a.is_single;}
            }
            let active=src.uv_map(&inspect.uv.active_name).map(|uv|uv.values.as_ref()).unwrap_or(src.uvs.as_ref());
            let has_uv=!active.is_empty();
            let has_mat=inspect.attrs.iter().any(|a|a.name=="material_index");
            let mut projection=Projection::new(&src,tess.as_ref().expect("attribute source tessellation"),&geometry,domains[0]||domains[3]||has_uv||!src.weights.is_empty(),domains[1],domains[2]||has_mat)?;
            if has_mat{geometry.material_indices=projection.faces.iter().map(|&f|src.material_indices.get(f).copied().unwrap_or(0)).collect();}
            let (point,face)=surface::organize(&mut geometry);
            weights=organized(projection.weights(&src),&point);
            projection.reorder(&point,&face);
            if has_uv {geometry.uvs=projection.uv(active,&geometry);}
            let active_name=if inspect.uv.active_name.is_empty(){"UVMap"}else{inspect.uv.active_name.as_str()};
            for a in &inspect.attrs{
                if !a.known||a.is_core()||matches!(a.name.as_str(),"material_index"|"sharp_face"|"sharp_edge")||has_uv&&a.domain==3&&a.name==active_name{continue;}
                if let Some(data)=owner.local_payload(a.values_ptr){
                    if let Some(attr)=projection.attr(a,data,schema.header,&geometry){attrs.push(attr);}
                }
            }
        }else{surface::organize(&mut geometry);}
        if !options.smooth_normals{geometry.sharp_face=vec![true;geometry.face_offsets.len()-1];}
        let keep_keys=owner.ptr("key")!=0 && src.positions.len()==geometry.positions.len();
        self.transaction(|engine|{
            if !keep_keys{engine.mesh_detach_shape_keys(mesh)?;}
            if !preserve{engine.mesh_clear_vertex_groups(mesh)?;}
            let plan=engine.build_replace_plan(mesh,&geometry,true,attrs,preserve||keep_keys,GeometrySharing::Remesh{preserve_attributes:preserve},EdgeOrder::FaceLoops)?;
            engine.apply_plan(plan)?;
            if preserve && (!weights.is_empty()||!src.vertex_groups.is_empty()) {
                if weights.is_empty(){weights.resize_with(geometry.positions.len(),Vec::new);}
                engine.replace_mesh_weights(mesh,&weights)?;
            }
            if !preserve {
                engine.edit(|edit|{
                    for name in ["active_color_attribute","default_color_attribute"] {
                        if edit.value(mesh.key)?.field(name).is_some(){edit.ptr(mesh.key,name,0)?;}
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })?;
        Ok(QuadRemeshOutcome::Complete)
    }
}
