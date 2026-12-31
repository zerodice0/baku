//! Geometry Nodes volume, fog grid and signed-distance operations.
//!
//! Uses flat contiguous voxel arrays with `rayon` slice parallelism and a
//! zero-HashMap dual-contouring / Surface Nets mesher that emits watertight,
//! outward-oriented quad meshes. OpenVDB's adaptive topology is distinct.

use super::mesh_nodes::{Attr, Data, Domain, Geo, Storage, SurfaceTree};
use anyhow::{Context, Result, bail, ensure};
use glam::{Mat4, Vec3};
use rayon::prelude::*;
use std::collections::HashMap;
use std::rc::Rc;

/// A 3D scalar voxel grid (either fog/density or signed distance field).
///
/// Voxel `(x, y, z)` in `0..dims[0], 0..dims[1], 0..dims[2]` corresponds to
/// integer index-space coordinate `(origin_ijk[0] + x, origin_ijk[1] + y, origin_ijk[2] + z)`
/// and world-space position `transform * Vec3(ix, iy, iz)`.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::blend_bridge::eval) struct FloatGrid {
    pub dims: [usize; 3],
    pub origin_ijk: [i32; 3],
    pub transform: Mat4,
    pub background: f32,
    pub is_sdf: bool,
    pub values: Vec<f32>,
    pub active: Vec<bool>,
    /// Active OpenVDB tiles. The dense leaves still carry their samples so
    /// stencil operators can do random access without tree traversal.
    pub tiles: Vec<VoxelTile>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::blend_bridge::eval) struct VoxelTile {
    pub origin: [i32; 3],
    pub extent: i32,
}

impl VoxelTile {
    pub(super) fn end(self) -> [i32; 3] {
        self.origin.map(|i| i.saturating_add(self.extent - 1))
    }

    pub(super) fn coords(self) -> impl Iterator<Item = [i32; 3]> {
        let [x, y, z] = self.origin;
        let [xx, yy, zz] = self.end();
        (x..=xx).flat_map(move |x| (y..=yy).flat_map(move |y| (z..=zz).map(move |z| [x, y, z])))
    }
}

impl FloatGrid {
    pub(in crate::blend_bridge::eval) fn empty(voxel_size: f32, background: f32, is_sdf: bool) -> Self {
        let vs = if voxel_size.is_finite() && voxel_size > 0.0 {
            voxel_size
        } else {
            1.0
        };
        Self {
            dims: [0, 0, 0],
            origin_ijk: [0, 0, 0],
            transform: Mat4::from_scale(Vec3::splat(vs)),
            background,
            is_sdf,
            values: Vec::new(),
            active: Vec::new(),
            tiles: Vec::new(),
        }
    }

    #[inline]
    pub(in crate::blend_bridge::eval) fn is_empty(&self) -> bool {
        self.dims[0] == 0 || self.dims[1] == 0 || self.dims[2] == 0
    }

    #[inline]
    pub(in crate::blend_bridge::eval) fn len(&self) -> usize {
        self.active.len()
    }

    #[inline]
    pub(in crate::blend_bridge::eval) fn idx(&self, x: usize, y: usize, z: usize) -> usize {
        (z * self.dims[1] + y) * self.dims[0] + x
    }

    #[inline]
    pub(in crate::blend_bridge::eval) fn get_ijk(&self, ix: i32, iy: i32, iz: i32) -> f32 {
        let x = i64::from(ix) - i64::from(self.origin_ijk[0]);
        let y = i64::from(iy) - i64::from(self.origin_ijk[1]);
        let z = i64::from(iz) - i64::from(self.origin_ijk[2]);
        if x < 0
            || y < 0
            || z < 0
            || x as usize >= self.dims[0]
            || y as usize >= self.dims[1]
            || z as usize >= self.dims[2]
        {
            self.background
        } else {
            self.values[self.idx(x as usize, y as usize, z as usize)]
        }
    }

    #[inline]
    pub(in crate::blend_bridge::eval) fn voxel_size_approx(&self) -> f32 {
        let sx = self.transform.x_axis.truncate().length();
        let sy = self.transform.y_axis.truncate().length();
        let sz = self.transform.z_axis.truncate().length();
        let avg = (sx + sy + sz) / 3.0;
        if avg.is_finite() && avg > 1e-8 {
            avg
        } else {
            1.0
        }
    }

    #[inline]
    pub(in crate::blend_bridge::eval) fn index_to_world(&self, p: Vec3) -> Vec3 {
        self.transform.transform_point3(p)
    }

    pub(in crate::blend_bridge::eval) fn world_bounds(&self) -> Option<(Vec3, Vec3)> {
        if self.is_empty() {
            return None;
        }
        let lo = [
            self.origin_ijk[0] as f32,
            self.origin_ijk[1] as f32,
            self.origin_ijk[2] as f32,
        ];
        let hi = [
            (self.origin_ijk[0] + self.dims[0] as i32 - 1) as f32,
            (self.origin_ijk[1] + self.dims[1] as i32 - 1) as f32,
            (self.origin_ijk[2] + self.dims[2] as i32 - 1) as f32,
        ];
        let mut mn = Vec3::splat(f32::INFINITY);
        let mut mx = Vec3::splat(f32::NEG_INFINITY);
        for mask in 0..8 {
            let p = Vec3::new(
                if mask & 1 == 0 { lo[0] } else { hi[0] },
                if mask & 2 == 0 { lo[1] } else { hi[1] },
                if mask & 4 == 0 { lo[2] } else { hi[2] },
            );
            let w = self.index_to_world(p);
            mn = mn.min(w);
            mx = mx.max(w);
        }
        Some((mn, mx))
    }

    /// Sample in world space using `interp`:
    /// 0 = Nearest, 1 = Trilinear, 2 = Triquadratic, 3 = Tricubic.
    pub(in crate::blend_bridge::eval) fn sample_world(&self, inv_transform: &Mat4, pos: [f32; 3], interp: i32) -> f32 {
        if self.is_empty() {
            return self.background;
        }
        let p = inv_transform.transform_point3(Vec3::from_array(pos));
        self.sample_index_space(p, interp)
    }

    pub(in crate::blend_bridge::eval) fn sample_index_space(&self, p: Vec3, interp: i32) -> f32 {
        match interp {
            0 => self.get_ijk(p.x.round() as i32, p.y.round() as i32, p.z.round() as i32),
            1 => {
                let x0 = p.x.floor() as i32;
                let y0 = p.y.floor() as i32;
                let z0 = p.z.floor() as i32;
                let fx = p.x - x0 as f32;
                let fy = p.y - y0 as f32;
                let fz = p.z - z0 as f32;
                let c000 = self.get_ijk(x0, y0, z0);
                let c100 = self.get_ijk(x0 + 1, y0, z0);
                let c010 = self.get_ijk(x0, y0 + 1, z0);
                let c110 = self.get_ijk(x0 + 1, y0 + 1, z0);
                let c001 = self.get_ijk(x0, y0, z0 + 1);
                let c101 = self.get_ijk(x0 + 1, y0, z0 + 1);
                let c011 = self.get_ijk(x0, y0 + 1, z0 + 1);
                let c111 = self.get_ijk(x0 + 1, y0 + 1, z0 + 1);
                let c00 = c000 + (c100 - c000) * fx;
                let c10 = c010 + (c110 - c010) * fx;
                let c01 = c001 + (c101 - c001) * fx;
                let c11 = c011 + (c111 - c011) * fx;
                let c0 = c00 + (c10 - c00) * fy;
                let c1 = c01 + (c11 - c01) * fy;
                c0 + (c1 - c0) * fz
            }
            2 => {
                // Quadratic B-spline (3x3x3)
                let q = |t: f32| -> [f32; 3] {
                    [
                        0.5 * (0.5 - t) * (0.5 - t),
                        0.75 - t * t,
                        0.5 * (0.5 + t) * (0.5 + t),
                    ]
                };
                let cx = p.x.round() as i32;
                let cy = p.y.round() as i32;
                let cz = p.z.round() as i32;
                let wx = q(p.x - cx as f32);
                let wy = q(p.y - cy as f32);
                let wz = q(p.z - cz as f32);
                let mut sum = 0.0f32;
                for (kz, &wzv) in wz.iter().enumerate() {
                    for (ky, &wyv) in wy.iter().enumerate() {
                        let wzy = wzv * wyv;
                        for (kx, &wxv) in wx.iter().enumerate() {
                            sum += wzy
                                * wxv
                                * self.get_ijk(
                                    cx + kx as i32 - 1,
                                    cy + ky as i32 - 1,
                                    cz + kz as i32 - 1,
                                );
                        }
                    }
                }
                sum
            }
            _ => {
                let cubic = |[a,b,c,d]: [f32; 4], t: f32| {
                    let cub = (f64::from(d - a) / 6.0 + 0.5 * f64::from(b - c)) as f32;
                    let sqr = (0.5 * f64::from(a + c) - f64::from(b)) as f32;
                    let lin = 0.5 * (c - a);
                    let con = ((f64::from(a) + 4.0 * f64::from(b) + f64::from(c)) / 6.0) as f32;
                    t * (t * (t * cub + sqr) + lin) + con
                };
                let base = p.floor();
                let [x, y, z] = base.as_ivec3().to_array();
                let [u, v, w] = (p - base).to_array();
                cubic(std::array::from_fn(|dx| {
                    cubic(std::array::from_fn(|dy| {
                        cubic(std::array::from_fn(|dz| {
                            self.get_ijk(x + dx as i32 - 1, y + dy as i32 - 1, z + dz as i32 - 1)
                        }), w)
                    }), v)
                }), u)
            }
        }
    }
}

/// Volume geometry component holding named scalar grids.
#[derive(Clone, Default, Debug, PartialEq)]
pub(in crate::blend_bridge::eval) struct VolumeGeo {
    pub grids: Vec<(String, Rc<FloatGrid>)>,
    pub render_clipping: f32,
    pub render_velocity_scale: Option<f32>,
}

/// Keep an external or baked archive opaque until a grid operation can decode it.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::blend_bridge::eval) enum VolumeComponent {
    Archive { bytes: std::sync::Arc<[u8]>, source: Option<std::sync::Arc<str>> },
    Grids(VolumeGeo),
}

impl VolumeComponent {
    pub(in crate::blend_bridge::eval) fn grids(&self, budget: &mut usize) -> Result<std::borrow::Cow<'_, VolumeGeo>> {
        match self {
            Self::Grids(grids) => Ok(std::borrow::Cow::Borrowed(grids)),
            Self::Archive { bytes, source } => read_archive(bytes, None, budget)
                .map(std::borrow::Cow::Owned)
                .with_context(|| format!("reading OpenVDB grids from '{}'", source.as_deref().unwrap_or("baked volume"))),
        }
    }

    pub(in crate::blend_bridge::eval) fn grid_names(&self) -> Result<Vec<&str>> {
        Ok(match self {
            Self::Grids(grids) => grids.grids.iter().map(|(name, _)| name.as_str()).collect(),
            Self::Archive { bytes, source } => {
                let mut grids = ba_manta::cache::vdb::grid_names(bytes)?;
                if source.is_some() { grids.sort(); }
                grids
            }
        })
    }

    pub(in crate::blend_bridge::eval) fn grid_info(&self) -> Result<Vec<[&str; 2]>> {
        Ok(match self {
            Self::Grids(grids) => grids.grids.iter().map(|(name, _)| [name.as_str(), "FLOAT"]).collect(),
            Self::Archive { bytes, source } => {
                let mut grids = ba_manta::cache::vdb::grid_info(bytes)?;
                if source.is_some() { grids.sort_by_key(|&[name, _]| name); }
                grids
            }
        })
    }

    pub(in crate::blend_bridge::eval) fn transform(&mut self, transform: Mat4, budget: &mut usize) -> Result<()> {
        match self {
            Self::Grids(volume) => {
                for (_, grid) in &mut volume.grids {
                    super::charge(budget, grid.len())?;
                    let grid = Rc::make_mut(grid);
                    grid.transform = transform * grid.transform;
                }
            }
            Self::Archive { bytes, source } => {
                let transform = glam::DMat4::from_cols_array(&transform.to_cols_array().map(f64::from));
                let edited = ba_manta::cache::vdb::transform_archive(
                    bytes, super::simzone::volume_limit(*budget), source.is_some(),
                    |mat| (transform * glam::DMat4::from_cols_array(&mat)).to_cols_array(),
                )?;
                super::charge(budget, edited.len().div_ceil(12))?;
                *bytes = edited.into();
                *source = None;
            }
        }
        Ok(())
    }
}

pub(in crate::blend_bridge::eval) fn read_archive(
    bytes: &[u8], name: Option<&str>, budget: &mut usize,
) -> Result<VolumeGeo> {
    let mut volume = VolumeGeo::default();
    for (name, grid) in ba_manta::cache::vdb::float_grids(bytes, name, *budget)? {
        super::charge(budget, grid.values.len())?;
        let transform = Mat4::from_cols_array(&grid.transform.map(|v| v as f32));
        let origin = grid.origin;
        ensure!(transform.is_finite() && transform.determinant() != 0.0 &&
            grid.dims.iter().zip(origin).all(|(&n, i)| i > i32::MIN &&
                i64::from(i) + n as i64 + 8 < i64::from(i32::MAX)),
            "invalid OpenVDB grid transform or coordinates");
        volume.grids.push((name.to_owned(), Rc::new(FloatGrid {
            dims: grid.dims, origin_ijk: origin, transform, background: grid.background,
            is_sdf: grid.level_set, values: grid.values, active: grid.active,
            tiles: grid.active_tiles.into_iter().map(|(origin, extent)| VoxelTile { origin, extent }).collect(),
        })));
    }
    Ok(volume)
}

impl VolumeGeo {
    pub(in crate::blend_bridge::eval) fn single(name: &str, grid: FloatGrid) -> Self {
        Self {
            grids: vec![(name.to_owned(), Rc::new(grid))],
            ..Self::default()
        }
    }

    pub(in crate::blend_bridge::eval) fn get(&self, name: &str) -> Option<Rc<FloatGrid>> {
        self.grids
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, g)| g.clone())
    }

    pub(in crate::blend_bridge::eval) fn insert(&mut self, name: &str, grid: Rc<FloatGrid>) {
        if let Some((_, slot)) = self.grids.iter_mut().find(|(n, _)| n == name) {
            *slot = grid;
        } else {
            self.grids.push((name.to_owned(), grid));
        }
    }

    pub(in crate::blend_bridge::eval) fn remove(&mut self, name: &str) -> Option<Rc<FloatGrid>> {
        let pos = self.grids.iter().position(|(n, _)| n == name)?;
        Some(self.grids.remove(pos).1)
    }

    pub(in crate::blend_bridge::eval) fn total_voxels(&self) -> usize {
        self.grids.iter().map(|(_, g)| g.len()).sum()
    }

}

fn checked_grid_len(dims: [usize; 3], budget: &mut usize) -> Result<usize> {
    ensure!(dims.iter().all(|&n| n < i32::MAX as usize), "volume grid axis exceeds index range");
    let total = dims[0]
        .checked_mul(dims[1])
        .and_then(|v| v.checked_mul(dims[2]))
        .ok_or_else(|| anyhow::anyhow!("volume grid dimensions overflow"))?;
    super::charge(budget, total)?;
    Ok(total)
}

// Grid filters and surface queries do much more work per voxel than a
// value/active update. Keep smaller loops off the shared pool.
const PARALLEL_GRID_WORK: usize = 16_384;

fn for_grid_pair(
    values: &mut [f32], active: &mut [bool], slice_len: usize, work: usize,
    f: impl Fn((usize, (&mut [f32], &mut [bool]))) + Sync + Send,
) {
    if values.len() > slice_len && work >= PARALLEL_GRID_WORK {
        values.par_chunks_mut(slice_len).zip(active.par_chunks_mut(slice_len))
            .enumerate().for_each(f);
    } else {
        values.chunks_mut(slice_len).zip(active.chunks_mut(slice_len))
            .enumerate().for_each(f);
    }
}

fn for_grid_slice(
    values: &mut [f32], slice_len: usize, taps: usize,
    f: impl Fn((usize, &mut [f32])) + Sync + Send,
) {
    if values.len() > slice_len && values.len().saturating_mul(taps) >= PARALLEL_GRID_WORK {
        values.par_chunks_mut(slice_len).enumerate().for_each(f);
    } else {
        values.chunks_mut(slice_len).enumerate().for_each(f);
    }
}

fn for_voxel(values: &mut [f32], active: &mut [bool], f: impl Fn((&mut f32, &mut bool)) + Sync + Send) {
    if values.len() >= PARALLEL_GRID_WORK {
        values.par_iter_mut().zip(active.par_iter_mut()).for_each(f);
    } else {
        values.iter_mut().zip(active).for_each(f);
    }
}

fn build_surface_tree(geo: &Rc<Geo>, budget: &mut usize) -> Result<Option<SurfaceTree>> {
    if geo.positions.is_empty() || geo.face_count() == 0 {
        return Ok(None);
    }
    let triangle_count = geo.corner_verts.len() - geo.face_count() * 2;
    super::charge(budget, triangle_count)?;
    let mut tris = Vec::with_capacity(triangle_count);
    let mut face_tris = Vec::new();
    for f in 0..geo.face_count() {
        let verts = &geo.corner_verts[geo.face(f)];
        if verts.len() == 3 {
            tris.push([verts[0] as u32, verts[1] as u32, verts[2] as u32]);
        } else {
            crate::triangulate::triangles(
                verts.len(),
                |i| geo.positions[verts[i] as usize],
                &mut face_tris,
            )?;
            for &[a, b, c] in &face_tris {
                tris.push([verts[a] as u32, verts[b] as u32, verts[c] as u32]);
            }
        }
    }
    Ok(SurfaceTree::from_triangles(geo.clone(), tris))
}

fn index_bounds(min: [f32; 3], max: [f32; 3], size: f32, pad: i32) -> Result<([i32; 3], [usize; 3])> {
    let mut origin = [0; 3];
    let mut dims = [0; 3];
    for axis in 0..3 {
        let lo = f64::from((min[axis] / size).floor()) - f64::from(pad);
        let hi = f64::from((max[axis] / size).ceil()) + f64::from(pad);
        ensure!(
            lo > f64::from(i32::MIN) + 2.0 && hi < f64::from(i32::MAX) - 2.0 && hi >= lo,
            "volume grid coordinate exceeds index range"
        );
        origin[axis] = lo as i32;
        dims[axis] = (hi - lo + 1.0) as usize;
    }
    Ok((origin, dims))
}

fn mesh_bounds(positions: &[[f32; 3]]) -> Option<([f32; 3], [f32; 3])> {
    if positions.is_empty() {
        return None;
    }
    let mut mn = [f32::INFINITY; 3];
    let mut mx = [f32::NEG_INFINITY; 3];
    for p in positions {
        if !p.iter().all(|v| v.is_finite()) {
            continue;
        }
        for k in 0..3 {
            mn[k] = mn[k].min(p[k]);
            mx[k] = mx[k].max(p[k]);
        }
    }
    mn[0].is_finite().then_some((mn, mx))
}

fn active_grid_extent(grid: &FloatGrid) -> f32 {
    let [nx, ny, _] = grid.dims;
    let mut lo = [usize::MAX; 3];
    let mut hi = [0; 3];
    for (i, &active) in grid.active.iter().enumerate() {
        if !active { continue; }
        let p = [i % nx, (i / nx) % ny, i / (nx * ny)];
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    if lo[0] == usize::MAX { return 0.0; }
    let [x, y, z] = std::array::from_fn(|k| (hi[k] - lo[k]) as f32);
    (grid.transform.x_axis.truncate().abs() * x
        + grid.transform.y_axis.truncate().abs() * y
        + grid.transform.z_axis.truncate().abs() * z).max_element()
}

/// Convert a mesh to a narrow-band signed distance grid (`GeometryNodeMeshToSDFGrid`).
pub(in crate::blend_bridge::eval) fn mesh_to_sdf_grid(
    geo: &Rc<Geo>,
    voxel_size: f32,
    band_width_voxels: i32,
    budget: &mut usize,
) -> Result<FloatGrid> {
    ensure!(
        voxel_size.is_finite() && voxel_size > 1e-6,
        "invalid SDF voxel size"
    );
    let band_vox = band_width_voxels.max(1);
    let half_width = band_vox as f32 * voxel_size;
    let Some((mn, mx)) = mesh_bounds(&geo.positions) else {
        return Ok(FloatGrid::empty(voxel_size, half_width, true));
    };
    let Some(tree) = build_surface_tree(geo, budget)? else {
        return Ok(FloatGrid::empty(voxel_size, half_width, true));
    };
    let tree = tree.view();
    let ([ox, oy, oz], dims) = index_bounds(mn, mx, voxel_size, band_vox.saturating_add(1))?;
    let total = checked_grid_len(dims, budget)?;
    let slice_len = dims[0] * dims[1];
    let mut values = vec![half_width; total];
    let mut active = vec![false; total];
    let [nx, ny, _] = dims;

    for_grid_pair(&mut values, &mut active, slice_len, total.saturating_mul(8), |(z, (v_slice, a_slice))| {
            let wz = (oz + z as i32) as f32 * voxel_size;
            for y in 0..ny {
                let wy = (oy + y as i32) as f32 * voxel_size;
                let row = y * nx;
                for x in 0..nx {
                    let wx = (ox + x as i32) as f32 * voxel_size;
                    let p = [wx, wy, wz];
                    let dist = tree.nearest(p).map_or(half_width, |c| c.distance);
                    let inside = tree.is_inside(p);
                    let signed = if inside { -dist } else { dist };
                    let clamped = signed.clamp(-half_width, half_width);
                    v_slice[row + x] = clamped;
                    a_slice[row + x] = dist < half_width;
                }
            }
        });

    Ok(FloatGrid {
        dims,
        origin_ijk: [ox, oy, oz],
        transform: Mat4::from_scale(Vec3::splat(voxel_size)),
        background: half_width,
        is_sdf: true,
        values,
        active,
        tiles: Vec::new(),
    })
}

/// Convert a mesh to a fog density grid (`GeometryNodeMeshToDensityGrid`).
pub(in crate::blend_bridge::eval) fn mesh_to_density_grid(
    geo: &Rc<Geo>,
    density: f32,
    voxel_size: f32,
    gradient_width: f32,
    budget: &mut usize,
) -> Result<FloatGrid> {
    if density <= 0.0 {
        return Ok(FloatGrid::empty(voxel_size.max(1e-3), 0.0, false));
    }
    let gw = gradient_width.max(voxel_size);
    let band_vox = ((gw / voxel_size).ceil() as i32).max(2);
    let mut sdf = mesh_to_sdf_grid(geo, voxel_size, band_vox, budget)?;
    let inv_gw = 1.0 / gw.max(1e-6);
    for_voxel(&mut sdf.values, &mut sdf.active, |(v, a)| {
            if *v < 0.0 {
                let t = ((-*v) * inv_gw).clamp(0.0, 1.0);
                *v = t * density;
                *a = *v > 0.0;
            } else {
                *v = 0.0;
                *a = false;
            }
        });
    sdf.background = 0.0;
    sdf.is_sdf = false;
    Ok(sdf)
}

/// `GeometryNodeMeshToVolume`.
pub(in crate::blend_bridge::eval) fn mesh_to_volume(
    geo: &Rc<Geo>,
    density: f32,
    res_mode: i32,
    voxel_size: f32,
    voxel_amount: f32,
    interior_band_width: f32,
    budget: &mut usize,
) -> Result<VolumeGeo> {
    let Some((mn, mx)) = mesh_bounds(&geo.positions) else {
        return Ok(VolumeGeo::default());
    };
    if density <= 0.0 || geo.face_count() == 0 {
        return Ok(VolumeGeo::default());
    }
    // Mesh to Volume uses the box diagonal, not its longest side.
    let vs = if res_mode == 1 {
        voxel_size
    } else if voxel_amount > 0.0 {
        Vec3::from_array(mx).distance(Vec3::from_array(mn)) / voxel_amount.max(1.0)
    } else {
        return Ok(VolumeGeo::default());
    };
    if vs <= 0.0 {
        return Ok(VolumeGeo::default());
    }
    let band = interior_band_width.max(vs);
    let grid = mesh_to_density_grid(geo, density, vs, band, budget)?;
    Ok(VolumeGeo::single("density", grid))
}

/// `GeometryNodePointsToSDFGrid`.
pub(in crate::blend_bridge::eval) fn points_to_sdf_grid(
    positions: &[[f32; 3]],
    radii: &[f32],
    voxel_size: f32,
    budget: &mut usize,
) -> Result<FloatGrid> {
    ensure!(
        voxel_size.is_finite() && voxel_size > 1e-6,
        "invalid SDF voxel size"
    );
    // ParticlesToLevelSet rasterizes in index space and Blender applies
    // the world transform afterward. The resulting band is one voxel
    // wide but the stored distances are also in voxel units.
    let inv = voxel_size.recip();
    if positions.is_empty() {
        return Ok(FloatGrid::empty(voxel_size, 1.0, true));
    }
    let mut mn = [f32::INFINITY; 3];
    let mut mx = [f32::NEG_INFINITY; 3];
    let mut any = false;
    for (i, p) in positions.iter().enumerate() {
        let r = radii.get(i).copied().unwrap_or(0.0);
        if r <= 0.0 || !p.iter().all(|v| v.is_finite()) || !r.is_finite() {
            continue;
        }
        any = true;
        for k in 0..3 {
            mn[k] = mn[k].min(p[k] - r);
            mx[k] = mx[k].max(p[k] + r);
        }
    }
    if !any {
        return Ok(FloatGrid::empty(voxel_size, 1.0, true));
    }
    let ([ox, oy, oz], dims) = index_bounds(mn, mx, voxel_size, 4)?;
    let total = checked_grid_len(dims, budget)?;
    let mut values = vec![1.0; total];
    let mut active = vec![false; total];
    let [nx, ny, nz] = dims;

    // Splat each sphere's narrow-band AABB directly into the flat grid.
    for (i, p) in positions.iter().enumerate() {
        let r = radii.get(i).copied().unwrap_or(0.0);
        if r <= 0.0 || !p.iter().all(|v| v.is_finite()) || !r.is_finite() {
            continue;
        }
        let reach = r + voxel_size;
        let x0 = (((p[0] - reach) / voxel_size).floor() as i32 - ox).clamp(0, nx as i32 - 1) as usize;
        let x1 = (((p[0] + reach) / voxel_size).ceil() as i32 - ox).clamp(0, nx as i32 - 1) as usize;
        let y0 = (((p[1] - reach) / voxel_size).floor() as i32 - oy).clamp(0, ny as i32 - 1) as usize;
        let y1 = (((p[1] + reach) / voxel_size).ceil() as i32 - oy).clamp(0, ny as i32 - 1) as usize;
        let z0 = (((p[2] - reach) / voxel_size).floor() as i32 - oz).clamp(0, nz as i32 - 1) as usize;
        let z1 = (((p[2] + reach) / voxel_size).ceil() as i32 - oz).clamp(0, nz as i32 - 1) as usize;
        for z in z0..=z1 {
            let dz = (oz + z as i32) as f32 * voxel_size - p[2];
            for y in y0..=y1 {
                let dy = (oy + y as i32) as f32 * voxel_size - p[1];
                let dyz2 = dy * dy + dz * dz;
                let base = (z * ny + y) * nx;
                for x in x0..=x1 {
                    let dx = (ox + x as i32) as f32 * voxel_size - p[0];
                    let d = ((dx * dx + dyz2).sqrt() - r) * inv;
                    let idx = base + x;
                    if d < values[idx] {
                        values[idx] = d.max(-1.0);
                        active[idx] = d.abs() <= 1.0;
                    }
                }
            }
        }
    }

    Ok(FloatGrid {
        dims,
        origin_ijk: [ox, oy, oz],
        transform: Mat4::from_scale(Vec3::splat(voxel_size)),
        background: 1.0,
        is_sdf: true,
        values,
        active,
        tiles: Vec::new(),
    })
}

/// `GeometryNodePointsToVolume`.
pub(in crate::blend_bridge::eval) fn points_to_volume(
    positions: &[[f32; 3]],
    radii: &[f32],
    density: f32,
    res_mode: i32,
    voxel_size: f32,
    voxel_amount: f32,
    budget: &mut usize,
) -> Result<VolumeGeo> {
    if positions.is_empty() || density <= 0.0 {
        return Ok(VolumeGeo::default());
    }
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    let mut radius = 0.0f32;
    for (&position, &r) in positions.iter().zip(radii) {
        let position = Vec3::from_array(position);
        if r > 0.0 && r.is_finite() && position.is_finite() {
            min = min.min(position);
            max = max.max(position);
            radius = radius.max(r);
        }
    }
    if radius == 0.0 { return Ok(VolumeGeo::default()); }
    let vs = if res_mode == 1 { voxel_size } else if voxel_amount > 1.0 {
        (min.distance(max) + 2.0 * radius) / voxel_amount
    } else { 0.0 };
    if vs <= 0.0 {
        return Ok(VolumeGeo::default());
    }
    let mut sdf = points_to_sdf_grid(positions, radii, vs, budget)?;
    for_voxel(&mut sdf.values, &mut sdf.active, |(v, a)| {
            if *v < 0.0 {
                *v = (-*v).min(1.0) * density;
                *a = *v > 0.0;
            } else {
                *v = 0.0;
                *a = false;
            }
        });
    sdf.background = 0.0;
    sdf.is_sdf = false;
    Ok(VolumeGeo::single("density", sdf))
}

/// Build the voxel-center positions and `FloatGrid` metadata for `GeometryNodeVolumeCube`.
pub(in crate::blend_bridge::eval) fn volume_cube_coords(
    min: [f32; 3],
    max: [f32; 3],
    res: [usize; 3],
    budget: &mut usize,
) -> Result<(Vec<[f32; 3]>, Mat4)> {
    ensure!(res.iter().all(|&n| n >= 2), "volume cube needs two voxels per axis");
    let total = checked_grid_len(res, budget)?;
    let sx = (max[0] - min[0]) / ((res[0] - 1) as f32);
    let sy = (max[1] - min[1]) / ((res[1] - 1) as f32);
    let sz = (max[2] - min[2]) / ((res[2] - 1) as f32);
    ensure!([sx,sy,sz].into_iter().all(|s| s.is_finite() && s.abs() > 1e-6), "invalid volume cube bounds");
    let origin = Vec3::from_array(min);
    let transform = Mat4::from_translation(origin) * Mat4::from_scale(Vec3::new(sx, sy, sz));
    let mut coords = Vec::with_capacity(total);
    for z in 0..res[2] {
        let wz = origin.z + z as f32 * sz;
        for y in 0..res[1] {
            let wy = origin.y + y as f32 * sy;
            for x in 0..res[0] {
                coords.push([origin.x + x as f32 * sx, wy, wz]);
            }
        }
    }
    Ok((coords, transform))
}

/// `GeometryNodeSetGridBackground`.
pub(in crate::blend_bridge::eval) fn set_grid_background(
    grid: &FloatGrid,
    background: f32,
    update_inactive: bool,
) -> FloatGrid {
    let mut out = grid.clone();
    out.background = background;
    for (v, &active) in out.values.iter_mut().zip(&out.active) {
        if active { continue; }
        if update_inactive || *v == grid.background {
            *v = background;
        } else if *v == -grid.background {
            *v = -background;
        }
    }
    out
}

/// `GeometryNodeSDFGridOffset`: positive `distance` expands the surface (`sdf - distance`).
pub(in crate::blend_bridge::eval) fn sdf_grid_offset(grid: &FloatGrid, distance: f32) -> FloatGrid {
    let mut out = grid.clone();
    let band = out.background.abs();
    for_voxel(&mut out.values, &mut out.active, |(v, active)| {
        if *active {
            *v = (*v - distance).clamp(-band,band);
            *active = v.abs() < band;
        }
    });
    out.is_sdf = true;
    out
}

/// `GeometryNodeSDFGridBoolean`: 0 = INTERSECT, 1 = UNION, 2 = DIFFERENCE.
pub(in crate::blend_bridge::eval) fn sdf_grid_boolean(
    op: i32,
    grids: &[&FloatGrid],
    budget: &mut usize,
) -> Result<FloatGrid> {
    if grids.is_empty() {
        return Ok(FloatGrid::empty(1.0, 1.0, true));
    }
    if grids.len() == 1 {
        return Ok(grids[0].clone());
    }
    let vs = grids
        .iter()
        .filter(|g| !g.is_empty())
        .map(|g| g.voxel_size_approx())
        .fold(f32::INFINITY, f32::min);
    if !vs.is_finite() {
        return Ok(grids[0].clone());
    }
    let mut mn = Vec3::splat(f32::INFINITY);
    let mut mx = Vec3::splat(f32::NEG_INFINITY);
    for g in grids {
        if let Some((a, b)) = g.world_bounds() {
            mn = mn.min(a);
            mx = mx.max(b);
        }
    }
    let bg = grids
        .iter()
        .map(|g| g.background.abs())
        .fold(3.0 * vs, f32::max);
    let ([ox, oy, oz], dims) = index_bounds(mn.to_array(), mx.to_array(), vs, 1)?;
    let total = checked_grid_len(dims, budget)?;
    let invs: Vec<Mat4> = grids.iter().map(|g| g.transform.inverse()).collect();
    let [nx, ny, _] = dims;
    let slice_len = nx * ny;
    let mut values = vec![bg; total];
    let mut active = vec![false; total];

    let work = total.saturating_mul(8).saturating_mul(grids.len());
    for_grid_pair(&mut values, &mut active, slice_len, work, |(z, (v_slice, a_slice))| {
            let wz = (oz + z as i32) as f32 * vs;
            for y in 0..ny {
                let wy = (oy + y as i32) as f32 * vs;
                let row = y * nx;
                for x in 0..nx {
                    let wp = [(ox + x as i32) as f32 * vs, wy, wz];
                    let mut acc = grids[0].sample_world(&invs[0], wp, 1);
                    for (g, inv) in grids[1..].iter().zip(&invs[1..]) {
                        let b = g.sample_world(inv, wp, 1);
                        acc = match op {
                            0 => acc.max(b),  // INTERSECT
                            1 => acc.min(b),  // UNION
                            _ if acc == 0.0 && b == 0.0 => f32::EPSILON * vs,
                            _ => acc.max(-b), // DIFFERENCE
                        };
                    }
                    v_slice[row + x] = acc;
                    a_slice[row + x] = acc.abs() < bg;
                }
            }
        });

    Ok(FloatGrid {
        dims,
        origin_ijk: [ox, oy, oz],
        transform: Mat4::from_scale(Vec3::splat(vs)),
        background: bg,
        is_sdf: true,
        values,
        active,
        tiles: Vec::new(),
    })
}

/// Narrow-band SDF box-mean filter (`GeometryNodeSDFGridMean`).
pub(in crate::blend_bridge::eval) fn sdf_grid_mean(grid: &FloatGrid, width: i32, iterations: i32) -> FloatGrid {
    if grid.is_empty() || iterations <= 0 || width <= 0 {
        return grid.clone();
    }
    let r = width.max(1);
    let mut cur = grid.clone();
    let [nx, ny, _] = cur.dims;
    let [ox, oy, oz] = cur.origin_ijk;
    let slice_len = nx * ny;
    let side = (2 * r + 1) as f32;
    let inv = 1.0 / (side * side * side);
    let taps = (side as usize).saturating_pow(3);
    for _ in 0..iterations {
        let mut next = cur.values.clone();
        for_grid_slice(&mut next, slice_len, taps, |(z, slice)| {
                let iz = oz + z as i32;
                for y in 0..ny {
                    let iy = oy + y as i32;
                    let row = y * nx;
                    for x in 0..nx {
                        let ix = ox + x as i32;
                        let mut s = 0.0f32;
                        for dz in -r..=r {
                            for dy in -r..=r {
                                for dx in -r..=r {
                                    s += cur.get_ijk(ix + dx, iy + dy, iz + dz);
                                }
                            }
                        }
                        slice[row + x] = s * inv;
                    }
                }
            });
        cur.values = next;
    }
    cur
}

/// Narrow-band SDF median filter (`GeometryNodeSDFGridMedian`).
pub(in crate::blend_bridge::eval) fn sdf_grid_median(grid: &FloatGrid, width: i32, iterations: i32) -> FloatGrid {
    if grid.is_empty() || iterations <= 0 || width <= 0 {
        return grid.clone();
    }
    let r = width.max(1);
    let mut cur = grid.clone();
    let [nx, ny, _] = cur.dims;
    let [ox, oy, oz] = cur.origin_ijk;
    let slice_len = nx * ny;
    let cap = ((2 * r + 1) * (2 * r + 1) * (2 * r + 1)) as usize;
    for _ in 0..iterations {
        let mut next = cur.values.clone();
        for_grid_slice(&mut next, slice_len, cap, |(z, slice)| {
                let mut buf = Vec::with_capacity(cap);
                let iz = oz + z as i32;
                for y in 0..ny {
                    let iy = oy + y as i32;
                    let row = y * nx;
                    for x in 0..nx {
                        let ix = ox + x as i32;
                        buf.clear();
                        for dz in -r..=r {
                            for dy in -r..=r {
                                for dx in -r..=r {
                                    buf.push(cur.get_ijk(ix + dx, iy + dy, iz + dz));
                                }
                            }
                        }
                        let mid = buf.len() / 2;
                        buf.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
                        slice[row + x] = buf[mid];
                    }
                }
            });
        cur.values = next;
    }
    cur
}

/// Narrow-band SDF Laplacian / mean-curvature / fillet smoothing.
/// `mode`: 0 = Laplacian, 1 = MeanCurvature, 2 = Fillet (only smooth concave/negative-laplacian).
pub(in crate::blend_bridge::eval) fn sdf_grid_smooth(grid: &FloatGrid, iterations: i32, mode: u8) -> FloatGrid {
    if grid.is_empty() || iterations <= 0 {
        return grid.clone();
    }
    let mut cur = grid.clone();
    let [nx, ny, _] = cur.dims;
    let [ox, oy, oz] = cur.origin_ijk;
    let slice_len = nx * ny;
    for _ in 0..iterations {
        let mut next = cur.values.clone();
        for_grid_slice(&mut next, slice_len, 7, |(z, slice)| {
                let iz = oz + z as i32;
                for y in 0..ny {
                    let iy = oy + y as i32;
                    let row = y * nx;
                    for x in 0..nx {
                        let ix = ox + x as i32;
                        let c = cur.get_ijk(ix, iy, iz);
                        let lap = cur.get_ijk(ix - 1, iy, iz)
                            + cur.get_ijk(ix + 1, iy, iz)
                            + cur.get_ijk(ix, iy - 1, iz)
                            + cur.get_ijk(ix, iy + 1, iz)
                            + cur.get_ijk(ix, iy, iz - 1)
                            + cur.get_ijk(ix, iy, iz + 1)
                            - 6.0 * c;
                        let delta = match mode {
                            2 => (lap * (1.0 / 12.0)).min(0.0),
                            _ => lap * (1.0 / 12.0),
                        };
                        slice[row + x] = c + delta;
                    }
                }
            });
        cur.values = next;
    }
    cur
}

/// Resample the index lattice while retaining the original grid's world transform.
fn resample_grid(grid: &FloatGrid, scale: f32, budget: &mut usize) -> Result<FloatGrid> {
    let min = grid.origin_ijk.map(|v| v as f32);
    let max = std::array::from_fn(|i| min[i] + (grid.dims[i] - 1) as f32);
    let ([ox, oy, oz], dims) = index_bounds(min, max, scale, 1)?;
    let total = checked_grid_len(dims, budget)?;
    let [nx, ny, _] = dims;
    let slice_len = nx * ny;
    let mut values = vec![grid.background; total];
    let mut active = vec![false; total];
    for_grid_pair(&mut values, &mut active, slice_len, total.saturating_mul(8), |(z, (vs_out, as_out))| {
            let iz = (oz + z as i32) as f32 * scale;
            for y in 0..ny {
                let iy = (oy + y as i32) as f32 * scale;
                let row = y * nx;
                for x in 0..nx {
                    let ix = (ox + x as i32) as f32 * scale;
                    let v = grid.sample_index_space(Vec3::new(ix, iy, iz), 1);
                    vs_out[row + x] = v;
                    as_out[row + x] = (v - grid.background).abs() > 1e-7;
                }
            }
        });
    Ok(FloatGrid {
        dims,
        origin_ijk: [ox, oy, oz],
        transform: grid.transform * Mat4::from_scale(Vec3::splat(scale)),
        background: grid.background,
        is_sdf: grid.is_sdf,
        values,
        active,
        tiles: Vec::new(),
    })
}

const CUBE_CORNERS: [[i32; 3]; 8] = [
    [0, 0, 0],
    [1, 0, 0],
    [0, 1, 0],
    [1, 1, 0],
    [0, 0, 1],
    [1, 0, 1],
    [0, 1, 1],
    [1, 1, 1],
];

const CUBE_EDGES: [[usize; 2]; 12] = [
    [0, 1], [2, 3], [4, 5], [6, 7], // X
    [0, 2], [1, 3], [4, 6], [5, 7], // Y
    [0, 4], [1, 5], [2, 6], [3, 7], // Z
];

/// Extract a watertight, outward-oriented quad mesh from `grid` at `threshold`
/// using Surface Nets (dual contouring with edge-crossing centroid placement).
///
/// Works for both SDF grids (inside: `v < threshold`) and fog/density grids
/// (inside: `v >= threshold`).
pub(in crate::blend_bridge::eval) fn grid_to_mesh(
    grid: &FloatGrid,
    threshold: f32,
    adaptivity: f32,
    budget: &mut usize,
) -> Result<Geo> {
    if grid.is_empty() || !threshold.is_finite() {
        return Ok(Geo::default());
    }
    let [nx, ny, nz] = grid.dims;
    // Pad by 1 background voxel on every side: cells span -1..nx (count nx+1).
    let cx_n = nx + 1;
    let cy_n = ny + 1;
    let cz_n = nz + 1;
    let cell_count = checked_grid_len([cx_n, cy_n, cz_n], budget)?;

    let inside_less = if grid.is_sdf {
        true
    } else {
        grid.background > threshold
    };
    let is_inside = |v: f32| -> bool {
        if grid.is_sdf {
            // A lattice point exactly on the level set is solid. Otherwise
            // the cell touching an aligned sharp corner is classified wholly
            // outside, shaving one cell off the three intersecting faces.
            v <= threshold
        } else if inside_less {
            v < threshold
        } else {
            v >= threshold
        }
    };
    let sample = |x: i32, y: i32, z: i32| -> f32 {
        if x < 0 || y < 0 || z < 0 || x >= nx as i32 || y >= ny as i32 || z >= nz as i32 {
            grid.background
        } else {
            grid.values[grid.idx(x as usize, y as usize, z as usize)]
        }
    };

    // Both point offsets and polygon pools follow OpenVDB's root, internal
    // node, leaf and voxel order. Each worker owns a leaf and never changes
    // its order, even when scheduling changes.
    let origin = grid.origin_ijk;
    let lo = origin.map(|i| i.saturating_sub(1));
    let hi = std::array::from_fn(|i| origin[i].saturating_add(grid.dims[i] as i32 - 1));
    let mut leaves: Vec<_> = super::gn_grid_ops::boxes(lo, hi, 8).collect();
    leaves.sort_unstable_by_key(|&p| super::gn_grid_ops::openvdb_key(p));
    let verts_for_leaf = |leaf: [i32; 3]| -> Vec<(usize, [f32; 3], u8)> {
        let index = |i, p| (p - origin[i] + 1) as usize;
        let [xmin, ymin, zmin] = std::array::from_fn(|i| index(i, lo[i].max(leaf[i])));
        let [xmax, ymax, zmax] = std::array::from_fn(|i| index(i, hi[i].min(leaf[i] + 7)));
        let mut local = Vec::new();
        for cx in xmin..=xmax {
            let gx = cx as i32 - 1;
            for cy in ymin..=ymax {
                let gy = cy as i32 - 1;
                for cz in zmin..=zmax {
                    let gz = cz as i32 - 1;
                    let vals = if cx > 0 && cy > 0 && cz > 0 && cx < nx && cy < ny && cz < nz {
                        let a = grid.idx(cx - 1, cy - 1, cz - 1);
                        let b = a + nx;
                        let c = a + nx * ny;
                        let d = b + nx * ny;
                        let v = &grid.values;
                        [v[a], v[a + 1], v[b], v[b + 1], v[c], v[c + 1], v[d], v[d + 1]]
                    } else {
                        CUBE_CORNERS.map(|[x, y, z]| sample(gx + x, gy + y, gz + z))
                    };
                    let mask = vals.into_iter().enumerate().fold(0u8, |mask, (i, value)|
                        mask | (u8::from(is_inside(value)) << i));
                    if mask == 0 || mask == 255 {
                        continue;
                    }
                    let mut sum = Vec3::ZERO;
                    let mut hits = 0u32;
                    for &[a, b] in &CUBE_EDGES {
                        if (mask >> a ^ mask >> b) & 1 == 0 {
                            continue;
                        }
                        let va = vals[a];
                        let denom = vals[b] - va;
                        let t = if denom.abs() > 1e-12 {
                            ((threshold - va) / denom).clamp(0.0, 1.0)
                        } else {
                            0.5
                        };
                        let ca = CUBE_CORNERS[a];
                        let cb = CUBE_CORNERS[b];
                        sum.x += ca[0] as f32 + (cb[0] - ca[0]) as f32 * t;
                        sum.y += ca[1] as f32 + (cb[1] - ca[1]) as f32 * t;
                        sum.z += ca[2] as f32 + (cb[2] - ca[2]) as f32 * t;
                        hits += 1;
                    }
                    let avg = sum / hits as f32;
                    let idx_pos = Vec3::new(
                        (origin[0] + gx) as f32 + avg.x,
                        (origin[1] + gy) as f32 + avg.y,
                        (origin[2] + gz) as f32 + avg.z,
                    );
                    let wp = grid.index_to_world(idx_pos).to_array();
                    local.push(((cz * cy_n + cy) * cx_n + cx, wp, mask));
                }
            }
        }
        local
    };
    let work = cell_count.saturating_mul(8);
    let leaf_verts: Vec<_> = if leaves.len() > 1 && work >= PARALLEL_GRID_WORK {
        leaves.into_par_iter().map(verts_for_leaf).collect()
    } else {
        leaves.into_iter().map(verts_for_leaf).collect()
    };

    let total_verts: usize = leaf_verts.iter().map(Vec::len).sum();
    if total_verts == 0 {
        return Ok(Geo::default());
    }
    super::charge(budget, total_verts)?;
    let mut cell_vert = vec![-1i32; cell_count];
    let mut positions = Vec::with_capacity(total_verts);
    let mut coords = Vec::new();
    if adaptivity > 0.0 {
        super::charge(budget, total_verts)?;
        coords.reserve_exact(total_verts);
    }
    for &(ci, pos, _) in leaf_verts.iter().flatten() {
        cell_vert[ci] = positions.len() as i32;
        positions.push(pos);
        if adaptivity > 0.0 {
            coords.push([
                (ci % cx_n) as i32 - 1 + origin[0],
                ((ci / cx_n) % cy_n) as i32 - 1 + origin[1],
                (ci / (cx_n * cy_n)) as i32 - 1 + origin[2],
            ]);
        }
    }

    // Only intersected cells own polygons. The saved case masks replace a
    // second scan of the full dense buffer and keep leaf/voxel/axis order.
    let flip_det = grid.transform.determinant() < 0.0;
    let mut corner_verts = Vec::with_capacity(total_verts * 4);
    let mut face_offsets = Vec::with_capacity(total_verts + 1);
    face_offsets.push(0);
    let mut push_quad = |mut q: [i32; 4], flip: bool| {
        if q.iter().any(|&v| v < 0) {
            return;
        }
        if flip ^ flip_det {
            q.reverse();
        }
        corner_verts.extend_from_slice(&q);
        face_offsets.push(corner_verts.len() as i32);
    };

    let slice_stride = cx_n * cy_n;
    for &(index, _, mask) in leaf_verts.iter().flatten() {
        let cx = index % cx_n;
        let cy = (index / cx_n) % cy_n;
        let cz = index / slice_stride;
        let inside = mask & 1 != 0;
        let start = cell_vert[index];
        if cy > 0 && cz > 0 && inside != (mask & 2 != 0) {
            let y = index - cx_n;
            let z = index - slice_stride;
            push_quad([start, cell_vert[y], cell_vert[z - cx_n], cell_vert[z]], !inside);
        }
        if cx > 0 && cz > 0 && inside != (mask & 4 != 0) {
            let z = index - slice_stride;
            push_quad([start, cell_vert[z], cell_vert[z - 1], cell_vert[index - 1]], !inside);
        }
        if cx > 0 && cy > 0 && inside != (mask & 16 != 0) {
            let y = index - cx_n;
            push_quad([start, cell_vert[y], cell_vert[y - 1], cell_vert[index - 1]], inside);
        }
    }

    if corner_verts.is_empty() {
        return Ok(Geo::default());
    }
    let (positions,corner_verts,face_offsets) = adapt_surface(
        positions,corner_verts,face_offsets,&coords,grid,&is_inside,adaptivity,budget,
    )?;
    let mut mesh = ba_blend::mesh::Mesh {
        corner_verts: corner_verts.into(), face_offsets: face_offsets.into(), ..Default::default()
    };
    super::super::stack_geometry::calc_edges(&mut mesh)?;
    let mut geo = Geo {
        positions,
        edges: mesh.edges.shared_vec().map(Into::into).unwrap_or_default(),
        corner_verts: mesh.corner_verts.shared_vec().map(Into::into).unwrap_or_default(),
        corner_edges: mesh.corner_edges.shared_vec().map(Into::into).unwrap_or_default(),
        face_offsets: mesh.face_offsets.shared_vec().map(Into::into).unwrap_or_default(),
        materials: vec![0],
        complete: true,
        ..Geo::default()
    };
    super::gn_primitives::flat(&mut geo);
    geo.check()?;
    Ok(geo)
}

type SurfaceMesh = (Vec<[f32; 3]>, Vec<i32>, Vec<i32>);

/// Merge dual cells within aligned OpenVDB leaf subregions (2, 4, then 8 voxels).
/// Failed subdivision blocks prevent their parent from absorbing their vertices.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn adapt_surface(
    positions: Vec<[f32; 3]>, corner_verts: Vec<i32>, face_offsets: Vec<i32>,
    coords: &[[i32; 3]], grid: &FloatGrid, is_inside: &impl Fn(f32) -> bool, adaptivity: f32, budget: &mut usize,
) -> Result<SurfaceMesh> {
    let original = (positions, corner_verts, face_offsets);
    if adaptivity < 1e-6 || original.2.len() <= 8 {
        return Ok(original);
    }
    let (positions, corners, offsets) = &original;
    super::charge(budget, positions.len().saturating_mul(8).saturating_add(corners.len().saturating_mul(3)))?;
    let value = |[x, y, z]: [i32; 3]| grid.get_ijk(x, y, z);
    let inside = |p| is_inside(value(p));
    let gradients: Vec<_> = coords.iter().map(|&p| {
        let d: [f32; 3] = std::array::from_fn(|axis| {
            let (mut a, mut b) = (p, p);
            a[axis] += 1;
            b[axis] -= 1;
            value(a) - value(b)
        });
        Vec3::from_array(d).normalize_or_zero()
    }).collect();
    let mut blocked = std::collections::HashSet::new();
    let mut representative: Vec<_> = (0..positions.len()).collect();
    for dim in [2, 4, 8] {
        let mut blocks = HashMap::<[i32; 3], Vec<usize>>::new();
        for (i, coord) in coords.iter().enumerate() {
            blocks.entry(coord.map(|x| x & !(dim - 1))).or_default().push(i);
        }
        for (block, points) in blocks {
            let can_merge = !blocked.contains(&(dim, block))
                && mergeable_voxel_block(block, dim, &inside)
                && (adaptivity >= 1.0 || points.iter().enumerate().all(|(i, &a)| {
                    points[i + 1..].iter().all(|&b| 1.0 - gradients[a].dot(gradients[b]) <= adaptivity)
                }));
            if can_merge {
                let first = points[0];
                for i in points { representative[i] = first; }
            } else {
                blocked.insert((dim * 2, block.map(|x| x & !(dim * 2 - 1))));
            }
        }
    }

    let mut remap = vec![usize::MAX; positions.len()];
    let mut result_corners = Vec::with_capacity(corners.len());
    let mut result_offsets = Vec::with_capacity(offsets.len());
    let mut used = Vec::new();
    result_offsets.push(0);
    for quad in corners.chunks_exact(4) {
        let mut face = [0; 4];
        let mut count = 0;
        for &v in quad {
            let rep = representative[v as usize];
            if !face[..count].contains(&rep) {
                face[count] = rep;
                count += 1;
            }
        }
        if count < 3 { continue; }
        for &rep in &face[..count] {
            if remap[rep] == usize::MAX {
                remap[rep] = used.len();
                used.push(rep);
            }
            result_corners.push(i32::try_from(remap[rep])?);
        }
        result_offsets.push(i32::try_from(result_corners.len())?);
    }
    if result_offsets.len() == offsets.len() {
        return Ok(original);
    }
    let mut sums = vec![(glam::DVec3::ZERO, 0u32); used.len()];
    for (&rep, &pos) in representative.iter().zip(positions) {
        if let Some((sum, count)) = sums.get_mut(remap[rep]) {
            *sum += Vec3::from_array(pos).as_dvec3();
            *count += 1;
        }
    }
    let result_positions: Vec<_> = sums.into_iter().map(|(sum, count)| {
        (sum / f64::from(count)).as_vec3().to_array()
    }).collect();
    let original_volume = closed_surface_volume(positions, corners, offsets);
    let adapted_volume = closed_surface_volume(&result_positions, &result_corners, &result_offsets);
    if let (Some(original_volume), Some(adapted_volume)) = (original_volume, adapted_volume)
        && (adapted_volume - original_volume).abs() <= original_volume.abs() * 0.01
    {
        return Ok((result_positions, result_corners, result_offsets));
    }
    static WARN: std::sync::Once = std::sync::Once::new();
    WARN.call_once(|| eprintln!(
        "Geometry Nodes: ignored volume mesh adaptivity because voxel merging changed its winding, closedness or volume."
    ));
    Ok(original)
}

/// Check the corners, edge midpoints, face centers and center of a dyadic region.
fn mergeable_voxel_block(origin: [i32; 3], dim: i32, inside: &impl Fn([i32; 3]) -> bool) -> bool {
    let corner = |i: usize| std::array::from_fn(|axis| origin[axis] + if i & (1 << axis) == 0 { 0 } else { dim });
    let signs: [bool; 8] = std::array::from_fn(|i| inside(corner(i)));
    // Each sign must occupy at most one connected component along the block edges.
    for sign in [false, true] {
        let Some(first) = signs.iter().position(|&s| s == sign) else { continue; };
        let mut visited = 1u8 << first;
        loop {
            let previous = visited;
            for i in 0..8 {
                if visited & (1 << i) == 0 { continue; }
                for d in [1, 2, 4] {
                    if signs[i ^ d] == sign { visited |= 1 << (i ^ d); }
                }
            }
            if previous == visited { break; }
        }
        if signs.iter().enumerate().any(|(i, &s)| s == sign && visited & (1 << i) == 0) {
            return false;
        }
    }
    for x in 0..3 {
        for y in 0..3 {
            for z in 0..3 {
                let location = [x, y, z];
                if !location.contains(&1) { continue; }
                let s = inside(std::array::from_fn(|axis| origin[axis] + location[axis] * (dim / 2)));
                if !(0..8).any(|i| signs[i] == s && (0..3).all(|axis| {
                    location[axis] == 1 || location[axis] / 2 == ((i >> axis) & 1) as i32
                })) { return false; }
            }
        }
    }
    true
}

fn closed_surface_volume(positions: &[[f32; 3]], corners: &[i32], offsets: &[i32]) -> Option<f64> {
    if offsets.len() < 2 { return None; }
    let mut edges = HashMap::<[i32; 2], (u32, i32)>::new();
    let mut volume = 0.0;
    for face in offsets.windows(2).map(|w| &corners[w[0] as usize..w[1] as usize]) {
        let point = |i: i32| Vec3::from_array(positions[i as usize]).as_dvec3();
        let a = point(face[0]);
        for w in face[1..].windows(2) { volume += a.dot(point(w[0]).cross(point(w[1]))); }
        for (&a, &b) in face.iter().zip(face.iter().cycle().skip(1)) {
            let (uses, winding) = edges.entry([a.min(b), a.max(b)]).or_default();
            *uses += 1;
            *winding += if a < b { 1 } else { -1 };
        }
    }
    (volume.is_finite() && edges.values().all(|&(uses, winding)| uses == 2 && winding == 0))
        .then_some(volume / 6.0)
}

pub(in crate::blend_bridge::eval) fn build_edges_from_faces(
    corner_verts: &[i32],
    face_offsets: &[i32],
) -> (Vec<[i32; 2]>, Vec<i32>) {
    let mut edges = Vec::with_capacity(corner_verts.len() / 2 + 4);
    let mut corner_edges = vec![0i32; corner_verts.len()];
    let mut map: HashMap<u64, i32> = HashMap::with_capacity(corner_verts.len() / 2 + 4);
    for w in face_offsets.windows(2) {
        let start = w[0] as usize;
        let end = w[1] as usize;
        for c in start..end {
            let next = if c + 1 == end { start } else { c + 1 };
            let a = corner_verts[c];
            let b = corner_verts[next];
            let (lo, hi) = if a < b { (a, b) } else { (b, a) };
            let key = ((lo as u32 as u64) << 32) | (hi as u32 as u64);
            let e = *map.entry(key).or_insert_with(|| {
                let id = edges.len() as i32;
                edges.push([lo, hi]);
                id
            });
            corner_edges[c] = e;
        }
    }
    (edges, corner_edges)
}

/// `GeometryNodeVolumeToMesh`.
/// `res_mode`: 0 = Grid, 1 = Amount, 2 = Size.
pub(in crate::blend_bridge::eval) fn volume_to_mesh(
    vol: &VolumeGeo,
    res_mode: i32,
    voxel_size: f32,
    voxel_amount: f32,
    threshold: f32,
    adaptivity: f32,
    budget: &mut usize,
) -> Result<Geo> {
    if vol.grids.is_empty() {
        return Ok(Geo::default());
    }
    let mut parts = Vec::new();
    for (_, grid) in &vol.grids {
        if grid.is_empty() {
            continue;
        }
        let mesh = match res_mode {
            0 => grid_to_mesh(grid, threshold, adaptivity, budget)?,
            1 | 2 => {
                let target = if res_mode == 2 { voxel_size } else {
                    if voxel_amount <= 0.0 { continue; }
                    active_grid_extent(grid) / voxel_amount
                };
                if target <= 0.0 { continue; }
                let source = grid.transform.x_axis.truncate().length()
                    .max(grid.transform.y_axis.truncate().length())
                    .max(grid.transform.z_axis.truncate().length());
                let scale = target / source;
                ensure!(scale.is_finite() && scale > 0.0, "invalid volume resolution");
                if scale == 1.0 {
                    grid_to_mesh(grid, threshold, adaptivity, budget)?
                } else {
                    let resampled = resample_grid(grid, scale, budget)?;
                    grid_to_mesh(&resampled, threshold, adaptivity, budget)?
                }
            }
            _ => bail!("unsupported volume to mesh resolution mode"),
        };
        if !mesh.positions.is_empty() {
            parts.push(mesh);
        }
    }
    if parts.is_empty() {
        return Ok(Geo::default());
    }
    if parts.len() == 1 {
        return Ok(parts.pop().unwrap());
    }
    let refs: Vec<&Geo> = parts.iter().collect();
    Geo::join(&refs, budget)
}

