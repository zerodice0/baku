//! `MOD_volume_to_mesh.cc`.

use super::{NodesContext, stack_geometry, world};
use crate::blend_bridge::eval::{
    mesh_nodes::Geo, modifier_visible, nodes_mesh::gn_volume, target_mesh,
};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{AttributeLayer, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use ba_manta::cache::vdb::{DecodedGrid, DenseGrid};
use glam::{DMat4, DVec3, IVec3, Mat4};
use std::rc::Rc;

const OB_VOLUME: i64 = 29;
const MODE_VOXEL_AMOUNT: i64 = 1;
const MODE_VOXEL_SIZE: i64 = 2;

pub(super) fn apply(
    file: &Blend<'_>,
    object: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    nodes: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing volume to mesh settings")?;
    let empty = || Mesh {
        old: mesh.old,
        name: mesh.name.clone(),
        ..Default::default()
    };
    let target = raw.ptr("object");
    if file.get(target).is_none_or(|v| v.int("type") != OB_VOLUME) {
        return Ok(empty());
    }
    let mode = raw.int("resolution_mode");
    let voxel_size = raw.float("voxel_size");
    let voxel_amount = raw.int("voxel_amount");
    if (mode == MODE_VOXEL_SIZE && voxel_size == 0.0) || (mode == MODE_VOXEL_AMOUNT && voxel_amount == 0)
    {
        return Ok(empty());
    }
    let Some(grid) = object_grid(file, target, &raw.string("grid_name"), nodes, budget)? else {
        return Ok(empty());
    };
    let into = world(file, nodes, object.old)?.inverse() * world(file, nodes, target)?;
    let settings = SurfaceSettings {
        mode, voxel_size, voxel_amount: voxel_amount as f32,
        iso: raw.float("threshold"), adaptivity: raw.float("adaptivity"),
    };
    let mut result = match grid {
        ObjectGrid::Archive(grid) => archive_mesh(grid, into, &settings, budget)?,
        ObjectGrid::Generated(grid) => {
            let mut grid = Rc::unwrap_or_clone(grid);
            grid.transform = into * grid.transform;
            let grids = gn_volume::VolumeGeo::single("density", grid);
            gn_volume::volume_to_mesh(
                &grids, mode as i32, voxel_size, voxel_amount as f32,
                settings.iso, settings.adaptivity, budget,
            )?.to_mesh(&[], &[])?
        }
    };
    result.old = mesh.old;
    result.name = mesh.name.clone();
    if raw.int("flag") & 1 != 0 {
        result.sharp_face.clear();
    } else {
        let faces = result.face_count();
        if faces == 0 {
            result.set_layer(AttributeLayer::from_bools("sharp_face", MeshDomain::Face, &[]));
        } else {
            result.sharp_face.resize(faces, true);
            result.sharp_face.fill(true);
        }
    }
    stack_geometry::calc_edges(&mut result)?;
    Ok(result)
}

enum ObjectGrid {
    Archive(DecodedGrid),
    Generated(Rc<gn_volume::FloatGrid>),
}

struct SurfaceSettings {
    mode: i64,
    voxel_size: f32,
    voxel_amount: f32,
    iso: f32,
    adaptivity: f32,
}

#[derive(Clone, Copy)]
enum ScalarGrid { Float, Int, Bool }

impl ScalarGrid {
    fn cast(self, value: f64) -> f64 {
        match self {
            Self::Float => f64::from(value as f32),
            Self::Int => f64::from(value as i32),
            Self::Bool => f64::from(u8::from(value != 0.0)),
        }
    }
}

pub(in crate::blend_bridge::eval) fn archive_geometry(
    bytes: &[u8], imported: bool, mode: i32, voxel_size: f32, voxel_amount: f32, iso: f32, adaptivity: f32,
    budget: &mut usize,
) -> Result<Geo> {
    let settings = SurfaceSettings { mode: i64::from(mode), voxel_size, voxel_amount, iso, adaptivity };
    let mut mesh = Mesh { face_offsets: vec![0].into(), ..Mesh::default() };
    for (label, tree) in ba_manta::cache::vdb::scalar_grid_labels(bytes, imported)? {
        let Some(grid) = ba_manta::cache::vdb::read_typed_grid(bytes, label, tree, *budget)? else { continue; };
        let part = archive_mesh(grid, Mat4::IDENTITY, &settings, budget)?;
        let vertex_start = i32::try_from(mesh.positions.len())?;
        let corner_start = i32::try_from(mesh.corner_verts.len())?;
        i32::try_from(mesh.positions.len() + part.positions.len())?;
        i32::try_from(mesh.corner_verts.len() + part.corner_verts.len())?;
        mesh.positions.extend(part.positions);
        mesh.corner_verts.extend(part.corner_verts.into_iter().map(|v| v + vertex_start));
        mesh.face_offsets.extend(part.face_offsets.into_iter().skip(1).map(|c| c + corner_start));
    }
    stack_geometry::calc_edges(&mut mesh)?;
    let faces = mesh.face_count();
    let mut result = Geo {
        positions: mesh.positions.into_vec(), edges: mesh.edges.shared_vec().map(Into::into).unwrap_or_default(), corner_verts: mesh.corner_verts.shared_vec().map(Into::into).unwrap_or_default(),
        corner_edges: mesh.corner_edges.shared_vec().map(Into::into).unwrap_or_default(), face_offsets: mesh.face_offsets.shared_vec().map(Into::into).unwrap_or_default(), ..Geo::default()
    };
    if faces != 0 {
        use crate::blend_bridge::eval::mesh_nodes::{Data, Domain, Storage};
        result.materials.push(0);
        result.set_attr("sharp_face", Domain::Face, Data::Bool(vec![true; faces]), Storage::Array);
    }
    Ok(result)
}

fn archive_mesh(grid: DecodedGrid, into: Mat4, settings: &SurfaceSettings, budget: &mut usize) -> Result<Mesh> {
    match grid {
        DecodedGrid::Float(grid) => scalar_mesh(grid, into, settings, ScalarGrid::Float, f64::from, budget),
        DecodedGrid::Int(grid) => scalar_mesh(grid, into, settings, ScalarGrid::Int, f64::from, budget),
        DecodedGrid::Bool(grid) | DecodedGrid::Mask(grid) => {
            scalar_mesh(grid, into, settings, ScalarGrid::Bool, |v| f64::from(u8::from(v)), budget)
        }
        DecodedGrid::Vector(_) => Ok(Mesh::default()),
    }
}

fn scalar_mesh<T: Copy>(
    grid: DenseGrid<T>, into: Mat4, settings: &SurfaceSettings, kind: ScalarGrid,
    numeric: impl Fn(T) -> f64, budget: &mut usize,
) -> Result<Mesh> {
    if grid.values.is_empty() || !settings.iso.is_finite() {
        return Ok(Mesh::default());
    }
    super::super::charge(budget, grid.values.len())?;
    let mut transform = DMat4::from_cols_array(&into.to_cols_array().map(f64::from))
        * DMat4::from_cols_array(&grid.transform);
    let origin = IVec3::from_array(grid.origin);
    let [nx, ny, nz] = grid.dims;
    let extent = IVec3::new(i32::try_from(nx)?, i32::try_from(ny)?, i32::try_from(nz)?);
    let sample = |p: IVec3| {
        let local = std::array::from_fn::<_, 3, _>(|a| i64::from(p[a]) - i64::from(origin[a]));
        if local.iter().zip(grid.dims).any(|(&i, n)| i < 0 || i as usize >= n) {
            numeric(grid.background)
        } else {
            let [x, y, z] = local.map(|v| v as usize);
            numeric(grid.values[(z * ny + y) * nx + x])
        }
    };
    let is_bool = matches!(kind, ScalarGrid::Bool);
    // OpenVDB evaluates signs in the grid's value type, but computes edge
    // crossings using the original floating-point isovalue.
    let iso = f64::from(settings.iso);
    let typed_iso = kind.cast(iso);
    let signed = |value| if is_bool {
        (iso - value, value != 0.0)
    } else {
        (value - iso, value < typed_iso)
    };
    let mut minimum = origin;
    let mut dims = extent;
    let mut factor = 1.0;
    if settings.mode == MODE_VOXEL_SIZE || settings.mode == MODE_VOXEL_AMOUNT {
        let desired = if settings.mode == MODE_VOXEL_SIZE {
            f64::from(settings.voxel_size)
        } else {
            let world_extent = transform.x_axis.truncate().abs() * f64::from(extent.x - 1)
                + transform.y_axis.truncate().abs() * f64::from(extent.y - 1)
                + transform.z_axis.truncate().abs() * f64::from(extent.z - 1);
            world_extent.max_element() / f64::from(settings.voxel_amount)
        };
        if !(desired.is_finite() && desired > 0.0) { return Ok(Mesh::default()); }
        let current = [transform.x_axis, transform.y_axis, transform.z_axis].into_iter()
            .map(|axis| axis.truncate().length() as f32).fold(0.0, f32::max);
        factor = f64::from(current / desired as f32);
        let lo = ((origin.as_dvec3() - 1.0) * factor).floor();
        let hi = ((origin.as_dvec3() + extent.as_dvec3()) * factor).ceil();
        ensure!(factor.is_finite() && factor > 0.0 && lo.min_element() > f64::from(i32::MIN + 16)
            && hi.max_element() < f64::from(i32::MAX - 16) && (hi - lo).max_element() < f64::from(i32::MAX - 3),
            "volume grid extent out of range");
        minimum = lo.as_ivec3();
        dims = (hi - lo).as_ivec3() + IVec3::ONE;
        transform *= DMat4::from_scale(DVec3::splat(factor.recip()));
    }
    let sampled = |coord: IVec3| {
        if factor == 1.0 { return signed(sample(coord)); }
        let p = coord.as_dvec3() / factor;
        let base = p.floor().as_ivec3();
        let f = p - base.as_dvec3();
        let mix = |a, b, t| kind.cast(a + kind.cast((b - a) * t));
        let plane = |x, y| {
            let a = base + IVec3::new(x, y, 0);
            mix(sample(a), sample(a + IVec3::Z), f.z)
        };
        let a = mix(plane(0, 0), plane(0, 1), f.y);
        let b = mix(plane(1, 0), plane(1, 1), f.y);
        signed(mix(a, b, f.x))
    };
    let contour = ba_remesh_gpu::volume_surface(
        minimum, dims, sampled, |p| transform.transform_point3(p).as_vec3().to_array(),
        !is_bool && !grid.level_set, settings.adaptivity, budget,
    )?;
    let tri_corners = 3 * contour.triangles.len();
    let mut corners = Vec::with_capacity(tri_corners + 4 * contour.quads.len());
    let offsets = (0..=contour.triangles.len()).map(|i| (3 * i) as i32)
        .chain((1..=contour.quads.len()).map(|i| (tri_corners + 4 * i) as i32))
        .collect();
    corners.extend(contour.triangles.into_iter().flatten());
    corners.extend(contour.quads.into_iter().flatten());
    Ok(Mesh { positions: contour.positions.into(), corner_verts: corners.into(), face_offsets: offsets, ..Mesh::default() })
}

/// The grid `name` of the Volume object `target`, in that object's space.
fn object_grid(
    file: &Blend<'_>,
    target: u64,
    name: &str,
    nodes: &NodesContext<'_>,
    budget: &mut usize,
) -> Result<Option<ObjectGrid>> {
    let value = file.get(target).context("missing Volume object")?;
    let volume = value.follow("data").context("missing Volume data")?;
    let mut grid = if volume.ptr("packedfile") != 0 || !volume.string("filepath").is_empty() {
        use crate::blend_bridge::{eval::nodes_mesh::{saved_frame, simzone}, surface::volume_file_bytes};
        let packed = volume.ptr("packedfile") != 0;
        let allowed = simzone::external_reads_allowed();
        ensure!(packed || allowed, "external OpenVDB access is disabled in file scripts");
        ensure!(packed || nodes.simzone_dir.is_some(), "external OpenVDB requires a saved scene directory");
        let frame = saved_frame(file)?.floor() as i32;
        if let Some(bytes) = nodes.simzone_dir.filter(|_| allowed)
            .and_then(|path| volume_file_bytes(path, volume, frame, simzone::volume_limit(*budget)))
        {
            super::super::charge(budget, bytes.len().div_ceil(12))?;
            ba_manta::cache::vdb::named_grid(&bytes, name, *budget)?.map(ObjectGrid::Archive)
        } else {
            None
        }
    } else {
        None
    };
    let outside;
    let object = match nodes.objects.iter().find(|o| o.old == target) {
        Some(object) => object,
        None => {
            outside = file.object(target).context("missing Volume object")?;
            &outside
        }
    };
    for modifier in object
        .modifiers
        .iter()
        .filter(|m| modifier_visible(file, m))
    {
        ensure!(
            modifier.kind == "MESH_TO_VOLUME",
            "cannot evaluate modifier '{}' of Volume object '{}'",
            modifier.name,
            object.name
        );
        let raw = file.get(modifier.old).context("missing mesh to volume settings")?;
        let source = raw.ptr("object");
        let mode = raw.int("resolution_mode");
        let voxel_size = raw.float("voxel_size");
        let voxel_amount = raw.int("voxel_amount");
        if source == 0
            || grid.is_some()
            || name != "density"
            || (mode == 0 && voxel_amount < 1)
            || (mode == 1 && voxel_size < 1e-5)
        {
            continue;
        }
        let mesh = target_mesh(file, source, budget, nodes)?;
        if mesh.positions.is_empty() {
            continue;
        }
        let into = world(file, nodes, target)?.inverse() * world(file, nodes, source)?;
        let geo = Rc::new(Geo {
            positions: mesh
                .positions
                .iter()
                .map(|&p| into.transform_point3(p.into()).to_array())
                .collect(),
            corner_verts: mesh.corner_verts.shared_vec().map(Into::into).unwrap_or_default(),
            face_offsets: mesh.face_offsets.shared_vec().map(Into::into).unwrap_or_default(),
            ..Geo::default()
        });
        let volume = gn_volume::mesh_to_volume(
            &geo,
            raw.float("density"),
            mode as i32,
            voxel_size,
            voxel_amount as f32,
            raw.float("interior_band_width"),
            budget,
        )?;
        grid = volume.get("density").map(ObjectGrid::Generated);
    }
    Ok(grid)
}
