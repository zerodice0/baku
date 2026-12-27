use super::*;
use glam::Vec4;
use rayon::prelude::*;

const WIDTH: usize = 8;
const PARALLEL_OVERLAP: usize = 1024;
const END: u32 = u32::MAX;

#[derive(Clone, Copy)]
pub(super) struct Hull {
    lo: Vec4,
    hi: Vec4,
}

impl Hull {
    pub(super) fn triangle([a,b,c]: [Vec3; 3], epsilon: f32) -> Self {
        let diagonal = |p: Vec3| (p.x + p.y) + p.z;
        let min = a.min(b).min(c) - Vec3::splat(epsilon);
        let max = a.max(b).max(c) + Vec3::splat(epsilon);
        let margin = epsilon * 3.0_f32.sqrt();
        Self {
            lo: min.extend(diagonal(a).min(diagonal(b)).min(diagonal(c)) - margin),
            hi: max.extend(diagonal(a).max(diagonal(b)).max(diagonal(c)) + margin),
        }
    }

    fn extend(&mut self, other: Self) {
        self.lo = self.lo.min(other.lo);
        self.hi = self.hi.max(other.hi);
    }

    fn split_axis(self) -> usize {
        let [x,y,z,_] = (self.hi-self.lo).to_array();
        if x > y { if x > z { 0 } else { 2 } } else if y > z { 1 } else { 2 }
    }

    fn overlaps(self, other: Self) -> bool {
        (self.lo.cmple(other.hi) & other.lo.cmple(self.hi)).all()
    }

    fn ray(self, p: Vec3) -> bool {
        self.hi[0] >= p.x && self.hi[1] >= p.y && self.lo[1] <= p.y
            && self.hi[2] >= p.z && self.lo[2] <= p.z
            && self.hi[3] >= (p.x + p.y) + p.z
    }
}

#[derive(Clone,Copy)]
struct Branch {
    bounds: Hull,
    children: [u32; WIDTH],
}

fn branch_count(n: usize) -> usize { (n + WIDTH - 3) / (WIDTH - 1) }

pub(super) struct Tree {
    branches: Vec<Branch>,
    leaves: usize,
}

struct Level {
    count: usize,
    stride: usize,
    expanded: usize,
}

impl Level {
    fn leaf_index(&self, per_child: usize, i: usize) -> usize {
        let min = i * per_child;
        if min <= self.expanded { min }
        else if per_child > 1 { self.count - (self.stride / per_child - i) * (per_child / WIDTH) }
        else { self.expanded }
    }
}

#[derive(Clone,Copy)]
struct LeafOrder {
    upper: [f32;3],
    id: u32,
}

// Move the projections with their IDs so repeated nth partitions read the
// sort keys consecutively instead of chasing IDs into the hull buffer.
fn partition_nth<const AXIS: usize>(ids: &mut [LeafOrder], mut begin: usize, mut end: usize, n: usize) {
    while end - begin > 3 {
        let a = ids[begin].upper[AXIS];
        let b = ids[(begin+end)/2].upper[AXIS];
        let c = ids[end-1].upper[AXIS];
        let pivot = if b < a {
            if c < b { b } else if c < a { c } else { a }
        } else if c < b {
            if c < a { a } else { c }
        } else { b };
        let (mut i, mut j) = (begin, end);
        loop {
            while ids[i].upper[AXIS] < pivot { i += 1; }
            j -= 1;
            while pivot < ids[j].upper[AXIS] { j -= 1; }
            if i >= j { break; }
            let value = ids[i];
            ids[i] = ids[j];
            ids[j] = value;
            i += 1;
        }
        if i <= n { begin = i; } else { end = i; }
    }
    for i in begin + 1..end {
        let value = ids[i];
        let mut j = i;
        while j > begin && value.upper[AXIS] < ids[j - 1].upper[AXIS] {
            ids[j] = ids[j - 1];
            j -= 1;
        }
        ids[j] = value;
    }
}

impl Tree {
    pub(super) fn new(ids: Vec<u32>, hulls: &[Hull]) -> Self {
        let leaves = ids.len();
        if leaves == 0 { return Self { branches: Vec::new(),leaves }; }
        let mut branches = vec![Branch { bounds:hulls[ids[0] as usize],children:[END;WIDTH] };branch_count(leaves).max(1)];
        let mut stride = WIDTH;
        while stride < leaves { stride *= WIDTH; }
        let remain = leaves.saturating_sub(stride / WIDTH);
        let level = Level { count: leaves, stride, expanded: remain + remain.div_ceil(WIDTH - 1) };
        let mut ordered: Vec<_> = ids.into_iter().map(|id| LeafOrder {
            upper:hulls[id as usize].hi.truncate().to_array(),id,
        }).collect();
        Self::divide(&mut branches,0,&mut ordered,hulls,&level,stride,0,0);
        Self { branches,leaves }
    }

    fn divide(branches: &mut [Branch], slot: usize, ids: &mut [LeafOrder], hulls: &[Hull],
        level: &Level, width: usize, column: usize, base: usize)
    {
        let mut bounds = hulls[ids[0].id as usize];
        for leaf in &ids[1..] { bounds.extend(hulls[leaf.id as usize]); }
        let (parent,mut branches) = branches.split_first_mut().unwrap();
        parent.bounds = bounds;
        if ids.len() == 1 {
            parent.children[0] = ids[0].id;
            return;
        }
        let next_width = width / WIDTH;
        let mut splits = [0; WIDTH + 1];
        splits[WIDTH] = ids.len();
        for (i, s) in splits.iter_mut().enumerate().take(WIDTH).skip(1) {
            *s = level.leaf_index(next_width, column * WIDTH + i) - base;
        }
        let axis = bounds.split_axis();
        for i in 0..WIDTH - 1 {
            if splits[i] == ids.len() { break; }
            match axis {
                0 => partition_nth::<0>(ids,splits[i],ids.len(),splits[i+1]),
                1 => partition_nth::<1>(ids,splits[i],ids.len(),splits[i+1]),
                _ => partition_nth::<2>(ids,splits[i],ids.len(),splits[i+1]),
            }
        }
        let parallel = ids.len() > 16_384;
        let mut next_slot = slot+1;
        let mut ids = ids;
        let jobs: [_; WIDTH] = std::array::from_fn(|i| {
            let start = splits[i];
            let count = splits[i+1]-start;
            let (child,rest) = std::mem::take(&mut ids).split_at_mut(count);
            ids = rest;
            if count < 2 {
                parent.children[i] = child.first().map_or(END,|leaf| leaf.id);
                return None;
            }
            let count = branch_count(count);
            let (nodes,rest) = std::mem::take(&mut branches).split_at_mut(count);
            branches = rest;
            let slot = next_slot;
            next_slot += count;
            parent.children[i] = Self::branch_id(slot);
            Some((nodes,slot,child,column*WIDTH+i,base+start))
        });
        let build = |job| {
            if let Some((nodes,slot,child,col,start)) = job {
                Self::divide(nodes,slot,child,hulls,level,next_width,col,start);
            }
        };
        if parallel { jobs.into_par_iter().for_each(build); }
        else { jobs.into_iter().for_each(build); }
    }

    fn branch_id(i: usize) -> u32 { !(i as u32 + 1) }
    fn branch(&self, id: u32) -> &Branch { &self.branches[(!id - 1) as usize] }
    fn is_branch(id: u32) -> bool { id & (1 << 31) != 0 }

    fn bounds(&self, id: u32, hulls: &[Hull]) -> Hull {
        if Self::is_branch(id) { self.branch(id).bounds } else { hulls[id as usize] }
    }

    fn children(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        self.branch(id).children.iter().copied().take_while(|&i| i != END)
    }

    pub(super) fn pairs(&self, other: &Self, hulls: &[Hull]) -> Vec<Vec<[u32;2]>> {
        if self.branches.is_empty() || other.branches.is_empty() { return Vec::new(); }
        let root = Self::branch_id(0);
        let other_root = Self::branch_id(0);
        if !self.branches[0].bounds.overlaps(other.branches[0].bounds) { return Vec::new(); }
        let collect = |node| {
            let mut pairs = Vec::new();
            self.overlap(node, other, other_root, hulls, &mut pairs);
            pairs.reverse();
            pairs
        };
        if self.leaves > PARALLEL_OVERLAP {
            let children = &self.branches[0].children;
            let len = children.iter().position(|&i| i == END).unwrap_or(WIDTH);
            children[..len].par_iter().map(|&id| collect(id)).collect()
        } else { vec![collect(root)] }
    }

    fn overlap(&self, a: u32, other: &Self, b: u32, hulls: &[Hull], pairs: &mut Vec<[u32;2]>) {
        if !self.bounds(a, hulls).overlaps(other.bounds(b, hulls)) { return; }
        if Self::is_branch(a) {
            for child in self.children(a) { self.overlap(child, other, b, hulls, pairs); }
        } else if Self::is_branch(b) {
            for child in other.children(b) { self.overlap(a, other, child, hulls, pairs); }
        } else if a != b { pairs.push([a,b]); }
    }

    pub(super) fn nearest_2d(&self, p: Vec2, direction: Vec2, hulls: &[Hull], limit: f32,
        hit: impl Fn(usize) -> Option<f32>) -> Option<(f32,usize)>
    {
        fn visit(tree: &Tree, node: u32, hulls: &[Hull], p: Vec2, dir: Vec2, best: &mut (f32,usize),
            hit: &impl Fn(usize) -> Option<f32>)
        {
            let hull = tree.bounds(node,hulls);
            let mut near = 0.0_f32;
            let mut far = best.0;
            for i in 0..2 {
                if dir[i] == 0.0 {
                    if p[i] < hull.lo[i] || p[i] > hull.hi[i] { return; }
                } else {
                    let a = (hull.lo[i]-p[i])/dir[i];
                    let b = (hull.hi[i]-p[i])/dir[i];
                    near = near.max(a.min(b));
                    far = far.min(a.max(b));
                }
            }
            if near > far || near >= best.0 { return; }
            if Tree::is_branch(node) {
                let children = tree.branch(node).children;
                let count = children.iter().position(|&e| e == END).unwrap_or(WIDTH);
                if dir.extend(0.0)[hull.split_axis()] > 0.0 {
                    for &child in &children[..count] { visit(tree,child,hulls,p,dir,best,hit); }
                } else {
                    for &child in children[..count].iter().rev() { visit(tree,child,hulls,p,dir,best,hit); }
                }
            } else if let Some(t) = hit(node as usize) && t < best.0 {
                *best = (t,node as usize);
            }
        }
        if self.branches.is_empty() { return None; }
        let mut best = (limit,usize::MAX);
        visit(self,Self::branch_id(0),hulls,p,direction,&mut best,&hit);
        (best.1 != usize::MAX).then_some(best)
    }

    pub(super) fn ray(&self, p: Vec3, hulls: &[Hull], mut hit: impl FnMut(usize)) {
        fn visit(tree: &Tree, node: u32, p: Vec3, hulls: &[Hull], hit: &mut impl FnMut(usize)) {
            if !tree.bounds(node, hulls).ray(p) { return; }
            if Tree::is_branch(node) {
                for child in tree.children(node) { visit(tree, child, p, hulls, hit); }
            } else { hit(node as usize); }
        }
        if !self.branches.is_empty() { visit(self, Self::branch_id(0), p, hulls, &mut hit); }
    }
}
