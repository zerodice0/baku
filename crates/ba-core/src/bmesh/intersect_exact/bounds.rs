use glam::{DVec3, Vec3};
use std::ops::Range;

#[derive(Clone, Copy)]
pub(in crate::bmesh) struct Bounds {
    pub lo: Vec3,
    pub hi: Vec3,
}

impl Bounds {
    pub fn triangle([a, b, c]: [Vec3; 3]) -> Self {
        Self { lo: a.min(b).min(c), hi: a.max(b).max(c) }
    }

    fn union(self, b: Self) -> Self {
        Self { lo: self.lo.min(b.lo), hi: self.hi.max(b.hi) }
    }

    fn overlaps(self, b: Self) -> bool {
        self.lo.cmple(b.hi).all() && b.lo.cmple(self.hi).all()
    }

    fn ray(self, p: Vec3, d: DVec3) -> bool {
        // Coordinates are exact rationals; p is rounded to binary32. Bound the
        // origin by its adjacent floats and round slab endpoints outwards.
        let (mut enter, mut leave) = (0.0_f64, f64::INFINITY);
        for k in 0..3 {
            let lo = f64::from(self.lo[k]) - f64::from(p[k].next_up());
            let hi = f64::from(self.hi[k]) - f64::from(p[k].next_down());
            let v = d[k];
            if v == 0.0 {
                if lo > 0.0 || hi < 0.0 { return false; }
                continue;
            }
            let (near, far) = if v > 0.0 { (lo / v, hi / v) } else { (hi / v, lo / v) };
            enter = enter.max(near.next_down());
            leave = leave.min(far.next_up());
            if enter > leave { return false; }
        }
        true
    }
}

#[derive(Clone)]
struct Node {
    bounds: Bounds,
    range: Range<usize>,
    right: usize,
    group: Option<usize>,
}

pub(in crate::bmesh) struct Tree {
    nodes: Vec<Node>,
    indices: Vec<usize>,
    bounds: Vec<Bounds>,
}

impl Tree {
    pub fn new(bounds: Vec<Bounds>) -> Self {
        Self::with_groups(bounds,None)
    }

    pub fn with_groups(bounds: Vec<Bounds>, groups: Option<&[usize]>) -> Self {
        let indices = (0..bounds.len()).collect();
        Self::indexed(bounds,indices,groups)
    }

    pub(super) fn indexed(bounds: Vec<Bounds>, mut indices: Vec<usize>, groups: Option<&[usize]>) -> Self {
        let n = indices.len();
        let blank = Node { bounds: Bounds {lo:Vec3::ZERO,hi:Vec3::ZERO},range:0..0,right:0,group:None };
        let mut nodes = vec![blank; Self::node_count(n)];
        if n!=0 { Self::split(&mut indices,&mut nodes,&bounds,groups,0,0); }
        Self {nodes,indices,bounds}
    }

    fn node_count(n: usize) -> usize {
        if n<=8 { return usize::from(n!=0); }
        // In the final two levels, all branches have either one or two
        // leaves. A branch of eight rows does not split.
        let branches = n.div_ceil(8).next_power_of_two()/2;
        2*(branches+(n-8*branches).min(branches))-1
    }

    fn split(
        indices: &mut [usize], nodes: &mut [Node], leaves: &[Bounds],
        groups: Option<&[usize]>, start: usize, index: usize,
    ) {
        let mut bounds = leaves[indices[0]];
        let mut group = groups.map(|g| g[indices[0]]);
        for &i in &indices[1..] {
            bounds = bounds.union(leaves[i]);
            if let (Some(g),Some(v)) = (groups,group) && g[i]!=v { group=None; }
        }
        let n = indices.len();
        let (node, children) = nodes.split_first_mut().unwrap();
        *node = Node {bounds,range:start..start+n,right:0,group};
        if n<=8 { return; }
        let extent = bounds.hi.as_dvec3()-bounds.lo.as_dvec3();
        let axis = (0..3).max_by(|&a,&b| extent[a].total_cmp(&extent[b])).unwrap();
        let mid = n/2;
        let center = |i: usize| f64::from(leaves[i].lo[axis])+f64::from(leaves[i].hi[axis]);
        indices.select_nth_unstable_by(mid,|&a,&b| center(a).total_cmp(&center(b)).then(a.cmp(&b)));
        let (left,right) = indices.split_at_mut(mid);
        let (left_nodes,right_nodes) = children.split_at_mut(Self::node_count(mid));
        let right_index = index+1+left_nodes.len();
        node.right = right_index;
        if n>=32768 {
            rayon::join(
                || Self::split(left,left_nodes,leaves,groups,start,index+1),
                || Self::split(right,right_nodes,leaves,groups,start+mid,right_index),
            );
        } else {
            Self::split(left,left_nodes,leaves,groups,start,index+1);
            Self::split(right,right_nodes,leaves,groups,start+mid,right_index);
        }
    }

    fn query(&self, skip: Option<usize>, mut accept: impl FnMut(Bounds) -> bool, out: &mut Vec<usize>) {
        fn visit(tree: &Tree, i: usize, skip:Option<usize>, accept: &mut impl FnMut(Bounds) -> bool, out: &mut Vec<usize>) {
            let node = &tree.nodes[i];
            if (skip.is_some() && node.group==skip) || !accept(node.bounds) { return; }
            if node.right != 0 {
                visit(tree,i+1,skip,accept,out);
                visit(tree,node.right,skip,accept,out);
            } else {
                out.extend(tree.indices[node.range.clone()].iter().copied().filter(|&j| accept(tree.bounds[j])));
            }
        }
        out.clear();
        if !self.nodes.is_empty() { visit(self,0,skip,&mut accept,out); }
        out.sort_unstable();
    }

    pub fn overlaps(&self, i: usize, skip: Option<usize>, out: &mut Vec<usize>) {
        self.query(skip,|b| self.bounds[i].overlaps(b),out);
    }

    pub fn overlaps_bounds(&self, bounds: Bounds, skip: Option<usize>, out: &mut Vec<usize>) {
        self.query(skip,|b| bounds.overlaps(b),out);
    }

    pub fn ray_positive_x(&self, p: Vec3, skip: usize, out: &mut Vec<usize>) {
        self.query(Some(skip),|b| p.x <= b.hi.x && p.y >= b.lo.y && p.y <= b.hi.y
            && p.z >= b.lo.z && p.z <= b.hi.z,out);
    }

    pub fn ray(&self, p: Vec3, d: DVec3, out: &mut Vec<usize>) {
        self.query(None,|b| b.ray(p,d),out);
    }
}
