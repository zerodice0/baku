use super::{EditSelection, Mesh};
use anyhow::Result;

impl Mesh {
    /// `mesh.offset_edge_loops`: zero width bands on both sides of the selected
    /// edges, leaving the new edges selected for the slide.
    pub fn offset_edit_loops(&mut self, s:&EditSelection, cap_endpoint:bool) -> Result<bool> {
        let edges:Vec<_>=s.domain_ids(1).collect();
        if edges.is_empty(){return Ok(false);}
        let result=self.apply_bm(crate::blend_bridge::BmEditOp::OffsetEdgeLoops { edges:&edges, cap_endpoint })?;
        let mut out=EditSelection::from_mesh(self);
        out.flags.iter_mut().for_each(|flags|flags.fill(0));
        for &i in &result.edges {
            if out.hidden[1][i]==0 {
                out.flags[1][i]=1;
                for v in self.edges[i] {out.flags[0][v]=1;}
            }
        }
        out.attach(self);
        Ok(true)
    }
}
