//! Flat, cache-friendly 3D KD-tree for parent guide strand lookup.
//!
//! Queries use squared Euclidean distances and perform zero heap allocations.

use super::math::V3;

#[derive(Clone, Copy)]
struct Node {
    point: V3,
    index: u32,
    left: u32,
    right: u32,
    axis: u8,
}

const NONE: u32 = u32::MAX;

pub struct KdTree3 {
    nodes: Vec<Node>,
    root: u32,
}

impl KdTree3 {
    pub fn build(mut items: Vec<(V3, u32)>) -> Self {
        if items.is_empty() {
            return Self {
                nodes: Vec::new(),
                root: NONE,
            };
        }
        let mut nodes = Vec::with_capacity(items.len());
        let root = build_rec(&mut items, &mut nodes);
        Self { nodes, root }
    }

    pub fn is_empty(&self) -> bool {
        self.root == NONE
    }

    /// Find the single nearest point, returning its stored index.
    pub fn find_nearest(&self, query: V3) -> Option<u32> {
        if self.root == NONE {
            return None;
        }
        let mut best_d2 = f32::INFINITY;
        let mut best_idx = NONE;
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        stack[0] = self.root;
        while sp > 0 {
            sp -= 1;
            let nid = stack[sp];
            let node = &self.nodes[nid as usize];
            let dx = node.point[0] - query[0];
            let dy = node.point[1] - query[1];
            let dz = node.point[2] - query[2];
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 < best_d2 || (d2 == best_d2 && node.index < best_idx) {
                best_d2 = d2;
                best_idx = node.index;
            }
            let axis = node.axis as usize;
            let diff = query[axis] - node.point[axis];
            let (near, far) = if diff <= 0.0 {
                (node.left, node.right)
            } else {
                (node.right, node.left)
            };
            if far != NONE && diff * diff <= best_d2 && sp < stack.len() {
                stack[sp] = far;
                sp += 1;
            }
            if near != NONE && sp < stack.len() {
                stack[sp] = near;
                sp += 1;
            }
        }
        (best_idx != NONE).then_some(best_idx)
    }

    #[inline]
    pub fn find_nearest_3(&self, query: V3) -> (usize, [(f32, usize); 3]) {
        self.find_nearest_n(query)
    }

    /// Find up to `N` nearest points, with Euclidean distance and index as sort keys.
    pub fn find_nearest_n<const N:usize>(&self, query: V3) -> (usize, [(f32, usize); N]) {
        let mut best = [(f32::INFINITY, usize::MAX); N];
        if self.root == NONE || N == 0 {
            return (0, best);
        }
        // Balanced median-split tree has depth <= ceil(log2(N)) + 1 <= 32.
        let mut stack = [(0u32, 0.0f32); 64];
        let mut sp = 1usize;
        stack[0] = (self.root, 0.0);
        while sp > 0 {
            sp -= 1;
            let (nid, min_d2) = stack[sp];
            if min_d2 > best[N-1].0 {
                continue;
            }
            let node = &self.nodes[nid as usize];
            let dx = node.point[0] - query[0];
            let dy = node.point[1] - query[1];
            let dz = node.point[2] - query[2];
            let d2 = dx * dx + dy * dy + dz * dz;
            let idx = node.index as usize;
            let sample=(d2,idx);
            if sample<best[N-1] {
                let slot=best.partition_point(|&old|old<sample);
                best.copy_within(slot..N-1,slot+1);
                best[slot]=sample;
            }
            let axis = node.axis as usize;
            let diff = query[axis] - node.point[axis];
            let diff2 = diff * diff;
            let (near, far) = if diff <= 0.0 {
                (node.left, node.right)
            } else {
                (node.right, node.left)
            };
            if far != NONE && diff2 <= best[N-1].0 && sp < stack.len() {
                stack[sp] = (far, diff2);
                sp += 1;
            }
            if near != NONE && sp < stack.len() {
                stack[sp] = (near, 0.0);
                sp += 1;
            }
        }
        let mut count = 0usize;
        for slot in &mut best {
            if slot.1 != usize::MAX && slot.0.is_finite() {
                slot.0 = slot.0.sqrt();
                count += 1;
            } else {
                break;
            }
        }
        (count, best)
    }

    /// Visits points in a radius without allocating a result array.
    pub fn visit_radius(&self, query: V3, radius: f32, mut visit: impl FnMut(usize)) {
        fn walk(tree:&KdTree3,node:u32,q:V3,r:f32,r2:f32,f:&mut impl FnMut(usize)) {
            if node==NONE {return;}
            let node=tree.nodes[node as usize];
            let d=std::array::from_fn::<_,3,_>(|i|q[i]-node.point[i]);
            if d[0]*d[0]+d[1]*d[1]+d[2]*d[2]<=r2 {f(node.index as usize);}
            let axis=d[node.axis as usize];
            if axis<=r {walk(tree,node.left,q,r,r2,f);}
            if axis>=-r {walk(tree,node.right,q,r,r2,f);}
        }
        walk(self,self.root,query,radius,radius*radius,&mut visit);
    }
}

fn build_rec(items: &mut [(V3, u32)], nodes: &mut Vec<Node>) -> u32 {
    if items.is_empty() {
        return NONE;
    }
    if items.len() == 1 {
        let id = nodes.len() as u32;
        nodes.push(Node {
            point: items[0].0,
            index: items[0].1,
            left: NONE,
            right: NONE,
            axis: 0,
        });
        return id;
    }
    let mut mn = items[0].0;
    let mut mx = items[0].0;
    for &(p, _) in &items[1..] {
        for a in 0..3 {
            if p[a] < mn[a] {
                mn[a] = p[a];
            }
            if p[a] > mx[a] {
                mx[a] = p[a];
            }
        }
    }
    let ex = mx[0] - mn[0];
    let ey = mx[1] - mn[1];
    let ez = mx[2] - mn[2];
    let axis = if ex >= ey && ex >= ez {
        0
    } else if ey >= ez {
        1
    } else {
        2
    };
    let mid = items.len() / 2;
    items.select_nth_unstable_by(mid, |a, b| {
        a.0[axis].total_cmp(&b.0[axis]).then_with(|| a.1.cmp(&b.1))
    });
    let (point, index) = items[mid];
    let id = nodes.len() as u32;
    nodes.push(Node {
        point,
        index,
        left: NONE,
        right: NONE,
        axis: axis as u8,
    });
    let (left_slice, right_with_mid) = items.split_at_mut(mid);
    let left = build_rec(left_slice, nodes);
    let right = build_rec(&mut right_with_mid[1..], nodes);
    nodes[id as usize].left = left;
    nodes[id as usize].right = right;
    id
}
