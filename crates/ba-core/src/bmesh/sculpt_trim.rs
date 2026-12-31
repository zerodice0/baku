use super::*;
use attrs::{AttrElem,MeshAttrs};

fn push_trim_vertex_default(attrs:&mut MeshAttrs) {
    attrs.push_vert_default();
    for attr in &mut attrs.point_attrs {
        match attr.values.last_mut().unwrap() {
            AttrElem::ColorFloat(value)=>*value=[0.;4],
            AttrElem::ColorByte(value)=>*value=[0;4],
            _=>{}
        }
    }
}

impl Mesh {
    pub fn trim_triangles(screen:&[[f32;2]],points:&[[f32;3]])->Result<(Vec<[usize;3]>,Vec<Edge>)> {
        let n=screen.len();
        let mut cap=Vec::new();
        let clockwise=crate::blend_bridge::sculpt_trim_cap(screen,&mut cap)?;
        let depth=Vec3::from(points[n])-Vec3::from(points[0]);
        let toward_back=cap.iter().map(|t|{
            let [a,b,c]=t.map(|v|Vec3::from(points[v]));
            (b-a).cross(c-a).dot(depth)
        }).find(|dot|*dot!=0.).unwrap_or(0.)>0.;
        let lids=cap.len();
        let mut tris=Vec::with_capacity(lids*2+n*2);
        tris.extend(cap.iter().copied());
        tris.extend(cap.into_iter().map(|tri|tri.map(|v|v+n)));
        tris.extend((0..n).map(|i|{let j=(i+1)%n;[j+n,j,i]}));
        tris.extend((0..n).map(|i|{let j=(i+1)%n;[i,i+n,j+n]}));
        let mut unique=FxHashSet::default();
        let mut edges=Vec::with_capacity(tris.len()*3/2);
        // Blender calculates edges on the initial rings, then orients faces without reordering edges.
        for &[a,b,c] in &tris {
            for e in [key(c,a),key(a,b),key(b,c)] {
                if unique.insert(e){edges.push(e);}
            }
        }
        for (range,flip) in [(0..lids,toward_back),(lids..lids*2,!toward_back),(lids*2..tris.len(),clockwise==toward_back)] {
            if flip {for tri in &mut tris[range]{tri.swap(1,2);}}
        }
        Ok((tris,edges))
    }

    pub fn sculpt_trim(mut self,points:Vec<[f32;3]>,tris:&[[usize;3]],edges:&[Edge],solver:&str,union:bool,set:i32)->Result<Self> {
        if matches!(solver,"EXACT"|"FLOAT") {
            let (verts,faces)=(self.positions.len(),self.faces.len());
            self.append_trim(&points,tris,edges,set);
            let operation=if union {FloatIntersection::Union}else{FloatIntersection::Difference};
            if solver=="EXACT" {
                return self.sculpt_trim_exact(verts,faces,operation);
            }
            self.white_trim_vertices(verts);
            let sides=(0..self.faces.len()).map(|i|usize::from(i<faces)).collect();
            self.intersect_trim_float(sides,operation,1e-6)?;
            return Ok(self);
        }
        let base=self.trim_columns();
        let cut=ba_blend::mesh::Mesh{
            positions:points.into(),
            edges:edges.iter().map(|&e|e.map(|v|v as i32)).collect(),
            corner_verts:tris.iter().flatten().map(|&v|v as i32).collect(),
            face_offsets:(0..=tris.len()).map(|i|(3*i) as i32).collect(),
            sharp_face:vec![true;tris.len()].into(),
            ..Default::default()
        };
        let (output,sources)=crate::blend_bridge::eval::sculpt_trim_mesh(&base,cut,union)?;
        let output=crate::dom::mesh::blend_mesh_to_bmesh(&output)?;
        Ok(self.transfer_trim_attributes(output,&sources,set))
    }

    fn sculpt_trim_exact(mut self, vertices:usize, faces:usize, operation:FloatIntersection)->Result<Self> {
        use super::intersect_exact::ExactBoolean;
        let total_verts=self.positions.len();
        let total_faces=self.faces.len();
        let sides=(0..total_faces).map(|i|usize::from(i>=faces)).collect();
        let solved=ExactBoolean::solve(&self,sides,&[0,vertices,total_verts],operation,false,false)?;
        let positions:Vec<_>=solved.positions.into_iter().map(Vec3::from).collect();
        // The solver's original point index is local to its operand, but the
        // Boolean mesh gathers point attributes from the concatenated operands.
        let owners:Vec<_>=solved.vertex_sources.into_iter().map(|v|v.map(|i|if i>=vertices{i-vertices}else{i})).collect();
        let mut output=Mesh{positions,..Mesh::default()};
        let partitions=if solved.face_sources.len()<1000{1}else{8};
        let mut edge_groups:[Vec<Edge>;8]=std::array::from_fn(|_|Vec::new());
        let mut seen=FxHashSet::default();
        let mut edge_owners=FxHashMap::default();
        for (span,(face,_)) in solved.face_offsets.windows(2).zip(solved.face_sources) {
            let ring=&solved.corner_verts[span[0]..span[1]];
            let source=&self.faces[face];
            let axes=crate::blend_bridge::exact_geometry::interpolation_axes(source.area(&self.positions).normalize_or_zero());
            let project=|p:Vec3|axes.map(|axis|axis.dot(p));
            let projected:Vec<_>=source.corners.iter().map(|c|project(self.positions[c.vertex])).collect();
            let old=self.attrs.capture_face_corners(face,source.corners.len());
            let mut corners=Vec::with_capacity(ring.len());
            let mut attrs=Vec::with_capacity(ring.len());
            let mut prev=span[1]-1;
            for (i,&v) in ring.iter().enumerate() {
                let e=key(solved.corner_verts[prev],v);
                if seen.insert(e){edge_groups[e[0]&(partitions-1)].push(e);}
                let owner=solved.corner_sources[prev];
                if !self.attrs.edge_attrs.is_empty() && owner<self.edges.len(){edge_owners.insert(e,owner);}
                prev=span[0]+i;
                let (uv,row)=if let Some(i)=owners[v].and_then(|owner|source.corners.iter().position(|c|c.vertex==owner)){
                    (source.corners[i].uv,old[i].clone())
                }else{
                    let weights=crate::blend_bridge::interp_weights_poly(&projected,project(output.positions[v]));
                    let uv=source.corners.iter().zip(&weights).map(|(c,&w)|c.uv*w).sum();
                    let values:Vec<_>=old.iter().zip(weights).map(|(row,w)|(row.as_slice(),w)).collect();
                    (uv,self.attrs.bary_corner(&values))
                };
                corners.push(Corner{vertex:v,uv});
                attrs.push(row);
            }
            output.faces.push(source.child(corners));
            self.attrs.push_face(&self.attrs.capture_face(face),&attrs);
        }
        output.edges=edge_groups.into_iter().flatten().collect();
        for a in &mut self.attrs.edge_attrs {
            let old=std::mem::take(&mut a.values);
            a.values.extend(output.edges.iter().filter_map(|&edge|{
                let [u,v]=self.edges[*edge_owners.get(&edge)?];
                Some((edge,*old.get(&key(u,v))?))
            }));
        }
        for owner in owners {
            if let Some(i)=owner {self.attrs.push_vert_copy(i);}
            else {push_trim_vertex_default(&mut self.attrs);}
        }
        if !self.attrs.vertex_weights.is_empty(){self.attrs.vertex_weights.drain(..total_verts);}
        for k in &mut self.attrs.shape_keys{k.deltas.drain(..total_verts);}
        for a in &mut self.attrs.point_attrs{a.values.drain(..total_verts);}
        for a in &mut self.attrs.face_attrs{a.values.drain(..total_faces);}
        for a in &mut self.attrs.corner_attrs{a.values.drain(..total_faces);}
        output.attrs=self.attrs;
        Ok(output)
    }

    fn trim_columns(&self)->ba_blend::mesh::Mesh {
        let mut output=ba_blend::mesh::Mesh{
            positions:self.positions.iter().map(|p|p.to_array()).collect(),
            edges:self.edges.iter().map(|&[a,b]|[a as i32,b as i32]).collect(),
            ..Default::default()
        };
        let mut uvs=Vec::new();
        for f in &self.faces {
            output.face_offsets.push(output.corner_verts.len() as i32);
            output.material_indices.push(f.material as i32);
            output.sharp_face.push(!f.smooth);
            output.corner_verts.extend(f.corners.iter().map(|c|c.vertex as i32));
            uvs.extend(f.corners.iter().map(|c|c.uv.to_array()));
        }
        output.face_offsets.push(output.corner_verts.len() as i32);
        if uvs.iter().any(|uv|*uv!=[0.;2]){output.uvs=uvs.into();}
        output
    }

    pub fn trim_manifold(&self)->bool {
        self.uses().values().all(|u|u.len()==2)
    }

    pub fn append_trim(&mut self, points:&[[f32;3]],tris:&[[usize;3]],edges:&[Edge],set:i32) {
        let base=self.positions.len();
        let face=self.trim_face_defaults(set);
        let corner=self.attrs.default_corner();
        let rows=[corner.clone(),corner.clone(),corner];
        for &p in points {
            push_trim_vertex_default(&mut self.attrs);
            self.positions.push(Vec3::from(p));
        }
        for &tri in tris {
            self.faces.push(Face{corners:tri.into_iter().map(|v|Corner{vertex:base+v,uv:Vec2::ZERO}).collect(),material:0,smooth:false});
            self.attrs.push_face(&face,&rows);
        }
        self.edges.extend(edges.iter().map(|&e|e.map(|v|base+v)));
    }

    pub(super) fn white_trim_vertices(&mut self, start: usize) {
        for attr in &mut self.attrs.point_attrs {
            match attr.values.get(start).copied() {
                Some(AttrElem::ColorFloat(_)) => attr.values[start..].fill(AttrElem::ColorFloat([1.0;4])),
                Some(AttrElem::ColorByte(_)) => attr.values[start..].fill(AttrElem::ColorByte([255;4])),
                _ => {}
            }
        }
    }

    pub(crate) fn trim_face_defaults(&self,set:i32)->Vec<AttrElem>{
        self.attrs.face_attrs.iter().zip(self.attrs.default_face()).map(|(attr,value)|
            if attr.name==".sculpt_face_set"{AttrElem::Int(set)}else{value}).collect()
    }

    pub(crate) fn transfer_trim_attributes(mut self,mut output:Mesh,sources:&[Option<usize>],set:i32)->Mesh {
        let points=self.positions.len();
        let faces=self.faces.len();
        let point_layers=!self.attrs.point_attrs.is_empty() || !self.attrs.vertex_group_names.is_empty() ||
            !self.attrs.vertex_weights.is_empty() || !self.attrs.shape_keys.is_empty();
        let edge_layers=!self.attrs.edge_attrs.is_empty();
        let by_point:FxHashMap<_,_>=if point_layers||edge_layers {self.positions.iter().enumerate().map(|(i,&p)|(p.to_array().map(|x|if x==0.{0}else{x.to_bits()}),i)).collect()}else{FxHashMap::default()};
        let point_map=output.positions.iter().map(|p|by_point.get(&p.to_array().map(|x|if x==0.{0}else{x.to_bits()})).copied()).collect::<Vec<_>>();
        let corner_defaults=self.attrs.default_corner();
        let face_defaults=self.trim_face_defaults(set);
        for (f,src) in output.faces.iter().zip(sources) {
            let Some(fi)=*src else{
                let row=vec![corner_defaults.clone();f.corners.len()];
                self.attrs.push_face(&face_defaults,&row);
                continue;
            };
            let source=&self.faces[fi];
            let source_points=source.corners.iter().map(|c|self.positions[c.vertex]).collect::<Vec<_>>();
            let normal=source_points.iter().zip(source_points.iter().cycle().skip(1)).map(|(a,b)|a.cross(*b)).sum::<Vec3>().abs();
            let axes=if normal.x>normal.y && normal.x>normal.z{[1,2]}else if normal.y>normal.z{[0,2]}else{[0,1]};
            let project=|p:Vec3|[p[axes[0]],p[axes[1]]];
            let xy=source_points.iter().copied().map(project).collect::<Vec<_>>();
            let old_corners=self.attrs.capture_face_corners(fi,source.corners.len());
            let mut rows=Vec::with_capacity(f.corners.len());
            for c in &f.corners {
                let v=c.vertex;
                let exact=source_points.iter().position(|&p|p==output.positions[v]);
                if let Some(i)=exact {rows.push(old_corners[i].clone());continue;}
                if !self.attrs.corner_attrs.is_empty() {
                    let weights=crate::blend_bridge::interp_weights_poly(&xy,project(output.positions[v]));
                    let row=old_corners.iter().zip(&weights).map(|(c,&w)|(c.as_slice(),w)).collect::<Vec<_>>();
                    rows.push(self.attrs.bary_corner(&row));
                }else{rows.push(Vec::new());}
            }
            self.attrs.push_face(&self.attrs.capture_face(fi),&rows);
        }
        for exact in point_map.iter().copied() {
            if let Some(i)=exact {self.attrs.push_vert_copy(i);}
            else {push_trim_vertex_default(&mut self.attrs);}
        }
        for a in &mut self.attrs.edge_attrs {
            let map=std::mem::take(&mut a.values);
            a.values.extend(output.edges.iter().filter_map(|&[a,b]|Some((key(a,b),*map.get(&key(point_map[a]?,point_map[b]?))?))));
        }
        if !self.attrs.vertex_weights.is_empty(){self.attrs.vertex_weights.drain(..points);}
        for k in &mut self.attrs.shape_keys{k.deltas.drain(..points);}
        for a in &mut self.attrs.point_attrs{a.values.drain(..points);}
        for a in &mut self.attrs.face_attrs{a.values.drain(..faces);}
        for a in &mut self.attrs.corner_attrs{a.values.drain(..faces);}
        output.attrs=self.attrs;
        output
    }
}
