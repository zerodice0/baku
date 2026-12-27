use crate::dom::{Handle, NativeEngine, Result, ShimError};
use glam::{DMat4, DVec3};
use rayon::prelude::*;

impl NativeEngine {
    pub fn edit_transform_shape_coordinates(&self, object: Handle, mesh: Handle) -> Result<Option<Vec<f32>>> {
        let active = self.value(object)?.int("shapenr").max(1) as usize - 1;
        let Some(key) = self.value(mesh)?.follow("key") else { return Ok(None); };
        let Some(block) = key.list("block").nth(active) else { return Ok(None); };
        let size = (block.int("totelem").max(0) as usize).checked_mul(12)
            .ok_or_else(|| ShimError::range("shape key coordinate count"))?;
        let bytes = block.data("data").and_then(|data| data.get(..size))
            .ok_or_else(|| ShimError::missing("shape key coordinates"))?;
        let value = self.value(mesh)?;
        // Blender writes the pre-rename `totvert`; `verts_num` only exists under a newer SDNA.
        let verts = value.int(if value.field("verts_num").is_some() { "verts_num" } else { "totvert" }).max(0) as usize;
        if size / 12 != verts { return Err(ShimError::invalid("shape key and mesh vertex counts differ")); }
        let endian = block.header().endian;
        Ok(Some(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_bits(endian.u32(*b))).collect()))
    }

    /// Apply one local-space affine to an already captured selection with no shape keys.
    pub fn write_edit_affine_positions(
        &mut self, mesh: Handle, rows: &[usize], original: &[[f32; 3]], transform: DMat4,
    ) -> Result<()> {
        if transform == DMat4::IDENTITY || rows.is_empty() { return Ok(()); }
        let transformed = |&point: &[f32; 3]| {
            transform.transform_point3(DVec3::from_array(point.map(f64::from))).as_vec3().to_array()
        };
        let coordinates: Vec<_> = if original.len() >= 32_768 {
            original.par_iter().with_min_len(8_192).map(transformed).collect()
        } else {
            original.iter().map(transformed).collect()
        };
        self.mesh_patch_affine_positions(mesh, rows, &coordinates)
    }

    pub fn write_edit_transform_positions(&mut self, object: Handle, mesh: Handle, original: &[[f32; 3]], updated: &[(usize, [f32; 3])]) -> Result<()> {
        if updated.is_empty() { return Ok(()); }
        let key = self.value(mesh)?.ptr("key");
        if key == 0 { return self.mesh_patch_positions(mesh, updated); }
        let active = self.value(object)?.int("shapenr").max(1) as i32 - 1;
        let deltas: Vec<_> = updated.iter().map(|&(i, p)| (i, std::array::from_fn(|j| p[j] - original[i][j]))).collect();
        self.sculpt_patch_shape_keys(mesh, key, active, &deltas)
    }
}
