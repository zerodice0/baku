use super::{GridKind, Sampling, grid_labels, public_name, read_sampled_grid};
use std::io;

pub struct ScalarTexture {
    pub dimensions: [usize; 3],
    pub origin: [i32; 3],
    pub maximum: [i32; 3],
    pub stride: usize,
    pub index_to_local: [[f32; 4]; 4],
    pub data: Vec<f32>,
}

pub fn scalar_texture(bytes: &[u8], name: &str, budget: usize) -> io::Result<Option<ScalarTexture>> {
    let budget = budget / std::mem::size_of::<f32>();
    if budget == 0 { return Ok(None); }
    let Some((label, _)) = grid_labels(bytes)?.into_iter().find(|&(label, kind)| {
        GridKind::from_tree(kind) == Some(GridKind::Float) && public_name(label) == name
    }) else { return Ok(None); };
    let (grid, maximum, stride) =
        read_sampled_grid::<[f32; 1]>(bytes, label, Sampling::Budget(budget), GridKind::Float)?;
    if grid.values.is_empty() { return Ok(None); }
    Ok(Some(ScalarTexture {
        dimensions: grid.dims, origin: grid.origin, maximum, stride,
        index_to_local: std::array::from_fn(|column| std::array::from_fn(|row| grid.transform[4*column + row] as f32)),
        data: grid.values.into_flattened(),
    }))
}
