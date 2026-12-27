use super::{surface::dense, *};
use rayon::prelude::*;
use serde_json::Value as Options;

struct FlagColumn<'a> {
    values: Cow<'a, [u8]>,
    single: bool,
}

impl<'a> FlagColumn<'a> {
    fn load(columns: &'a Columns, name: &str, domain: i8) -> Option<Self> {
        let attr = columns.find(name, domain)?;
        Some(Self { values: dense(&attr.payload)?, single: attr.single })
    }

    fn at(&self, row: usize) -> bool {
        self.values.get(if self.single { 0 } else { row }).is_some_and(|&v| v != 0)
    }
}

impl NativeEngine {
    /// Read the faces under a projected outline, including every possible occluder.
    pub fn mesh_project_patch(
        &mut self, object: Handle, bounds: [Vec2; 2], project: impl Fn(Vec3) -> Vec2 + Sync,
    ) -> Result<Option<MeshPatch>> {
        let mesh = self.mesh_target_write(object)?;
        let Some(columns) = Columns::load(self, mesh)? else { return Ok(None); };
        let [vertices, _, faces, corners] = columns.counts;
        let Some(positions) = dense::<[f32; 3]>(&columns.position) else { return Ok(None); };
        let Some(offsets) = dense::<u32>(&columns.offsets) else { return Ok(None); };
        let Some(indices) = dense::<u32>(&columns.corner_verts) else { return Ok(None); };
        if positions.len() != vertices || indices.len() != corners
            || (faces != 0 && (offsets.len() != faces + 1 || offsets[0] != 0
                || offsets[faces] as usize != corners))
        {
            return Ok(None);
        }
        let projected: Vec<_> = positions.par_iter().map(|&p| project(Vec3::from_array(p))).collect();
        let budget = (faces.max(vertices) / 4).max(4096);
        let mut seeds = Vec::new();
        let [lo, hi] = bounds;
        for (face, span) in offsets.windows(2).enumerate() {
            let Some(corners) = indices.get(span[0] as usize..span[1] as usize) else { return Ok(None); };
            let mut min = Vec2::splat(f32::INFINITY);
            let mut max = Vec2::splat(f32::NEG_INFINITY);
            let mut clipped = false;
            for &v in corners {
                let Some(&p) = projected.get(v as usize) else { return Ok(None); };
                if p.is_finite() {
                    min = min.min(p);
                    max = max.max(p);
                } else {
                    clipped = true;
                }
            }
            // An edge crossing the eye plane can project outside its endpoint bounds.
            if min.is_finite() && (clipped || min.cmple(hi).all() && lo.cmple(max).all()) {
                seeds.push(face);
                if seeds.len() > budget { return Ok(None); }
            }
        }
        let active = self.mesh_active_face(mesh)?.filter(|&f| f < faces);
        if let Some(face) = active { seeds.push(face); }
        let Some(mut patch) = self.mesh_patch_with_seeds(object, [&[], &[], &seeds], true)? else {
            return Ok(None);
        };
        patch.preserve_active_face(active);
        Ok(Some(patch))
    }

    /// Find the parts touched by the plane before allocating a mutable BMesh.
    /// `None` leaves broad edits and legacy storage to the general path.
    pub fn mesh_bisect_plane(
        &mut self, object: Handle, origin: Vec3, normal: Vec3, op: &Options, mode: u8,
    ) -> Result<Option<bool>> {
        if !origin.is_finite() || !normal.is_finite() || normal == Vec3::ZERO { return Ok(None); }
        let mesh = self.mesh_target_write(object)?;
        let Some(columns) = Columns::load(self, mesh)? else { return Ok(None); };
        let Some(selected_edge) = FlagColumn::load(&columns, ".select_edge", DOMAIN_EDGE) else {
            return Ok(Some(false));
        };
        let Some(ends) = dense::<[u32; 2]>(&columns.edges) else { return Ok(None); };
        let Some(positions) = dense::<[f32; 3]>(&columns.position) else { return Ok(None); };
        let hidden_edge = FlagColumn::load(&columns, ".hide_edge", DOMAIN_EDGE);
        let selected = |e| selected_edge.at(e) && !hidden_edge.as_ref().is_some_and(|c| c.at(e));
        if !(0..ends.len()).any(selected) { return Ok(Some(false)); }
        let eps = op["threshold"].as_f64().unwrap_or(0.0001) as f32;
        let inner = op["clear_inner"].as_bool().unwrap_or(false);
        let outer = op["clear_outer"].as_bool().unwrap_or(false);
        let plane_offset = -normal.dot(origin);
        let dist: Vec<_> = positions.iter().map(|&p| {
            let d = normal.dot(Vec3::from_array(p)) + plane_offset;
            if d.abs() <= eps { 0. } else { d }
        }).collect();
        let budget = (columns.counts[0].max(columns.counts[2]) / 4).max(4096);
        let mut edges = Vec::new();
        for (e, &[a, b]) in ends.iter().enumerate() {
            if !selected(e) { continue; }
            let (Some(&a), Some(&b)) = (dist.get(a as usize), dist.get(b as usize)) else { return Ok(None); };
            if a == 0. || b == 0. || (a < 0.) != (b < 0.) {
                edges.push(e);
                if edges.len() > budget { return Ok(None); }
            }
        }
        let mut verts = Vec::new();
        if let Some(selected) = FlagColumn::load(&columns, ".select_vert", DOMAIN_POINT) {
            let hidden = FlagColumn::load(&columns, ".hide_vert", DOMAIN_POINT);
            for (v, &d) in dist.iter().enumerate() {
                if (d == 0. || inner && d < 0. || outer && d > 0.) && selected.at(v)
                    && !hidden.as_ref().is_some_and(|c| c.at(v))
                {
                    verts.push(v);
                    if verts.len() > budget { return Ok(None); }
                }
            }
        }
        drop(dist);
        let Some(mut patch) = self.mesh_patch_with_seeds(object, [&verts, &edges, &[]], true)? else {
            return Ok(None);
        };
        let (mut geometry, selection) = patch.take_input();
        let output = geometry.bisect_edit(op, &selection, mode).map_err(ShimError::invalid)?;
        if !self.mesh_patch_apply(patch, geometry, output)? { return Ok(None); }
        Ok(Some(true))
    }
}
