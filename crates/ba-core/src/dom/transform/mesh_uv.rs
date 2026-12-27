use crate::blend_bridge::interp_weights_poly;
use crate::dom::{Handle, NativeEngine, Result};
use glam::{Vec2, Vec3};
use std::collections::HashMap;

struct Corner {
    index: usize,
    vertex: usize,
    weights: Vec<f32>,
    inside: bool,
}

impl NativeEngine {
    pub fn correct_transform_uvs(&mut self, mesh: Handle, original: &[[f32; 3]], updates: &[(usize, [f32; 3])], keep_connected: bool) -> Result<()> {
        if updates.is_empty() { return Ok(()); }
        let data = self.mesh_read(mesh)?;
        if data.uv_maps.is_empty() { return Ok(()); }
        let moved: HashMap<_, _> = updates.iter().map(|&(v, p)| (v, Vec3::from_array(p))).collect();
        let mut corners = Vec::new();
        let mut polygon = Vec::new();
        for range in data.face_offsets.windows(2) {
            let start = range[0] as usize;
            let end = range[1] as usize;
            let vertices = &data.corner_verts[start..end];
            if vertices.len() < 3 || !vertices.iter().any(|&v| moved.contains_key(&(v as usize))) { continue; }
            let p = |i: usize| Vec3::from_array(original[vertices[i] as usize]);
            let origin = p(0);
            let normal = (1..vertices.len()-1).fold(Vec3::ZERO, |n, i| n + (p(i) - origin).cross(p(i + 1) - origin));
            if normal.length_squared() == 0. { continue; }
            let axis = normal.normalize().any_orthonormal_vector();
            let across = normal.normalize().cross(axis);
            let project = |p: Vec3| [p.dot(axis), p.dot(across)];
            polygon.clear();
            polygon.extend((0..vertices.len()).map(|i| project(p(i))));
            for (i, &v) in vertices.iter().enumerate() {
                let vertex = v as usize;
                let Some(&position) = moved.get(&vertex) else { continue; };
                let projected = project(position);
                let center = Vec2::from_array(polygon[i]);
                let previous = Vec2::from_array(polygon[(i + vertices.len() - 1) % vertices.len()]) - center;
                let next = Vec2::from_array(polygon[(i + 1) % vertices.len()]) - center;
                let direction = Vec2::from_array(projected) - center;
                let a = next.perp_dot(direction) >= -1e-8;
                let b = direction.perp_dot(previous) >= -1e-8;
                let inside = if next.perp_dot(previous) >= 0. { a && b } else { a || b };
                corners.push((start, Corner { index: start + i, vertex, weights: interp_weights_poly(&polygon, projected), inside }));
            }
        }
        if corners.is_empty() { return Ok(()); }
        for layer in &data.uv_maps {
            let mut groups = HashMap::<_, (Vec2, usize, Vec2, usize)>::new();
            let key = |c: &Corner| {
                let [u, v] = layer.values[c.index];
                (if keep_connected { c.vertex } else { c.index }, (u + 0.).to_bits(), (v + 0.).to_bits())
            };
            for (start, c) in &corners {
                let value = c.weights.iter().zip(&layer.values[*start..]).fold(Vec2::ZERO, |sum, (&weight, &uv)| sum + Vec2::from_array(uv) * weight);
                let (all, count, inside, inside_count) = groups.entry(key(c)).or_default();
                *all += value;
                *count += 1;
                if c.inside { *inside += value; *inside_count += 1; }
            }
            let mut coords = layer.values.as_flattened().to_vec();
            for (_, c) in &corners {
                let (all, count, inside, inside_count) = groups[&key(c)];
                let value = if inside_count > 0 { inside / inside_count as f32 } else { all / count as f32 };
                coords[c.index * 2..][..2].copy_from_slice(&value.to_array());
            }
            self.foreach_set_floats(mesh, "uv_layers", &format!("{}.uv", layer.name), &coords)?;
        }
        Ok(())
    }
}
