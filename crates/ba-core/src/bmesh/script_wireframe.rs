use super::{Corner, EditSelection, Face, Mesh, attrs::{AttrElem,EdgeDomainAttr}, key, LIMIT};
use anyhow::{ensure, Result};
use glam::Vec3;
use rustc_hash::FxHashSet;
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
        let mut faces=vec![false;self.faces.len()];
        let mut verts=vec![false;self.positions.len()];
        let mut n=0usize;
        for &f in &chosen {
            faces[f]=true;
            for c in &self.faces[f].corners {verts[c.vertex]=true;n+=1;}
        }
        ensure!(!self.faces.iter().enumerate().any(|(i,f)|!faces[i]&&f.corners.iter().any(|c|verts[c.vertex])),
            "'use_replace={}' requires selected face components disconnected from unselected faces",options.replace);
        ensure!(self.positions.len()+n*4<=LIMIT && self.faces.len()+n*4<=LIMIT,"wireframe exceeds mesh budget");
        let ids:Vec<_>=verts.iter().enumerate().filter_map(|(v,&on)|on.then_some(v)).collect();
        let mut point=vec![0;self.positions.len()];
        for (i,&v) in ids.iter().enumerate(){point[v]=i as i32;}
        let mut source=ba_blend::mesh::Mesh {
            positions:ids.iter().map(|&i|self.positions[i].to_array()).collect(),
            face_offsets:vec![0],..Default::default()
        };
        let mut corner=Vec::with_capacity(n);
        for &f in &chosen {
            for (c,v) in self.faces[f].corners.iter().enumerate(){source.corner_verts.push(point[v.vertex]);corner.push(c);}
            source.face_offsets.push(source.corner_verts.len() as i32);
        }
        if options.relative {
            let uses=self.uses();
            ensure!(self.edges.iter().all(|&[a,b]|!verts[a]&&!verts[b]||uses.contains_key(&key(a,b))),
                "'use_relative_offset=true' with loose wires attached to the selected faces");
        }
        let w=crate::blend_bridge::edit_wireframe(&source,options.thickness,options.offset,
            options.boundary,options.even,options.relative,options.crease)?;
        let start=self.positions.len();
        for (&src,&co) in w.points.iter().zip(&w.mesh.positions){self.add_copy(ids[src],Vec3::from(co));}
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
                self.attrs.edge_attrs.push(EdgeDomainAttr{name:"crease_edge".into(),data_type:10,default:AttrElem::Float(0.),values:BTreeMap::new()});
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
            self.retain_faces(|i|!faces.get(i).copied().unwrap_or(false));
            self.retain_edges(|_,[a,b]|!verts.get(a).copied().unwrap_or(false)&&!verts.get(b).copied().unwrap_or(false));
            verts.resize(self.positions.len(),false);
            for on in &mut verts {*on=!*on;}
            self.remove_unused(verts);
        }
        self.rebuild(&FxHashSet::default());
        Ok(true)
    }
}
