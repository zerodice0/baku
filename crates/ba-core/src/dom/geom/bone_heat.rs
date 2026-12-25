//! Automatic armature weights from Blender's bone heat equation.
use super::TriBvh;
use glam::{DVec3, Mat4, Vec3};
use std::collections::BTreeMap;
use crate::dom::{Handle, Key, NativeEngine, Result, ShimError, properties::parse_flat_matrix};

impl NativeEngine {
    fn parenting_world(&self, object: Handle) -> Result<Mat4> {
        parse_flat_matrix(&self.get_json(object, "matrix_world")?)
    }

    pub fn set_object_parent(&mut self, child: Handle, parent: Handle, keep_transform: bool) -> Result<()> {
        let inverse = self.parenting_world(parent)?.inverse();
        let world = keep_transform.then(|| self.parenting_world(child)).transpose()?;
        self.set_ptr(child, "parent", Some(parent))?;
        self.set_str(child, "parent_type", "OBJECT")?;
        self.set_str(child, "parent_bone", "")?;
        self.set_vec(child, "matrix_parent_inverse", &inverse.to_cols_array())?;
        if let Some(world) = world {
            self.set_vec(child, "matrix_world", &world.to_cols_array())?;
        }
        Ok(())
    }

    pub fn set_mesh_vertex_parent(&mut self, parent: Handle, children: &[Handle], indices: &[usize]) -> Result<()> {
        let world = self.parenting_world(parent)?;
        if !self.modifiers(parent)?.is_empty() {
            return Err(ShimError::unsupported("vertex parenting to a mesh with modifiers requires evaluated original-index mapping"));
        }
        let mut warnings = Vec::new();
        let mesh = self.object_polygon_mesh(parent, true, &mut warnings)?
            .ok_or_else(|| ShimError::missing("parent mesh geometry"))?;
        if let Some(warning) = warnings.first() { return Err(ShimError::unsupported(warning)); }
        let vertex = |i: usize| mesh.positions.get(i).copied().map(Vec3::from)
            .ok_or_else(|| ShimError::range("selected vertex index is outside the evaluated mesh"));
        let bind = match indices {
            &[i] => Mat4::from_translation(world.transform_point3(vertex(i)?)),
            &[i,j,k] => crate::blend_bridge::triangle_parent_matrix(world, [vertex(i)?,vertex(j)?,vertex(k)?]),
            _ => return Err(ShimError::value("Select either 1 or 3 vertices to parent to")),
        };
        let inverse = bind.inverse();
        if !inverse.is_finite() { return Err(ShimError::value("vertex parent matrix is singular")); }
        for &child in children {
            self.set_ptr(child, "parent", Some(parent))?;
        }
        self.edit(|e| {
            for &child in children {
                e.int(child.key, "partype", if indices.len() == 1 { 5 } else { 6 })?;
                for (&field, i) in ["par1", "par2", "par3"].iter().zip(indices) {
                    e.int(child.key, field, *i as i64)?;
                }
                e.floats(child.key, "parentinv", &inverse.to_cols_array())?;
            }
            Ok(())
        })
    }

    pub fn parent_mesh_armature(
        &mut self, child: Handle, parent: Handle, kind: &str, mirror: bool,
        keep_transform: bool, warnings: &mut Vec<String>,
    ) -> Result<()> {
        let child_world = if kind == "ARMATURE_AUTO" {
            if mirror {
                return Err(ShimError::unsupported("automatic armature weights with X Mirror"));
            }
            self.parenting_world(child)?
        } else {
            Mat4::IDENTITY
        };
        self.set_object_parent(child, parent, keep_transform)?;
        if !self.modifiers(child)?.into_iter().any(|modifier| {
            self.value(modifier).is_ok_and(|m| m.ty() == "ArmatureModifierData" && m.ptr("object") == parent.old())
        }) {
            let modifier = self.create_modifier(child, "ARMATURE", "Armature")?;
            self.set_ptr(modifier, "object", Some(parent))?;
        }
        if kind == "ARMATURE" {
            return Ok(());
        }
        let arm = self.value(parent)?.ptr("data");
        let deform: Vec<_> = self.document().armatures().find(|a| a.old == arm)
            .ok_or_else(|| ShimError::missing("armature"))?
            .bones.into_iter().filter(|bone| bone.flag & (1 << 12) == 0).collect();
        if deform.is_empty() {
            return Ok(());
        }
        if kind == "ARMATURE_NAME" {
            let names = self.mesh_vertex_group_names(child)?;
            for bone in deform {
                if !names.contains(&bone.name) {
                    self.vertex_group_new(child, &bone.name)?;
                }
            }
            return Ok(());
        }
        let arm_world = self.parenting_world(parent)?;
        let mut segments = Vec::new();
        let mut ranges = Vec::new();
        for bone in deform {
            let start = segments.len();
            if bone.segments > 1 {
                let pose = self.value(parent)?.follow("pose").and_then(|p| {
                    p.list("chanbase").find(|channel| channel.string("name") == bone.name)
                });
                let pose = pose.ok_or_else(|| ShimError::missing("B-Bone pose channel"))?;
                let channel = self.handle(Key::data(parent.old(), pose.old()))?;
                let joints = self.api_bbone_joints(channel, true)?;
                let bone_world = arm_world * Mat4::from_cols_array_2d(&bone.rest);
                segments.extend(joints.windows(2).map(|pair| {
                    (bone_world.transform_point3(pair[0].w_axis.truncate()),
                     bone_world.transform_point3(pair[1].w_axis.truncate()))
                }));
            } else {
                segments.push((
                    arm_world.transform_point3(bone.arm_head.into()),
                    arm_world.transform_point3(bone.arm_tail.into()),
                ));
            }
            ranges.push((bone.name, start..segments.len()));
        }
        let mesh = self.mesh_read(child)?;
        let points: Vec<_> = mesh.positions.iter().map(|&p| child_world.transform_point3(p.into())).collect();
        let triangles: Vec<_> = crate::dom::apimesh::api_mesh_triangles(&mesh)?.into_iter()
            .map(|(corners, _)| corners.map(|c| mesh.corner_verts[c] as u32)).collect();
        let heat = Heat::new(&points, &triangles, &segments);
        let mut groups = Vec::with_capacity(ranges.len());
        for (name, range) in ranges {
            if let Some(weights) = heat.solve_group(range) {
                let (indices, weights) = weights.into_iter().enumerate().filter_map(|(i, w)| {
                    (w > 0. || mesh.weights.get(i).is_some_and(|v| {
                        v.iter().any(|&(group, _)| mesh.vertex_groups.get(group as usize) == Some(&name))
                    })).then_some((i as i32, w))
                }).unzip();
                groups.push((name, indices, weights));
            } else {
                warnings.push(format!("Bone heat weighting could not solve vertex group '{name}'"));
                groups.push((name, Vec::new(), Vec::new()));
            }
        }
        self.vertex_groups_assign_batch(child, &groups)
    }
}

fn edge(a: u32, b: u32) -> [u32; 2] {
    [a.min(b), a.max(b)]
}

pub(crate) struct Heat {
    neighbors: Vec<Vec<(usize, f64)>>,
    diagonal: Vec<f64>,
    source_heat: Vec<f64>,
    sources: Vec<Vec<usize>>,
}

impl Heat {
    pub(crate) fn new(points: &[Vec3], triangles: &[[u32; 3]], bones: &[(Vec3, Vec3)]) -> Self {
        let count = points.len();
        let mut normals = vec![Vec3::ZERO; count];
        let mut areas = vec![0f32; count];
        let mut edges = BTreeMap::<_, (f64, u32)>::new();
        for &tri in triangles {
            let [a, b, c] = tri.map(|i| points[i as usize]);
            let cross = (b - a).cross(c - a);
            let double_area = cross.length();
            let opposite = |i| edge(tri[(i + 1) % 3], tri[(i + 2) % 3]);
            for i in 0..3 {
                edges.entry(opposite(i)).or_default().1 += 1;
            }
            if double_area == 0. {
                continue;
            }
            let normal = cross / double_area;
            let dots = [(b - a).dot(c - a), (c - b).dot(a - b), (a - c).dot(b - c)];
            let cot = dots.map(|dot| dot / double_area);
            let obtuse = dots.iter().position(|&dot| dot < 0.);
            let lengths = [b.distance_squared(c), c.distance_squared(a), a.distance_squared(b)];
            for i in 0..3 {
                let j = (i + 1) % 3;
                let k = (i + 2) % 3;
                let v = tri[i] as usize;
                normals[v] += normal;
                areas[v] += match obtuse {
                    Some(at) => double_area * if at == i { 0.5 } else { 0.25 },
                    None => (cot[j] * lengths[j] + cot[k] * lengths[k]) * 0.25,
                };
                edges.entry(opposite(i)).or_default().0 += f64::from(cot[i]);
            }
        }
        let bvh = TriBvh::build(&points.iter().map(|p| p.as_dvec3().to_array()).collect::<Vec<_>>(), triangles);
        let mut source_heat = vec![0.; count];
        let mut diagonal = vec![0.; count];
        let mut sources = vec![Vec::new(); bones.len()];
        let mut candidates = Vec::with_capacity(bones.len());
        for (i, (&point, normal)) in points.iter().zip(normals).enumerate() {
            let normal = normal.normalize_or_zero();
            let mut distance = 1e10f32;
            candidates.clear();
            for &(root, tip) in bones {
                let axis = tip - root;
                let length2 = axis.length_squared();
                let t = if length2 > 0. { ((point - root).dot(axis) / length2).clamp(0., 1.) } else { 0. };
                let delta = point - (root + t * axis);
                let dist = delta.length() / (0.5 * (delta.normalize_or_zero().dot(normal) + 1.001));
                distance = distance.min(dist);
                candidates.push((dist, delta));
            }
            let mut nearest = 0;
            for (bone, &(dist, delta)) in candidates.iter().enumerate() {
                if dist > distance * 1.0001 {
                    continue;
                }
                let travel = -delta;
                let origin = (point + travel * 1e-5).as_dvec3().to_array();
                let dir = travel.normalize_or_zero().as_dvec3();
                let limit = f64::from(travel.length() * (1. - 2e-5));
                if limit > 0. && bvh.raycast_all(origin, dir.to_array(), limit).iter()
                    .any(|hit| hit.t < limit && DVec3::from(hit.normal).dot(dir) < -1e-5)
                {
                    continue;
                }
                sources[bone].push(i);
                nearest += 1;
            }
            if nearest > 0 {
                // Multiply Blender's rows by twice the mixed area to make the
                // Laplacian symmetric without changing its solution.
                let area_scale = if areas[i] > 0. { 2. * areas[i] } else { 1. };
                let dist = distance.max(1e-4);
                source_heat[i] = f64::from(area_scale / (dist * dist));
                diagonal[i] = source_heat[i] * f64::from(nearest);
            }
        }
        let mut neighbors = vec![Vec::new(); count];
        for ([a, b], (sum, faces)) in edges {
            let weight = sum / f64::from(faces);
            if weight == 0. {
                continue;
            }
            let (a, b) = (a as usize, b as usize);
            diagonal[a] += weight;
            diagonal[b] += weight;
            neighbors[a].push((b, weight));
            neighbors[b].push((a, weight));
        }
        Self { neighbors, diagonal, source_heat, sources }
    }

    /// Solve with Jacobi-preconditioned conjugate gradients; retain only the
    /// sparse mesh adjacency and a handful of vertex-sized work vectors.
    pub(crate) fn solve_group(&self, bones: std::ops::Range<usize>) -> Option<Vec<f32>> {
        let n = self.diagonal.len();
        let mut weights = vec![0.; n];
        let mut x = vec![0.; n];
        let mut residual = vec![0.; n];
        let mut direction = vec![0.; n];
        let mut product = vec![0.; n];
        let reciprocal: Vec<_> = self.diagonal.iter().map(|&d| if d > 0. { d.recip() } else { 0. }).collect();
        for bone in bones {
            x.fill(0.);
            residual.fill(0.);
            for &i in &self.sources[bone] {
                residual[i] = self.source_heat[i];
            }
            for i in 0..n {
                direction[i] = residual[i] * reciprocal[i];
            }
            let mut dot = residual.iter().zip(&direction).map(|(a,b)| a*b).sum::<f64>();
            let tolerance = dot * 1e-24;
            for _ in 0..n.saturating_mul(2).min(20_000) {
                if dot <= tolerance {
                    break;
                }
                for i in 0..n {
                    product[i] = self.diagonal[i] * direction[i] - self.neighbors[i].iter()
                        .map(|&(j, weight)| weight * direction[j]).sum::<f64>();
                }
                let denom = direction.iter().zip(&product).map(|(a,b)| a*b).sum::<f64>();
                if denom <= 0. || !denom.is_finite() {
                    return None;
                }
                let alpha = dot / denom;
                let mut next = 0.;
                for i in 0..n {
                    x[i] += alpha * direction[i];
                    residual[i] -= alpha * product[i];
                    next += residual[i] * residual[i] * reciprocal[i];
                }
                let beta = next / dot;
                for i in 0..n {
                    direction[i] = residual[i] * reciprocal[i] + beta * direction[i];
                }
                dot = next;
            }
            if !dot.is_finite() || dot > tolerance {
                return None;
            }
            for (sum, value) in weights.iter_mut().zip(&x) {
                *sum += value.max(0.);
            }
        }
        Some(weights.into_iter().map(|w| match w as f32 {
            w if w < 0.025 => 0.,
            w if w < 0.05 => (w - 0.025) * 2.,
            w => w.min(1.),
        }).collect())
    }
}
