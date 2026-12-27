use super::*;
use glam::Vec2;

const EDGE_EPSILON: f32 = 1.0e-5;

struct Triangle {
    id: usize,
    a: Vec2,
    ab: Vec2,
    ac: Vec2,
    determinant: f32,
    min: Vec2,
    max: Vec2,
}

struct Bounds {
    min: Vec2,
    max: Vec2,
    right_child: usize,
}

struct UvTree {
    triangles: Vec<Triangle>,
    bounds: Vec<Bounds>,
}

impl UvTree {
    fn build(uv: &[[f32; 3]], corners: &[[usize; 3]]) -> Self {
        let mut triangles = corners.iter().enumerate().filter_map(|(id, indices)| {
            let [a, b, c] = indices.map(|i| Vec2::new(uv[i][0], uv[i][1]));
            let (ab, ac) = (b - a, c - a);
            let determinant = ab.perp_dot(ac);
            if determinant == 0.0 || !determinant.is_finite() { return None; }
            let (min, max) = (a.min(b).min(c), a.max(b).max(c));
            let padding = (max - min) * (2.0 * EDGE_EPSILON);
            Some(Triangle { id, a, ab, ac, determinant, min: min - padding, max: max + padding })
        }).collect::<Vec<_>>();
        let mut bounds = Vec::new();
        fn split(nodes: &mut Vec<Bounds>, triangles: &mut [Triangle]) {
            let (min, max) = triangles.iter().fold((Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
                |(a, b), t| (a.min(t.min), b.max(t.max)));
            let i = nodes.len();
            nodes.push(Bounds { min, max, right_child: 0 });
            if triangles.len() > 8 {
                let extent = max - min;
                let axis = usize::from(extent.y > extent.x);
                let center = triangles.len() / 2;
                triangles.select_nth_unstable_by(center, |a, b| (a.min[axis] + a.max[axis])
                    .total_cmp(&(b.min[axis] + b.max[axis])).then(a.id.cmp(&b.id)));
                let (left, right) = triangles.split_at_mut(center);
                split(nodes, left);
                nodes[i].right_child = nodes.len();
                split(nodes, right);
            }
        }
        if !triangles.is_empty() { split(&mut bounds, &mut triangles); }
        Self { triangles, bounds }
    }

    fn closest(&self, query: [f32; 3]) -> Option<mesh_nodes::ClosestPoint> {
        let p = Vec2::new(query[0], query[1]);
        let root = self.bounds.first()?;
        let mut best: Option<(usize, f32, [f32; 3])> = None;
        if !self.visit(root, 0, &self.triangles, p, &mut best, &mut false) { return None; }
        let (tri, distance, bary) = best?;
        Some(mesh_nodes::ClosestPoint { tri, distance, bary: bary.map(|x| x.clamp(0.0, 1.0)), position: query })
    }

    fn visit(&self, node: &Bounds, index: usize, triangles: &[Triangle], p: Vec2,
        best: &mut Option<(usize, f32, [f32; 3])>, inside: &mut bool) -> bool {
        if !(p.cmpge(node.min).all() && p.cmple(node.max).all()) { return true; }
        if node.right_child != 0 {
            let (left, right) = triangles.split_at(triangles.len() / 2);
            return self.visit(&self.bounds[index + 1], index + 1, left, p, best, inside)
                && self.visit(&self.bounds[node.right_child], node.right_child, right, p, best, inside);
        }
        for tri in triangles {
            let d = p - tri.a;
            let (v, w) = (d.perp_dot(tri.ac) / tri.determinant, tri.ab.perp_dot(d) / tri.determinant);
            let bary = [1.0 - v - w, v, w];
            let dist = bary.iter().map(|&x| (-x).max(x - 1.0)).fold(f32::NEG_INFINITY, f32::max);
            if dist >= EDGE_EPSILON { continue; }
            if dist < -EDGE_EPSILON && tri.determinant.abs() * 0.5 > EDGE_EPSILON {
                if *inside { return false; }
                *inside = true;
            }
            if best.is_some_and(|(i, previous, _)| dist > previous || dist == previous && tri.id >= i) {
                continue;
            }
            *best = Some((tri.id, dist, bary));
        }
        true
    }
}

impl Interp<'_, '_> {
    pub(super) fn sample_uv_surface(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let Some(mesh) = self.geo(frame, index, &["Mesh"])? else { return default_value(out); };
        let Some(mesh) = select_component(&mesh, Component::Mesh, self.remaining)? else { return default_value(out); };
        if mesh.face_count() == 0 { return default_value(out); }
        let uv = self.field(frame, index, &["Source UV Map", "UV Map"])?;
        let query = self.field(frame, index, &["Sample UV"])?;
        let is_valid = named(out, "Is Valid");
        let value = (!is_valid).then(|| {
            self.input(frame, index, find_input(&frame.tree.nodes[index], &["Value"])?)
        }).transpose()?;
        let mut corners = Vec::new();
        let mut scratch = Vec::new();
        for face in 0..mesh.face_count() {
            let face = mesh.face(face);
            crate::triangulate::triangles(face.len(), |i| mesh.positions[mesh.corner_verts[face.start + i] as usize], &mut scratch)?;
            corners.extend(scratch.iter().map(|t| t.map(|i| face.start + i)));
        }
        charge(self.remaining, corners.len())?;
        let mut eval = FieldEval::shared(&mesh, Domain::Corner, self.remaining, &mut self.normals);
        let uv = eval.eval(&uv)?;
        let tree = Rc::new(UvTree::build(vectors(&uv)?, &corners));
        let validity = || {
            let tree = tree.clone();
            gn_math::map_field(Kind::Bool, vec![query.clone()], move |data, _| {
                Ok(Data::Bool(vectors(&data[0])?.iter().map(|&uv| tree.closest(uv).is_some()).collect()))
            })
        };
        let Some(value) = value else { return Ok(Value::Field(validity())); };
        let corners = Rc::new(corners);
        let mut sample = |field: Rc<Field>| -> Result<Rc<Field>> {
            let values = eval.eval(&field)?;
            let (tree, corners) = (tree.clone(), corners.clone());
            Ok(gn_math::map_field(field.kind(), vec![query.clone()], move |data, _| {
                let hits = vectors(&data[0])?.iter().map(|&uv| tree.closest(uv)).collect::<Vec<_>>();
                Ok(surface_attribute(&values, &corners, &hits, None))
            }))
        };
        Ok(Value::Field(match out.type_code {
            2 => {
                let (rgb, alpha) = simzone_values::color_fields(value)?;
                Rc::new(Field::Color(sample(rgb)?, sample(alpha)?))
            }
            14 => Rc::new(Field::MaskedRotation {
                angles: Rc::new(Field::RotationMap(gn_field_ops::RotationMap::FromExpMap,
                    sample(gn_field_ops::rotation_expmap_field(value)?)?)),
                valid: validity(),
            }),
            _ => sample(match value {
                Value::Field(field) => field,
                Value::Matrix(matrix) => gn_field_ops::matrix_const(matrix),
                _ => bail!("expected a surface value field"),
            })?,
        }))
    }
}
