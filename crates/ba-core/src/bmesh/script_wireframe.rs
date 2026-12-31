use super::{Corner, EditSelection, Face, Mesh, attrs::{AttrElem,EdgeDomainAttr}, key, LIMIT};
use anyhow::{ensure, Result};
use glam::Vec3;
use rustc_hash::{FxHashMap,FxHashSet};
use std::collections::BTreeMap;

pub struct WireframeOptions {
    pub thickness:f32,
    pub offset:f32,
    pub boundary:bool,
    pub even:bool,
    pub relative:bool,
    pub replace:bool,
    pub crease:Option<f32>,
}

impl Mesh {
    pub fn wire_edit_faces(&mut self,s:&EditSelection,options:WireframeOptions)->Result<bool> {
        let chosen:Vec<_>=s.domain_ids(2).collect();
        if chosen.is_empty() {return Ok(false);}
        let mut verts=FxHashSet::default();
        let mut edge_ids=FxHashMap::default();
        let mut n=0usize;
        for &f in &chosen {
            for (a,b) in self.faces[f].pairs() {
                verts.insert(a.vertex);
                edge_ids.insert(key(a.vertex,b.vertex),0);
                n+=1;
            }
        }
        ensure!(self.positions.len()+n*4<=LIMIT && self.faces.len()+n*4<=LIMIT,"wireframe exceeds mesh budget");
        let mut ids:Vec<_>=verts.into_iter().collect();
        ids.sort_unstable();
        let point:FxHashMap<_,_>=ids.iter().enumerate().map(|(i,&v)|(v,i as i32)).collect();
        let mut source=ba_blend::mesh::Mesh {
            positions:ids.iter().map(|&i|self.positions[i].to_array()).collect(),
            face_offsets:vec![0].into(),..Default::default()
        };
        let mut relative=if options.relative {vec![0.;ids.len()]}else{Vec::new()};
        let mut degrees=if options.relative {vec![0;ids.len()]}else{Vec::new()};
        for &[a,b] in &self.edges {
            if let Some(id)=edge_ids.get_mut(&key(a,b)) {
                *id=source.edges.len() as i32;
                source.edges.push([point[&a],point[&b]]);
            }
            if options.relative {
                let (a_id,b_id)=(point.get(&a),point.get(&b));
                let length=if a_id.is_some()&&b_id.is_some(){self.positions[a].distance(self.positions[b])}else{0.};
                for &v in a_id.into_iter().chain(b_id) {
                    degrees[v as usize]+=1;
                    relative[v as usize]+=length;
                }
            }
        }
        for (f,n) in relative.iter_mut().zip(degrees) {*f/=n.max(1) as f32;}
        let mut corner=Vec::with_capacity(n);
        for &f in &chosen {
            for (c,(a,b)) in self.faces[f].pairs().enumerate(){
                source.corner_verts.push(point[&a.vertex]);
                source.corner_edges.push(edge_ids[&key(a.vertex,b.vertex)]);
                corner.push(c);
            }
            source.face_offsets.push(source.corner_verts.len() as i32);
        }
        let mut normals=vec![Vec3::ZERO;ids.len()];
        for face in &self.faces {
            let mut normal=None;
            let n=face.corners.len();
            for (i,c) in face.corners.iter().enumerate() {
                let Some(&slot)=point.get(&c.vertex) else{continue;};
                let normal=*normal.get_or_insert_with(||face.area(&self.positions).normalize_or_zero());
                if normal==Vec3::ZERO {break;}
                let co=self.positions[c.vertex];
                let prev=self.positions[face.corners[(i+n-1)%n].vertex]-co;
                let next=self.positions[face.corners[(i+1)%n].vertex]-co;
                let angle=prev.normalize_or_zero().dot(next.normalize_or_zero()).clamp(-1.,1.).acos();
                normals[slot as usize]+=normal*angle;
            }
        }
        for (i,normal) in normals.iter_mut().enumerate() {
            *normal=normal.try_normalize().unwrap_or_else(||self.positions[ids[i]].normalize_or_zero());
        }
        let w=crate::blend_bridge::edit_wireframe(&source,options.thickness,options.offset,
            options.boundary,options.even,options.crease,&normals,options.relative.then_some(relative.as_slice()))?;
        let start=self.positions.len();
        for (&src, &co) in w.points.iter().zip(&w.mesh.positions) {
            let src = ids[src];
            let co = Vec3::from(co);
            let point = self.add_copy(src, co);
            self.attrs.offset_untransformed_shape_keys(point, self.positions[src] - co);
        }
        let first_face=self.faces.len();
        for (f,span) in w.mesh.face_offsets.windows(2).enumerate(){
            let src=chosen[w.faces[f]];
            let source=&self.faces[src];
            let indices=span[0] as usize..span[1] as usize;
            let rows=indices.clone().map(|i|self.attrs.corner_attrs.iter().map(|layer|layer.values[src][corner[w.corners[i]]]).collect()).collect::<Vec<_>>();
            let face=Face {
                corners:indices.map(|i|Corner{vertex:start+w.mesh.corner_verts[i] as usize,uv:source.corners[corner[w.corners[i]]].uv}).collect(),
                smooth:source.smooth, material:source.material,
            };
            let attrs=self.attrs.capture_face(src);
            self.attrs.push_face(&attrs,&rows);
            self.faces.push(face);
        }
        self.edges.extend(w.mesh.edges.iter().map(|e|e.map(|v|start+v as usize)));
        if let Some(data)=w.mesh.colors.iter().find(|a|a.name==".ba_pf.crease_edge") {
            let index=self.attrs.edge_attrs.iter().position(|a|a.name=="crease_edge").unwrap_or_else(||{
                self.attrs.edge_attrs.push(EdgeDomainAttr{name:"crease_edge".into(),data_type:5,default:AttrElem::Float(0.),values:BTreeMap::new()});
                self.attrs.edge_attrs.len()-1
            });
            let layer=&mut self.attrs.edge_attrs[index];
            for (&[a,b],co) in w.mesh.edges.iter().zip(&data.values) {
                if co[0]!=0. {layer.values.insert(key(start+a as usize,start+b as usize),AttrElem::Float(co[0]));}
            }
        }
        let mut out=EditSelection::from_mesh(self);
        for row in &mut out.flags {row.fill(0);}
        out.flags[2][first_face..].fill(1);
        out.reconcile(self,4);
        out.attach(self);
        if options.replace {
            let mut kill=vec![false;self.positions.len()];
            for v in ids {kill[v]=true;}
            for face in &self.faces[..first_face] {
                if face.corners.iter().any(|c|point.contains_key(&c.vertex))
                    &&face.corners.iter().any(|c|!point.contains_key(&c.vertex)) {
                    for c in &face.corners {kill[c.vertex]=false;}
                }
            }
            let keep:Vec<_>=self.faces.iter().map(|f|f.corners.iter().all(|c|!kill[c.vertex])).collect();
            self.retain_faces(|i|keep[i]);
            self.retain_edges(|_,[a,b]|!kill[a]&&!kill[b]);
            for on in &mut kill {*on=!*on;}
            self.remove_unused(kill);
        }
        Ok(true)
    }
}
