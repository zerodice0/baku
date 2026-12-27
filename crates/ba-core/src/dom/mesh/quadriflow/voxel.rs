//! `voxel_remesh_exec`: the OpenVDB voxel surface, projected back onto the
//! source, with the source attributes resampled onto it.

use super::super::remesh_attributes::{Projection, triangles};
use super::{EdgeOrder, GeometrySharing, Handle, NativeEngine, Result, inspect_attrs, organized, require_modern_mesh, surface};
use crate::dom::ShimError;
use crate::dom::geom::bvh::TriBvh;
use glam::{Vec3, Vec4, Vec4Swizzles};

/// `ME_REMESH_REPROJECT_ATTRIBUTES`, `ME_REMESH_FIX_POLES`, `ME_REMESH_REPROJECT_VOLUME`.
const REPROJECT_ATTRIBUTES: i64 = 1 << 8;
const FIX_POLES: i64 = 1 << 13;
const REPROJECT_VOLUME: i64 = 1 << 14;

// Blender's checked float inverse uses 2×2 blocks. The rounding residual
// of inverse(world) * world can determine which side of a partition a face occupies.
fn inverse(matrix: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let block = |i: usize, j: usize| Vec4::new(matrix[i][j], matrix[i][j + 1], matrix[i + 1][j], matrix[i + 1][j + 1]);
    let (a, b, c, d) = (block(0, 0), block(0, 2), block(2, 0), block(2, 2));
    let det = |m: Vec4| m.x * m.w - m.y * m.z;
    let adj_mul = |a: Vec4, b: Vec4| a.wwxx() * b - a.yyzz() * b.zwxy();
    let mul = |a: Vec4, b: Vec4| a.xxzz() * b.xyxy() + a.yyww() * b.zwzw();
    let mul_adj = |a: Vec4, b: Vec4| a * b.wxwx() - a.yxwz() * b.zyzy();
    let (ab, dc) = (adj_mul(a, b), adj_mul(d, c));
    let t = dc.xzyw() * ab;
    let determinant = (det(a) * det(d) + det(b) * det(c)) - ((t.x + t.z) + (t.y + t.w));
    if determinant == 0.0 { return [[0.; 4]; 4]; }
    let r = Vec4::new(1., -1., -1., 1.) * determinant.recip();
    let ia = (a * det(d) - mul(b, dc)) * r;
    let ib = (c * det(b) - mul_adj(d, ab)) * r;
    let ic = (b * det(c) - mul_adj(a, dc)) * r;
    let id = (d * det(a) - mul(c, ab)) * r;
    [[ia.w, ia.y, ib.w, ib.y], [ia.z, ia.x, ib.z, ib.x],
     [ic.w, ic.y, id.w, id.y], [ic.z, ic.x, id.z, id.x]]
}

fn self_space(world: [f32; 16]) -> ([[f32; 4]; 4], [[f32; 4]; 4]) {
    let world = std::array::from_fn(|i| std::array::from_fn(|j| world[4*i + j]));
    let inv_world = inverse(world);
    let to_target = std::array::from_fn(|i| std::array::from_fn(|j| {
        (world[i][0] * inv_world[0][j] + world[i][1] * inv_world[1][j])
            + (world[i][2] * inv_world[2][j] + world[i][3] * inv_world[3][j])
    }));
    (to_target, inverse(to_target))
}

fn transform_vector(m: &[[f32; 4]; 4], p: Vec3) -> Vec3 {
    Vec3::from_array(std::array::from_fn(|j| p.x * m[0][j] + p.y * m[1][j] + p.z * m[2][j]))
}

fn transform_point(m: &[[f32; 4]; 4], p: Vec3) -> Vec3 {
    transform_vector(m, p) + Vec4::from_array(m[3]).truncate()
}

/// Watertight triangle intersection in the float space of the shrinkwrap ray.
fn project_ray(source: &TriBvh, point: Vec3, dir: Vec3, bound: f32, slack: f64) -> Option<f32> {
    let axis = dir.abs();
    let z = if axis.x > axis.y && axis.x > axis.z { 0 } else if axis.y > axis.z { 1 } else { 2 };
    let (mut x, mut y) = ((z + 1) % 3, (z + 2) % 3);
    if dir[z] < 0. { std::mem::swap(&mut x, &mut y); }
    let sz = dir[z].recip();
    let (sx, sy) = (dir[x] * sz, dir[y] * sz);
    source.raycast_with(point.to_array().map(f64::from), dir.to_array().map(f64::from), f64::from(bound),
        slack,
        |tri| {
            let [[ax, ay, az], [bx, by, bz], [cx, cy, cz]] = tri.map(|v| {
                let a = Vec3::from_array(v.map(|v| v as f32)) - point;
                [a[x] - sx * a[z], a[y] - sy * a[z], a[z]]
            });
            let (u, v, w) = (cx * by - cy * bx, ax * cy - ay * cx, bx * ay - by * ax);
            if (u < 0. || v < 0. || w < 0.) && (u > 0. || v > 0. || w > 0.) { return None; }
            let det = u + v + w;
            if det == 0.0 || !det.is_finite() { return None; }
            let t = (u * az + v * bz + w * cz) * sz * det.recip();
            (t >= 0.).then_some(f64::from(t))
        }, |_| true).map(|hit| hit.t as f32)
}

/// `BKE_shrinkwrap_remesh_target_project`: move each vertex to the nearest hit
/// of its normal, either way, within five voxels of where it started.
fn project(points: &mut [[f32; 3]], quads: &[[usize; 4]], source: &TriBvh, limit: f32, world: [f32; 16]) -> Result<()> {
    let corners: Vec<i32> = quads.iter().flatten().map(|&v| v as i32).collect();
    let offsets: Vec<i32> = (0..=quads.len()).map(|f| (4 * f) as i32).collect();
    let normals = ba_blend::mesh::vertex_normals(points, &corners, &offsets, None)?;
    let (to_target, from_target) = self_space(world);
    let limit_squared = limit * limit;
    for (point, normal) in points.iter_mut().zip(normals) {
        let local = Vec3::from_array(*point);
        let origin = transform_point(&to_target, local);
        let dir = transform_vector(&to_target, Vec3::from_array(normal)).normalize_or_zero();
        if dir == Vec3::ZERO { continue; }
        // Expand the double-precision traversal boxes by the rounding
        // tolerance of the float triangle test.
        let slack = f64::from(f32::EPSILON * 4.0 * (origin.abs().max_element() + limit));
        let forward = project_ray(source, origin, dir, f32::MAX / 2., slack);
        let back_bound = forward.unwrap_or(f32::MAX / 2.);
        let back = project_ray(source, origin, -dir, back_bound, slack).filter(|&t| t < back_bound);
        if let Some(hit) = back.map(|t| origin + (-dir * t)).or_else(|| forward.map(|t| origin + dir * t)) {
            let point_local = transform_point(&from_target, hit);
            if point_local.distance_squared(local) <= limit_squared {
                *point = point_local.to_array();
            }
        }
    }
    Ok(())
}

impl NativeEngine {
    /// Voxel remesh `object`'s mesh with the data-block's remesh settings.
    /// `false` where Blender cancels: a mesh without faces.
    pub fn mesh_voxel_remesh(&mut self, object: Handle) -> Result<bool> {
        let mesh = self.mesh_target_write(object)?;
        let owner = self.value(mesh)?;
        let size = owner.float("remesh_voxel_size");
        let adaptivity = owner.float("remesh_voxel_adaptivity");
        let flags = owner.int("flag");
        if size <= 0.0 {
            return Err(ShimError::value("Voxel remesher cannot run with a voxel size of 0.0"));
        }
        if adaptivity > 0.0 {
            return Err(ShimError::unsupported("voxel remesh with adaptivity above zero"));
        }
        if flags & FIX_POLES != 0 {
            return Err(ShimError::unsupported("voxel remesh with Fix Poles"));
        }
        let src = self.mesh_read_columns(mesh)?;
        if src.face_offsets.len() < 2 { return Ok(false); }
        let tess = triangles(&src.positions, &src.corner_verts, &src.face_offsets, true);
        let tris: Vec<[u32; 3]> = tess.corners.iter().map(|t| t.map(|c| src.corner_verts[c as usize] as u32)).collect();
        let reproject_volume = flags & REPROJECT_VOLUME != 0;
        let mut budget = usize::MAX;
        let mut trace = super::trace::Trace::start("BAKU_TRACE_VOXEL");
        let contour = if reproject_volume {
            ba_remesh_gpu::voxel_offset_mesh(&src.positions, &tris, size, size * 0.3, &mut budget)
        } else {
            ba_remesh_gpu::contour_mesh(&src.positions, &tris, ba_remesh_gpu::ContourMode::Voxel(size), None, &mut budget)
        }.map_err(|error| ShimError::value(format!("Voxel remesher failed to create mesh: {error:#}")))?;
        if contour.quads.is_empty() {
            return Err(ShimError::value("Voxel remesher failed to create mesh"));
        }
        let mut points = contour.positions;
        let quads: Vec<[usize; 4]> = contour.quads.iter().map(|q| q.map(|v| v as usize)).collect();
        if let Some(t) = trace.as_mut() { let _ = t.voxel("contour", &points, &quads); }
        let tree = if reproject_volume {
            let xyz: Vec<[f64; 3]> = src.positions.iter().map(|p| p.map(f64::from)).collect();
            let tree = TriBvh::build(&xyz, &tris);
            project(&mut points, &quads, &tree, size * 5.0, self.object_world_matrix(object)?)?;
            Some(tree)
        } else {
            None
        };
        if let Some(t) = trace.as_mut() { let _ = t.voxel("projected", &points, &quads); }
        let mut geometry = surface::polygon_geometry(points, quads)?;
        let preserve = flags & REPROJECT_ATTRIBUTES != 0;
        let mut attrs = Vec::new();
        let mut weights = Vec::new();
        let owner = self.value(mesh)?;
        if preserve {
            let schema = require_modern_mesh(self.document(), owner)?;
            let inspect = inspect_attrs(owner, &schema)?;
            let active = src.uv_map(&inspect.uv.active_name).map(|uv| uv.values.as_ref()).unwrap_or(src.uvs.as_ref());
            let has_uv = !active.is_empty();
            let has_material = inspect.attrs.iter().any(|a| a.name == "material_index");
            let has_sharp_face = inspect.attrs.iter().any(|a| a.name == "sharp_face");
            let has_sharp_edge = inspect.attrs.iter().any(|a| a.name == "sharp_edge");
            let mut domains = [false; 4];
            for a in &inspect.attrs {
                if a.known && !a.is_core() && !a.is_single {
                    if let Some(domain) = domains.get_mut(a.domain as usize) { *domain = true; }
                }
            }
            let sample = [domains[0] || domains[3] || has_uv || !src.weights.is_empty(),
                domains[1] || has_sharp_edge, domains[2] || has_material || has_sharp_face];
            let mut projection = if let Some(tree) = &tree {
                Projection::with_tree(&src, &tess, &geometry, sample, &tris, tree)?
            } else {
                Projection::new(&src, &tess, &geometry, sample[0], sample[1], sample[2])?
            };
            if has_material {
                geometry.material_indices = projection.faces.iter().map(|&f| src.material_indices.get(f).copied().unwrap_or(0)).collect();
            }
            let (point, face) = surface::organize(&mut geometry);
            weights = organized(projection.weights(&src), &point);
            projection.reorder(&point, &face);
            if has_uv { geometry.uvs = projection.uv(active, &geometry); }
            if has_sharp_face {
                geometry.sharp_face = projection.faces.iter().map(|&f| src.sharp_face.get(f).copied().unwrap_or(false)).collect();
            }
            if has_sharp_edge {
                geometry.sharp_edge = projection.edge.iter().map(|&edge| src.sharp_edge.get(edge).copied().unwrap_or(false)).collect();
            }
            let active_name = if inspect.uv.active_name.is_empty() { "UVMap" } else { inspect.uv.active_name.as_str() };
            for a in &inspect.attrs {
                if !a.known || a.is_core() || matches!(a.name.as_str(), "material_index" | "sharp_face" | "sharp_edge")
                    || has_uv && a.domain == 3 && a.name == active_name { continue; }
                if let Some(data) = owner.local_payload(a.values_ptr)
                    && let Some(attr) = projection.attr(a, data, schema.header, &geometry)
                {
                    attrs.push(attr);
                }
            }
        } else {
            surface::organize(&mut geometry);
            if src.sharp_face.first() == Some(&true) {
                geometry.sharp_face = vec![true; geometry.face_offsets.len() - 1];
            }
        }
        let keep_keys = owner.ptr("key") != 0 && src.positions.len() == geometry.positions.len();
        self.transaction(|engine| {
            if !keep_keys { engine.mesh_detach_shape_keys(mesh)?; }
            if !preserve { engine.mesh_clear_vertex_groups(mesh)?; }
            let plan = engine.build_replace_plan(mesh, &geometry, true, attrs, preserve || keep_keys,
                GeometrySharing::Remesh { preserve_attributes: preserve }, EdgeOrder::FaceLoops)?;
            engine.apply_plan(plan)?;
            if preserve && (!weights.is_empty() || !src.vertex_groups.is_empty()) {
                if weights.is_empty() { weights.resize_with(geometry.positions.len(), Vec::new); }
                engine.replace_mesh_weights(mesh, &weights)?;
            }
            if !preserve {
                engine.edit(|edit| {
                    for name in ["active_color_attribute", "default_color_attribute"] {
                        if edit.value(mesh.key)?.field(name).is_some() { edit.ptr(mesh.key, name, 0)?; }
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })?;
        Ok(true)
    }
}
