use super::{V3, ray_box};

pub type Bounds = (V3, V3);
const NONE: usize = usize::MAX;

struct Node {
    bounds: Bounds,
    parent: usize,
    left: usize,
    right: usize,
}

/// A top-level BVH for boxes. Leaf indices are the caller's original indices,
/// so candidate order does not depend on the tree's shape or its refits.
pub struct BoxBvh {
    nodes: Vec<Node>,
    leaves: Vec<usize>,
}

fn union((a, b): Bounds, (c, d): Bounds) -> Bounds {
    (std::array::from_fn(|i| a[i].min(c[i])), std::array::from_fn(|i| b[i].max(d[i])))
}

impl BoxBvh {
    /// All supplied boxes must have finite bounds and min <= max in every axis.
    pub fn build(bounds: impl IntoIterator<Item = Bounds>) -> Self {
        let mut order: Vec<_> = bounds.into_iter().enumerate().collect();
        let mut tree = Self {
            nodes: Vec::with_capacity(order.len().saturating_mul(2).saturating_sub(1)),
            leaves: vec![0; order.len()],
        };
        if !order.is_empty() { tree.split(NONE, &mut order); }
        tree
    }

    fn split(&mut self, parent: usize, order: &mut [(usize, Bounds)]) -> usize {
        let here = self.nodes.len();
        let bounds = order.iter().map(|&(_, bounds)| bounds).reduce(union).unwrap();
        self.nodes.push(Node { bounds, parent, left: NONE, right: order[0].0 });
        if order.len() == 1 {
            self.leaves[order[0].0] = here;
            return here;
        }
        let sum = |i: usize| bounds.1[i] - bounds.0[i];
        let axis = (0..3).max_by(|&a, &b| f64::total_cmp(&sum(a), &sum(b))).unwrap();
        let mid = order.len() / 2;
        order.select_nth_unstable_by(mid, |&(_, a), &(_, b)| {
            (a.0[axis] + a.1[axis]).total_cmp(&(b.0[axis] + b.1[axis]))
        });
        let (left, right) = order.split_at_mut(mid);
        self.nodes[here].left = self.split(here, left);
        self.nodes[here].right = self.split(here, right);
        here
    }

    /// Replace a leaf box and refit the ancestors on its branch only.
    pub fn refit(&mut self, index: usize, bounds: Bounds) {
        let mut i = self.leaves[index];
        self.nodes[i].bounds = bounds;
        while self.nodes[i].parent != NONE {
            i = self.nodes[i].parent;
            let node = &self.nodes[i];
            self.nodes[i].bounds = union(self.nodes[node.left].bounds, self.nodes[node.right].bounds);
        }
    }

    /// Append leaves whose bounds touch or overlap `bounds`.
    pub fn overlap_candidates(&self, bounds: Bounds, out: &mut Vec<usize>) {
        if !self.nodes.is_empty() {
            self.visit_overlaps(0, bounds, out);
        }
    }

    fn visit_overlaps(&self, i: usize, bounds: Bounds, out: &mut Vec<usize>) {
        let node = &self.nodes[i];
        let (lo, hi) = node.bounds;
        if (0..3).any(|k| bounds.0[k] > hi[k] || bounds.1[k] < lo[k]) {
            return;
        }
        if node.left == NONE {
            out.push(node.right);
        } else {
            self.visit_overlaps(node.left, bounds, out);
            self.visit_overlaps(node.right, bounds, out);
        }
    }

    /// Squared distance to the nearest leaf box, or `limit` outside the search radius.
    pub fn nearest_distance_squared(&self, point: V3, limit: f64) -> f64 {
        if self.nodes.is_empty() {return limit;}
        let distance=|index:usize|{
            let (lo,hi)=self.nodes[index].bounds;
            (0..3).map(|axis|(lo[axis]-point[axis]).max(point[axis]-hi[axis]).max(0.).powi(2)).sum()
        };
        fn search(nodes:&[Node],index:usize,distance:&impl Fn(usize)->f64,best:&mut f64) {
            if *best<=distance(index) {return;}
            let node=&nodes[index];
            if node.left==NONE {
                *best=distance(index);
            } else {
                let (a,b)=if distance(node.left)<=distance(node.right) {(node.left,node.right)}else{(node.right,node.left)};
                search(nodes,a,distance,best);
                search(nodes,b,distance,best);
            }
        }
        let mut best=limit;
        search(&self.nodes,0,&distance,&mut best);
        best
    }

    /// Visit intersected leaf boxes without allocating; stop at an accepted leaf.
    pub(crate) fn ray_any(&self, origin: V3, direction: V3, limit: f64, mut accept: impl FnMut(usize) -> bool) -> bool {
        fn visit(nodes: &[Node], i: usize, origin: V3, dir: V3, limit: f64, accept: &mut impl FnMut(usize) -> bool) -> bool {
            let node = &nodes[i];
            if ray_box(origin,dir,limit,node.bounds.0,node.bounds.1).is_none() { return false; }
            if node.left == NONE { accept(node.right) }
            else { visit(nodes,node.left,origin,dir,limit,accept) || visit(nodes,node.right,origin,dir,limit,accept) }
        }
        !self.nodes.is_empty() && visit(&self.nodes,0,origin,direction,limit,&mut accept)
    }

    /// Append candidate leaf indices in their original order.
    pub fn ray_candidates(&self, origin: V3, direction: V3, limit: f64, out: &mut Vec<usize>) {
        let start = out.len();
        if !self.nodes.is_empty() { self.visit(0, origin, direction, limit, out); }
        out[start..].sort_unstable();
    }

    fn visit(&self, i: usize, origin: V3, direction: V3, limit: f64, out: &mut Vec<usize>) {
        let node = &self.nodes[i];
        if ray_box(origin, direction, limit, node.bounds.0, node.bounds.1).is_none() { return; }
        if node.left == NONE {
            out.push(node.right);
        } else {
            self.visit(node.left, origin, direction, limit, out);
            self.visit(node.right, origin, direction, limit, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touching_boxes_are_found_after_moving_between_branches() {
        let boxes = (0..64).map(|i| {
            let y = f64::from(i * 4);
            ([0., y, 0.], [1., y + 2., 1.])
        });
        let mut tree = BoxBvh::build(boxes);
        let mut candidates = Vec::new();
        let search = ([0., 138., 0.], [1., 140., 1.]);
        tree.overlap_candidates(search, &mut candidates);
        candidates.sort_unstable();
        assert_eq!(candidates, [34, 35]);

        tree.refit(5, ([0., 139., 1.], [1., 139., 1.]));
        tree.refit(35, ([0., 0., 0.], [1., 2., 1.]));
        candidates.clear();
        tree.overlap_candidates(search, &mut candidates);
        candidates.sort_unstable();
        assert_eq!(candidates, [5, 34]);
    }
}
