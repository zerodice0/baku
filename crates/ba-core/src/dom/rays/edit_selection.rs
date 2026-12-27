use ba_blend::mesh::Mesh;
use glam::{Vec3, Vec4};
use std::sync::OnceLock;

pub struct EditSelectionCage {
    pub mesh: Mesh,
    pub(super) evaluated_surface: Option<Mesh>,
    domains: [OnceLock<Index>; 3],
}

#[derive(Clone, Copy)]
struct Box3 {
    lo: Vec3,
    hi: Vec3,
}

impl Box3 {
    fn point(p: [f32; 3]) -> Self {
        let p = Vec3::from_array(p);
        Self { lo: p, hi: p }
    }

    fn union(self, b: Self) -> Self {
        Self { lo: self.lo.min(b.lo), hi: self.hi.max(b.hi) }
    }

    fn in_frustum(self, planes: &[Vec4]) -> bool {
        planes.iter().all(|&plane| {
            let normal = plane.truncate();
            let p = Vec3::select(normal.cmpge(Vec3::ZERO), self.hi, self.lo);
            let product = normal * p;
            product.element_sum() + plane.w >= -8. * f32::EPSILON * (1. + plane.w.abs() + product.abs().element_sum())
        })
    }
}

struct Node {
    bounds: Box3,
    start: u32,
    end: u32,
    right: u32,
}

struct Index {
    nodes: Vec<Node>,
    order: Vec<u32>,
}

impl Index {
    fn build(mut b: Vec<(u32, Box3)>) -> Self {
        let mut nodes = Vec::new();
        if !b.is_empty() { Self::split(&mut nodes, &mut b, 0); }
        Self { nodes, order: b.into_iter().map(|(i, _)| i).collect() }
    }

    fn split(nodes: &mut Vec<Node>, b: &mut [(u32, Box3)], start: u32) {
        let bounds = b.iter().map(|&(_, bounds)| bounds).reduce(Box3::union).expect("nonempty index node");
        let here = nodes.len();
        nodes.push(Node { bounds, start, end: start + b.len() as u32, right: 0 });
        if b.len() <= 16 { return; }
        let extent = bounds.hi - bounds.lo;
        let axis = if extent.x >= extent.y && extent.x >= extent.z { 0 } else if extent.y >= extent.z { 1 } else { 2 };
        let mid = b.len() / 2;
        let (left, _, _) = b.select_nth_unstable_by(mid, |(_, a), (_, b)| {
            (a.lo[axis] + a.hi[axis]).total_cmp(&(b.lo[axis] + b.hi[axis]))
        });
        Self::split(nodes, left, start);
        nodes[here].right = nodes.len() as u32;
        Self::split(nodes, &mut b[mid..], start + mid as u32);
    }

    fn query(&self, node: usize, planes: &[Vec4], out: &mut Vec<usize>) {
        let n = &self.nodes[node];
        if !n.bounds.in_frustum(planes) { return; }
        if n.right == 0 {
            out.extend(self.order[n.start as usize..n.end as usize].iter().map(|&i| i as usize));
        } else {
            self.query(node + 1, planes, out);
            self.query(n.right as usize, planes, out);
        }
    }
}

impl EditSelectionCage {
    pub(super) fn new(mesh: Mesh, evaluated_surface:Option<Mesh>) -> Self {
        Self { mesh, evaluated_surface, domains: std::array::from_fn(|_| OnceLock::new()) }
    }

    pub fn query(&self, domain: usize, planes: &[Vec4], out: &mut Vec<usize>) {
        let mesh = &self.mesh;
        let vertex = |i: i32| Box3::point(mesh.positions[i as usize]);
        let index = self.domains[domain].get_or_init(|| Index::build(match domain {
            0 => mesh.positions.iter().enumerate().map(|(i, &p)| (i as u32, Box3::point(p))).collect(),
            1 => mesh.edges.iter().enumerate().map(|(i, &[a, b])| (i as u32, vertex(a).union(vertex(b)))).collect(),
            _ => mesh.face_offsets.windows(2).enumerate().filter_map(|(i, b)| {
                mesh.corner_verts[b[0] as usize..b[1] as usize].iter().map(|&v| vertex(v))
                    .reduce(Box3::union).map(|bounds| (i as u32, bounds))
            }).collect(),
        }));
        if !index.nodes.is_empty() { index.query(0, planes, out); }
    }
}
