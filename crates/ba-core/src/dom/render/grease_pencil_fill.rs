use super::*;

#[derive(Clone, Copy)]
pub(super) struct Vertex {
    pub(super) xyz: Vec3,
    pub(super) uv: Vec2,
}
impl Vertex {
    fn mix(self, b: Self, t: f32) -> Self {
        Self {
            xyz: self.xyz.lerp(b.xyz, t),
            uv: self.uv.lerp(b.uv, t),
        }
    }
}
#[derive(Clone, Copy)]
struct Edge {
    y: [f64; 2],
    x: [f64; 2],
    v: [Vertex; 2],
}
impl Edge {
    fn parameter(self, y: f64) -> f64 {
        (y - self.y[0]) / (self.y[1] - self.y[0])
    }
    fn x(self, y: f64) -> f64 {
        self.x[0] + (self.x[1] - self.x[0]) * self.parameter(y)
    }
    fn v(self, y: f64) -> Vertex {
        self.v[0].mix(self.v[1], self.parameter(y) as f32)
    }
}

/// Sweep the closed contours in drawing-plane space. Between two vertex or edge
/// intersection ordinates the even-odd interior is a union of disjoint trapezoids.
/// Each trapezoid becomes two triangles, including at holes and crossing contours.
fn tessellate(rings: &[&[Vertex]], axes: [Vec3; 2]) -> Option<Vec<[Vertex; 3]>> {
    let mut edges = Vec::new();
    for ring in rings.iter().copied().filter(|r| r.len() >= 3) {
        for i in 0..ring.len() {
            let mut v = [ring[i], ring[(i + 1) % ring.len()]];
            let mut y = v.map(|p| f64::from(p.xyz.dot(axes[1])));
            if y[0] == y[1] || !y[0].is_finite() || !y[1].is_finite() {
                continue;
            }
            if y[0] > y[1] {
                v.swap(0, 1);
                y.swap(0, 1);
            }
            let x = v.map(|p| f64::from(p.xyz.dot(axes[0])));
            if x[0].is_finite() && x[1].is_finite() {
                edges.push(Edge { y, x, v });
            }
        }
    }
    edges.sort_unstable_by(|a, b| a.y[0].total_cmp(&b.y[0]));
    let mut triangles = Vec::new();
    let Some(first) = edges.first() else {
        return Some(triangles);
    };
    let mut y = first.y[0];
    let mut next = 0;
    let mut live: Vec<Edge> = Vec::new();
    loop {
        live.retain(|e| e.y[1] > y);
        while next < edges.len() && edges[next].y[0] <= y {
            live.push(edges[next]);
            next += 1;
        }
        let mut top = edges.get(next).map_or(f64::INFINITY, |e| e.y[0]);
        for e in &live {
            top = top.min(e.y[1]);
        }
        if !top.is_finite() {
            break;
        }
        let at = |e: Edge| {
            let slope = (e.x[1] - e.x[0]) / (e.y[1] - e.y[0]);
            (e.x(y), slope)
        };
        live.sort_unstable_by(|&a, &b| {
            a.x(y.next_up())
                .total_cmp(&b.x(y.next_up()))
                .then_with(|| at(a).1.total_cmp(&at(b).1))
        });
        for w in live.windows(2) {
            let (xa, sa) = at(w[0]);
            let (xb, sb) = at(w[1]);
            if sa > sb {
                let cross = y + (xb - xa) / (sa - sb);
                if cross > y && cross < top {
                    top = cross;
                }
            }
        }
        for &[a, b] in live.as_chunks::<2>().0 {
            if triangles.len() >= gp::MAX_POINTS {
                return None;
            }
            let al = a.v(y);
            let ar = b.v(y);
            let bl = a.v(top);
            let br = b.v(top);
            if a.x(y) < b.x(y) {
                triangles.push([al, ar, br]);
            }
            if a.x(top) < b.x(top) {
                triangles.push([al, br, bl]);
            }
        }
        y = top;
    }
    Some(triangles)
}

pub(super) fn build(
    strokes: &[Stroke],
    group: &[usize],
    world: Mat4,
    project: Project,
) -> Option<Vec<[Vertex; 3]>> {
    let source = group
        .iter()
        .map(|&i| &strokes[i])
        .find(|s| s.points.len() >= 3)?;
    let normal = topology::plane_normal(&source.points);
    let axes = if normal.length_squared() > 0. {
        let a = normal.any_orthonormal_vector();
        [a, normal.cross(a)]
    } else {
        [Vec3::X, Vec3::Y]
    };
    let uv_basis = super::material::FillCoordinates::new(source, normal);
    let rings: Vec<Vec<_>> = group
        .iter()
        .map(|&i| {
            strokes[i]
                .points
                .iter()
                .map(|p| Vertex {
                    xyz: p.xyz,
                    uv: uv_basis.at(p.xyz),
                })
                .collect()
        })
        .collect();
    let ring_refs = rings.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let mut out = Vec::new();
    if let [ring] = ring_refs.as_slice() {
        let mut indices = Vec::new();
        if crate::triangulate::checked_triangles(
            ring.len(),
            |i| ring[i].xyz.to_array(),
            &mut indices,
        )
        .is_ok()
        {
            out.extend(indices.into_iter().map(|tri| tri.map(|i| ring[i])));
        } else {
            out = tessellate(&ring_refs, axes)?;
        }
    } else {
        out = tessellate(&ring_refs, axes)?;
    }
    // Clip against camera-space near/far planes before perspective division.
    let depth = |p: Vertex| -project.view.transform_point3(p.xyz).z;
    let mut result = Vec::with_capacity(out.len());
    for triangle in out {
        let tri = triangle.map(|mut p| {
            p.xyz = world.transform_point3(p.xyz);
            p
        });
        if tri.iter().any(|p| !p.xyz.is_finite()) {
            continue;
        }
        let mut polygon = [tri[0]; 5];
        polygon[..3].copy_from_slice(&tri);
        let mut len = 3;
        for (limit, sign) in [(project.near, 1.), (project.far, -1.)] {
            let mut next = [tri[0]; 5];
            let mut n = 0;
            for k in 0..len {
                let a = polygon[k];
                let b = polygon[(k + 1) % len];
                let da = (depth(a) - limit) * sign;
                let db = (depth(b) - limit) * sign;
                if da >= 0. {
                    next[n] = a;
                    n += 1;
                }
                if (da < 0. && db > 0.) || (da > 0. && db < 0.) {
                    next[n] = a.mix(b, da / (da - db));
                    n += 1;
                }
            }
            polygon = next;
            len = n;
        }
        for p in &mut polygon[..len] {
            p.xyz = project.coordinate(p.xyz);
        }
        for k in 1..len.saturating_sub(1) {
            if result.len() >= gp::MAX_POINTS {
                return None;
            }
            result.push([polygon[0], polygon[k], polygon[k + 1]]);
        }
    }
    Some(result)
}

#[test]
fn parity_gpencil_fill_tessellates_hole_and_nested_island() {
    let square = |a: f32, b: f32| {
        [[a, a], [b, a], [b, b], [a, b]].map(|p| Vertex {
            xyz: Vec2::from_array(p).extend(1.),
            uv: Vec2::from_array(p),
        })
    };
    let outside = square(0., 10.);
    let hole = square(2., 8.);
    let island = square(4., 6.);
    let tris = tessellate(&[&outside, &hole, &island], [Vec3::X, Vec3::Y]).unwrap();
    let area: f32 = tris
        .iter()
        .map(|[a, b, c]| (b.xyz - a.xyz).cross(c.xyz - a.xyz).z.abs() * 0.5)
        .sum();
    assert_eq!(area, 68.);
    for tri in tris {
        let center = (tri[0].xyz + tri[1].xyz + tri[2].xyz) / 3.;
        let inside =
            |lo: f32, hi: f32| center.x > lo && center.x < hi && center.y > lo && center.y < hi;
        assert!(!inside(2., 8.) || inside(4., 6.));
    }
}
