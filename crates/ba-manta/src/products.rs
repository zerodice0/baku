use crate::grid::Grid;

mod liquid_mesh;
mod mc_cases;
mod secondary;
mod wavelet;
pub use liquid_mesh::{MeshBuilder,MeshSettings};
pub use secondary::{SecondaryBuilder,SecondarySettings};
pub use wavelet::NoiseBuilder;

#[derive(Default)]
pub struct Surface {
    /// Vertex positions relative to the domain center, normalized by its largest side.
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

fn refined(g: Grid, scale: usize) -> Option<Grid> {
    let [x,y,z] = g.dims;
    Grid::new([x.checked_mul(scale)?, y.checked_mul(scale)?, z.checked_mul(scale)?])
}


