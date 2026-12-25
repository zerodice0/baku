use super::{Corner, EditSelection, Face, Mesh, key};
use anyhow::{Result, ensure};
use ba_blend::mesh::Mesh as FlatMesh;
use glam::Vec3;

impl Mesh {
    pub fn reduce_edit_geometry(
        &mut self, selection: &EditSelection, collapse: Option<f32>, iterations: usize,
        weight_factor: f32, select_mode: u8,
    ) -> Result<bool> {
        if selection.domain_ids(if collapse.is_some() {1} else {0}).next().is_none() {
            return Ok(false);
        }
        let option = collapse.map_or_else(|| format!("'iterations={iterations}'"), |r| format!("'ratio={r}'"));
        ensure!(selection.domain_ids(0).count()==self.positions.len()
            && selection.domain_ids(1).count()==self.edges.len()
            && selection.domain_ids(2).count()==self.faces.len(),
            "{option} requires the entire mesh to be visible and selected");
        if collapse.is_some() {
            ensure!(self.attrs.corner_attrs.is_empty(), "{option} cannot reproduce the corner attribute interpolation for collapse");
            ensure!(self.attrs.edge_attrs.iter().all(|a|a.name==".select_edge" || a.values.values().all(|v|*v==a.default)),
                "{option} cannot reproduce the edge attribute merging for collapse");
        }
        let mut source=FlatMesh {
            positions:self.positions.iter().map(|p|p.to_array()).collect(),
            edges:self.edges.iter().map(|e|e.map(|v|v as i32)).collect(),
            face_offsets:vec![0],..Default::default()
        };
        let edge_lookup:std::collections::HashMap<_,_>=self.edges.iter().copied().enumerate().map(|(i,[a,b])|(key(a,b), i as i32)).collect();
        for f in &self.faces {
            for (a,b) in f.pairs() {
                source.corner_verts.push(a.vertex as i32);
                source.corner_edges.push(edge_lookup[&key(a.vertex,b.vertex)]);
            }
            source.face_offsets.push(source.corner_verts.len() as i32);
        }
        let mut changed=false;
        crate::blend_bridge::edit_reduction(&source,collapse,iterations,weight_factor,&mut |out,map,steps|{
            for &(a,b,t) in steps {
                self.attrs.blend_vert_into(a,&[(a,1.-t),(b,t)]);
            }
            let mut keep=vec![false;self.positions.len()];
            for &i in &map.point {keep[i]=true;}
            self.attrs.compact_verts(&keep);
            self.positions=out.positions.iter().copied().map(Vec3::from_array).collect();
            let new_edges:Vec<_>=out.edges.iter().map(|e|e.map(|v|v as usize)).collect();
            for layer in &mut self.attrs.edge_attrs {
                let old=std::mem::take(&mut layer.values);
                layer.values=new_edges.iter().zip(&map.edge).filter_map(|(&[a,b],&src)|{
                    let &[u,v]=self.edges.get(src)?;
                    Some((key(a,b),*old.get(&key(u,v))?))
                }).collect();
            }
            self.edges=new_edges;
            let corners:Vec<_>=self.faces.iter().enumerate().flat_map(|(f,face)|
                face.corners.iter().enumerate().map(move |(c,&corner)|(f,c,corner.uv))).collect();
            for layer in &mut self.attrs.face_attrs {
                let old=std::mem::take(&mut layer.values);
                layer.values=map.face.iter().map(|&f|old[f]).collect();
            }
            for layer in &mut self.attrs.corner_attrs {
                let old=std::mem::take(&mut layer.values);
                layer.values=out.face_offsets.windows(2).map(|span|{
                    (span[0] as usize..span[1] as usize).map(|i|{
                        let (f,c,_)=corners[map.corner[i]];old[f][c]
                    }).collect()
                }).collect();
            }
            self.faces=out.face_offsets.windows(2).zip(&map.face).map(|(span,&f)|{
                let src=&self.faces[f];
                Face{material:src.material,smooth:src.smooth,corners:(span[0] as usize..span[1] as usize).map(|i|
                    Corner{vertex:out.corner_verts[i] as usize,uv:corners[map.corner[i]].2}).collect()}
            }).collect();
            changed=true;
        })?;
        if changed {
            let mut state=EditSelection::from_mesh(self);
            for row in &mut state.flags {row.fill(1);}
            state.reconcile(self,select_mode);
            state.attach(self);
        }
        Ok(changed)
    }
}
