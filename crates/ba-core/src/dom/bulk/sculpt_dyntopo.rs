use super::*;
use ba_sculpt::{DynamicTopology,DyntopoDab,DyntopoFace,DyntopoVertex};
use crate::bmesh::{Corner,EditSelection};

impl NativeEngine {
    pub fn sculpt_set_dynamic_topology(&mut self,h:Handle,enable:bool)->Result<()> {
        let (raw,_)=self.mesh_and_object(h)?;
        let mesh=self.handle(Key::id(raw.old()))?;
        let flag=raw.int("flag");
        self.writable(mesh)?;
        self.transaction(|e|{
            if !enable {e.sculpt_materialize_dynamic_faces(h)?;}
            e.edit(|edit| {
                edit.int(mesh.key,"flag",if enable{flag|(1<<10)}else{flag&!(1<<10)})?;
                if enable && edit.value(mesh.key)?.field("mselect").is_some() {
                    edit.ptr(mesh.key,"mselect",0)?;
                    edit.int(mesh.key,"totselect",0)?;
                }
                Ok(())
            })?;
            e.sculpt_rebuild_index(h)
        })
    }

    pub fn finish_sculpt_mode(&mut self, object: Handle) -> Result<()> {
        if self.value(object)?.follow("data").is_some_and(|data|
            data.ty() == "Mesh" && data.int("flag") & (1 << 10) != 0)
        {
            self.sculpt_materialize_dynamic_faces(object)?;
        }
        Ok(())
    }

    pub fn sculpt_materialize_dynamic_faces(&mut self,h:Handle)->Result<()> {
        let (mesh,_)=self.mesh_and_object(h)?;
        let counts=mesh_counts(mesh)?;
        if counts.corners!=counts.faces.saturating_mul(3) {
            let mut bmesh=self.bmesh_read(h)?;
            bmesh.triangulate_sculpt()?;
            let selection=EditSelection::from_mesh(&bmesh);
            self.mesh_write_edit_geometry(h,bmesh,&selection,false)?;
        }
        if self.mesh_paint_float_column(h,".sculpt_mask",MeshAttributeDomain::Point)?.is_none(){
            let default=vec![0.;counts.verts];
            self.mesh_attribute_set(h,".sculpt_mask",MeshAttributeDomain::Point,MeshAttributeType::Float,
                MeshAttributeValues::Floats(&default))?;
        }
        Ok(())
    }

    pub fn sculpt_symmetrize(&mut self,h:Handle,direction:&str,tolerance:f32)->Result<()> {
        let (raw,_)=self.mesh_and_object(h)?;
        let dynamic=raw.int("flag")&(1<<10)!=0;
        let mut bmesh=self.bmesh_read(h)?;
        self.mesh_edit_selection(h)?.attach(&mut bmesh);
        bmesh.symmetrize_sculpt(direction,tolerance)?;
        if dynamic{bmesh.triangulate_sculpt()?;}
        let mut selection=crate::bmesh::EditSelection::from_mesh(&bmesh);
        // Mirrored copies are not selected; only the elements that were kept are.
        let axis=match direction.as_bytes().last(){Some(b'Y')=>1,Some(b'Z')=>2,_=>0};
        let sign=if direction.starts_with("POSITIVE"){-1.}else{1.};
        let copy:Vec<bool>=bmesh.positions.iter().map(|p|sign*p[axis]>tolerance).collect();
        let [vertices,edges,faces]=&mut selection.flags;
        for (flag,&copy) in vertices.iter_mut().zip(&copy){if copy{*flag=0;}}
        for (flag,edge) in edges.iter_mut().zip(&bmesh.edges){if edge.iter().any(|&v|copy[v]){*flag=0;}}
        for (flag,face) in faces.iter_mut().zip(&bmesh.faces){if face.corners.iter().any(|c|copy[c.vertex]){*flag=0;}}
        self.mesh_write_edit_geometry(h,bmesh,&selection,false)?;
        self.sculpt_rebuild_index(h)
    }

    pub fn sculpt_set_detail(&mut self,scene:Handle,field:&str,value:f32)->Result<()> {
        self.writable(scene)?;
        let settings=self.value(scene)?.follow("toolsettings").and_then(|t|t.follow("sculpt"))
            .ok_or_else(||ShimError::missing("sculpt settings"))?;
        let key=Key::data(scene.old(),settings.old());
        self.edit(|e|e.floats(key,field,&[value]))
    }

    pub fn sculpt_set_voxel_size(&mut self,h:Handle,value:f32)->Result<()> {
        let (raw,_)=self.mesh_and_object(h)?;
        let key=Key::id(raw.old());
        self.writable(self.handle(key)?)?;
        self.edit(|e|e.floats(key,"remesh_voxel_size",&[value]))
    }

    pub fn sculpt_sample_edge(&mut self,h:Handle,start:glam::Vec3,end:glam::Vec3,longest:bool,
        accept:impl Fn(glam::Vec3)->bool)->Result<Option<f32>> {
        let cache=self.sculpt_surface(h)?;
        let result=cache.surface.sample_edge(start,end,longest,accept);
        self.sculpt_surface_cache=Some(cache);
        Ok(result)
    }

    pub fn sculpt_dynamic_flood(&mut self,h:Handle,dab:DyntopoDab)->Result<bool> {
        if dab.radius<=0.{return Ok(false);}
        let mut topology=self.make_sculpt_dynamic_topology(h,dab.radius)?;
        let mut work=usize::MAX;
        let mut changed=false;
        loop {
            topology.changed=false;
            if !topology.dab(dab,&mut work){return Err(ShimError::range("dynamic topology work overflow"));}
            if !topology.changed{break;}
            changed=true;
        }
        if changed{self.write_sculpt_dynamic_topology(h,topology)?;}
        Ok(changed)
    }

    pub(super) fn make_sculpt_dynamic_topology(&self,h:Handle,cell_width:f32)->Result<DynamicTopology> {
        let (raw,_)=self.mesh_and_object(h)?;
        if raw.int("flag")&(1<<10)==0{return Err(ShimError::invalid("dynamic topology is not active"));}
        let geom=self.mesh_read_columns(h)?;
        let mask=self.mesh_paint_float_column(h,".sculpt_mask",MeshAttributeDomain::Point)?;
        let point_hide=self.mesh_paint_int_column(h,".hide_vert",MeshAttributeDomain::Point,true)?;
        let face_hide=self.mesh_paint_int_column(h,".hide_poly",MeshAttributeDomain::Face,true)?;
        let point:Vec<_>=geom.positions.iter().enumerate().map(|(v,&point)|DyntopoVertex{
            point,mask:mask.as_ref().map_or(0.,|m|m[v]),hidden:point_hide.as_ref().is_some_and(|h|h[v]!=0),
        }).collect();
        let mut faces=Vec::with_capacity(geom.face_offsets.len().saturating_sub(1));
        let mut appended=Vec::new();
        let mut triangles=Vec::new();
        for (source,w) in geom.face_offsets.windows(2).enumerate(){
            let ring=&geom.corner_verts[w[0] as usize..w[1] as usize];
            let hidden=face_hide.as_ref().is_some_and(|h|h[source]!=0);
            crate::bmesh::Mesh::sculpt_face_triangles(&geom.positions,ring,&mut triangles).map_err(|e|ShimError::invalid(e.to_string()))?;
            let create=|t:[usize;3]|DyntopoFace{verts:t.map(|i|ring[i] as usize),source,hidden,
                corners:t,weights:[[1.,0.,0.],[0.,1.,0.],[0.,0.,1.]]};
            let Some(last)=triangles.pop() else{continue;};
            // The last triangle takes the original face slot; the other faces are appended.
            faces.push(create(last));
            appended.extend(triangles.iter().copied().map(create));
        }
        let source_count=faces.len();
        faces.append(&mut appended);
        let seam=self.mesh_paint_int_column(h,".uv_seam",MeshAttributeDomain::Edge,true)?;
        let barriers=geom.edges.iter().enumerate().filter_map(|(i,&edge)|
            (geom.sharp_edge.get(i).copied().unwrap_or(false)||seam.as_ref().is_some_and(|s|s[i]!=0)).then_some(edge))
            .collect();
        Ok(DynamicTopology::new(point,faces,geom.edges.into_vec(),barriers,source_count,cell_width))
    }

    pub(super) fn write_sculpt_dynamic_topology(&mut self,h:Handle,topo:DynamicTopology)->Result<()> {
        let ba_sculpt::DyntopoGeometry{vertices,faces,edges,edits,vertex_map}=topo.into_geometry();
        let mut b=self.bmesh_read(h)?;
        use ba_sculpt::DyntopoEdit;
        use crate::bmesh::attrs::{AttrElem,DomainAttr};
        let edge_key=|[a,b]:[usize;2]|[a.min(b),a.max(b)];
        for edit in edits {
            match edit {
                DyntopoEdit::Split{edge:[a,c],vertex}=>{
                    b.attrs.push_vert_lerp(a,c,0.5);
                    b.attrs.propagate_edge_split([a,c],&[a,vertex,c]);
                }
                DyntopoEdit::MergeEdge{source,target}=>{
                    let source=edge_key(source);
                    let target=edge_key(target);
                    for attr in &mut b.attrs.edge_attrs{
                        if let Some(&src)=attr.values.get(&source){
                            let dst=attr.values.get(&target).copied().unwrap_or_else(||src.zero_like());
                            let value=match (src,dst) {
                                (AttrElem::Bool(a),AttrElem::Bool(b))=>AttrElem::Bool(a||b),
                                _=>AttrElem::lerp(src,dst,0.5,false),
                            };
                            attr.values.insert(target,value);
                        }
                    }
                }
                DyntopoEdit::RemoveEdge(edge)=>{
                    for attr in &mut b.attrs.edge_attrs{attr.values.remove(&edge_key(edge));}
                }
            }
        }
        b.attrs.remap_edges(&vertex_map);
        let mut order=vertex_map;
        for row in 0..order.len() {
            while order[row]!=row && order[row]!=usize::MAX {
                let target=order[row];
                order.swap(row,target);
                if !b.attrs.vertex_weights.is_empty(){b.attrs.vertex_weights.swap(row,target);}
                for layer in &mut b.attrs.shape_keys {layer.deltas.swap(row,target);}
                for layer in &mut b.attrs.point_attrs {layer.values.swap(row,target);}
            }
        }
        let count=vertices.len();
        b.attrs.vertex_weights.truncate(count);
        for layer in &mut b.attrs.shape_keys {layer.deltas.truncate(count);}
        for layer in &mut b.attrs.point_attrs {layer.values.truncate(count);}
        if let Some(mask)=b.attrs.point_attrs.iter_mut().find(|a|a.name==".sculpt_mask"){
            for (value,v) in mask.values.iter_mut().zip(&vertices){*value=AttrElem::Float(v.mask);}
        }else if vertices.iter().any(|v|v.mask!=0.){
            b.attrs.point_attrs.push(DomainAttr{name:".sculpt_mask".into(),data_type:5,
                values:vertices.iter().map(|v|AttrElem::Float(v.mask)).collect()});
        }
        let mut positions=b.positions;
        positions.clear();
        positions.extend(vertices.iter().map(|v|glam::Vec3::from(v.point)));
        b.positions=positions;
        let old_faces=std::mem::take(&mut b.faces);
        b.faces.reserve(faces.len());
        b.edges.clear();
        b.edges.extend(edges.into_iter().map(|e|e.map(|v|v as usize)));
        let direct=|weights:[f32;3]|weights.iter().position(|&w|w==1.);
        for f in &faces{
            let old=&old_faces[f.source];
            let original=f.corners.map(|i|old.corners[i]);
            let corners=f.verts.into_iter().zip(f.weights).map(|(vertex,weights)|{
                let uv=if let Some(i)=direct(weights){original[i].uv}
                    else{original.iter().zip(weights).map(|(c,w)|c.uv*w).sum()};
                Corner{vertex,uv}
            }).collect();
            let attr=b.attrs.capture_face(f.source);
            let rows=if b.attrs.corner_attrs.is_empty(){[Vec::new(),Vec::new(),Vec::new()]}
            else{
                let values=b.attrs.capture_face_corners(f.source,old.corners.len());
                let original=f.corners.map(|i|values[i].as_slice());
                f.weights.map(|weights|if let Some(i)=direct(weights){original[i].to_vec()}
                    else{b.attrs.bary_corner(&std::array::from_fn::<_,3,_>(|i|(original[i],weights[i])))})
            };
            b.faces.push(crate::bmesh::Face{corners,material:old.material,smooth:old.smooth});
            b.attrs.push_face(&attr,&rows);
        }
        for attr in &mut b.attrs.face_attrs{attr.values.drain(..old_faces.len());}
        for attr in &mut b.attrs.corner_attrs{attr.values.drain(..old_faces.len());}
        let mut selection=EditSelection::from_mesh(&b);
        for (flag,v) in selection.hidden[0].iter_mut().zip(&vertices){*flag=i32::from(v.hidden);}
        for (flag,f) in selection.hidden[2].iter_mut().zip(&faces){*flag=i32::from(f.hidden);}
        self.transaction(|e|{
            e.mesh_write_edit_geometry(h,b,&selection,false)?;
            e.sculpt_rebuild_index(h)
        })
    }

    pub fn sculpt_topology_hit(&mut self,h:Handle,a:glam::Vec3,b:glam::Vec3,
        accept:impl Fn(glam::Vec3)->bool,nearest:impl Fn(glam::Vec3)->Option<f32>)->Result<Option<glam::Vec3>> {
        let cache=self.sculpt_surface(h)?;
        let result=cache.surface.topology_hit(a,b,accept,nearest);
        self.sculpt_surface_cache=Some(cache);
        Ok(result)
    }
}
