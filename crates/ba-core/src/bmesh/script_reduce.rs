use super::{Corner, EditSelection, Face, Mesh, key};
use anyhow::{Result, ensure};
use ba_blend::mesh::Mesh as FlatMesh;
use glam::Vec3;

impl Mesh {
    /// Collapse the selected mesh elements down to the adjusted edit-mode ratio.
    pub fn reduce_edit_geometry(
        &mut self, selection: &EditSelection, ratio: f32, weight_factor: f32, select_mode: u8,
        totals: Option<[usize; 2]>,
    ) -> Result<bool> {
        if selection.domain_ids(1).next().is_none() {
            return Ok(false);
        }
        let mut weights = vec![0.; self.positions.len()];
        for v in selection.domain_ids(0) { weights[v] = 1.; }
        let all_faces = selection.domain_ids(2).count() == self.faces.len();
        let adjusted = if all_faces || ratio == 0. {
            ratio
        } else {
            let mut basis = 0;
            let mut adjacent = 0;
            for face in &self.faces {
                let len = face.corners.len();
                let cost = if len > 4 { len - 2 } else { 1 };
                basis += cost;
                if face.corners.iter().any(|c| weights[c.vertex] != 0.) { adjacent += cost; }
            }
            let basis = totals.map_or(basis, |total| total[0]);
            if basis == 0 { return Ok(false); }
            1. - (1. - ratio) * (adjacent as f32 / basis as f32)
        };
        ensure!(self.attrs.corner_attrs.is_empty(), "'ratio={ratio}' cannot reproduce the corner attribute interpolation for collapse");
        ensure!(self.attrs.edge_attrs.iter().all(|a|a.name==".select_edge" || a.name==super::attrs::ROW_TRACE
            || a.values.values().all(|v|*v==a.default)),
            "'ratio={ratio}' cannot reproduce the edge attribute merging for collapse");
        let mut source=FlatMesh {
            positions:self.positions.iter().map(|p|p.to_array()).collect(),
            edges:self.edges.iter().map(|e|e.map(|v|v as i32)).collect(),
            face_offsets:vec![0].into(),..Default::default()
        };
        let edge_lookup:std::collections::HashMap<_,_>=self.edges.iter().copied().enumerate().map(|(i,[a,b])|(key(a,b), i as i32)).collect();
        for f in &self.faces {
            for (a,b) in f.pairs() {
                source.corner_verts.push(a.vertex as i32);
                source.corner_edges.push(edge_lookup[&key(a.vertex,b.vertex)]);
            }
            source.face_offsets.push(source.corner_verts.len() as i32);
        }
        let adjusted = if let Some([_, full_triangles]) = totals {
            // Zero-weight endpoints cannot collapse. The patch holds all faces
            // of the nonzero vertices, but the removal budget is the full mesh's.
            let triangles = source.corner_verts.len() - 2 * self.faces.len();
            let removed = full_triangles.saturating_sub((full_triangles as f32 * adjusted) as usize);
            let target = triangles.saturating_sub(removed);
            ((target as f32 + 0.5) / triangles as f32).min(1.)
        } else { adjusted };
        let mut changed=false;
        crate::blend_bridge::edit_reduction(&source,adjusted,weights,weight_factor,&mut |out,map,steps|{
            for &(a,b,t) in steps {
                self.attrs.blend_vert_into(a,&[(a,1.-t),(b,t)]);
            }
            let mut keep=vec![false;self.positions.len()];
            for &i in &map.point {keep[i]=true;}
            self.attrs.compact_verts(&keep);
            self.positions=out.positions.iter().copied().map(Vec3::from_array).collect();
            let mut edges: Vec<_> = out.edges.iter().zip(&map.edge)
                .map(|(ends, &src)| (ends.map(|v|v as usize), src)).collect();
            if totals.is_some() {
                // Existing edge slots precede the marker in authored order;
                // connections created by collapse follow it.
                edges.sort_by_key(|&(_, source)| source);
            }
            for layer in &mut self.attrs.edge_attrs {
                let old=std::mem::take(&mut layer.values);
                layer.values=edges.iter().filter_map(|&([a,b],src)|{
                    let &[u,v]=self.edges.get(src)?;
                    Some((key(a,b),*old.get(&key(u,v))?))
                }).collect();
            }
            self.edges=edges.into_iter().map(|(ends, _)| ends).collect();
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
            state.flush_up(self, if select_mode & 3 == 0 { select_mode | 2 } else { select_mode });
            state.attach(self);
        }
        Ok(changed)
    }
}
