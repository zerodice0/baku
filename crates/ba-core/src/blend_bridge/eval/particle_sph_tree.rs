use super::{Alive, Particle};
use glam::Vec3;

/// Blender balances the point tree before applying the 512-neighbor limit.
/// Visiting its children in order also preserves the pressure sum's rounding.
pub(super) struct Tree {
    nodes: Vec<Node>,
    leaves: Vec<u32>,
}

#[derive(Clone, Copy)]
struct Node {
    min: Vec3,
    max: Vec3,
    children: [u32; 4],
}

const LEAF: u32 = 1 << 31;
const END: u32 = u32::MAX;
const PADDING: Vec3 = Vec3::splat(f32::EPSILON);

impl Tree {
    pub(super) fn new(rows: &[Particle]) -> Self {
        let mut leaves: Vec<_> = rows.iter().enumerate().filter_map(|(i,p)|
            (p.alive == Alive::Alive).then_some(i as u32)).collect();
        let mut nodes = Vec::with_capacity(leaves.len().div_ceil(3));
        if !leaves.is_empty() {
            let layout = Layout::new(leaves.len());
            let end = leaves.len();
            Self::build(rows, &mut leaves, &mut nodes, &layout, 0, 0, 0, end);
        }
        Self { nodes, leaves }
    }

    #[allow(clippy::too_many_arguments)]
    fn build(rows: &[Particle], leaves: &mut [u32], nodes: &mut Vec<Node>, layout: &Layout,
             level: usize, index: usize, begin: usize, end: usize) -> u32 {
        let (min, max) = leaves[begin..end].iter().fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(min,max), &i| {
                let p = rows[i as usize].position;
                (min.min(p-PADDING), max.max(p+PADDING))
            });
        let node = nodes.len();
        nodes.push(Node { min, max, children: [END; 4] });
        if end - begin == 1 {
            nodes[node].children[0] = LEAF | begin as u32;
            return node as u32;
        }
        let d = max-min;
        let axis = if d.x > d.y { if d.x > d.z { 0 } else { 2 } }
            else if d.y > d.z { 1 } else { 2 };
        let base = index * 4;
        let mut split = [begin, 0, 0, 0, end];
        for (n, slot) in split.iter_mut().enumerate().take(4).skip(1) {
            *slot = layout.boundary(level+1, base+n);
        }
        let key = |i: u32| rows[i as usize].position[axis] + f32::EPSILON;
        for n in 0..3 {
            if split[n] >= end { break; }
            partition_nth(leaves, split[n], end, split[n+1], key);
        }
        for n in 0..4 {
            let (a,b) = (split[n],split[n+1]);
            if a == b { break; }
            nodes[node].children[n] = if b-a == 1 { LEAF | a as u32 }
                else { Self::build(rows, leaves, nodes, layout, level+1, base+n, a, b) };
        }
        node as u32
    }

    pub(super) fn nearby(&self, rows: &[Particle], p: Vec3, radius: f32, mut visit: impl FnMut(usize, f32)) {
        let squared = radius * radius;
        if self.nodes.first().is_some_and(|node| distance(p, node.min, node.max) < squared) {
            self.walk(0, rows, p, squared, &mut visit);
        }
    }

    fn walk(&self, node: usize, rows: &[Particle], p: Vec3, radius: f32, visit: &mut impl FnMut(usize, f32)) {
        for &child in &self.nodes[node].children {
            if child == END { break; }
            if child & LEAF != 0 {
                let i = self.leaves[(child & !LEAF) as usize] as usize;
                let point = rows[i].position;
                let d = distance(p, point-PADDING, point+PADDING);
                if d < radius { visit(i, d); }
            } else {
                let i = child as usize;
                let node = &self.nodes[i];
                if distance(p, node.min, node.max) < radius {
                    self.walk(i, rows, p, radius, visit);
                }
            }
        }
    }
}

fn distance(p: Vec3, min: Vec3, max: Vec3) -> f32 {
    let d = p-p.max(min).min(max);
    d.x*d.x+d.y*d.y+d.z*d.z
}

struct Layout {
    per: [usize; 17],
    width: [usize; 17],
    leaves: usize,
    remain: usize,
}

impl Layout {
    fn new(leaves: usize) -> Self {
        let mut per = [0; 17];
        let mut width = [0; 17];
        per[0] = leaves.next_power_of_two();
        if per[0].trailing_zeros() % 2 != 0 { per[0] *= 2; }
        width[0] = 1;
        let mut level = 1;
        while per[level-1] > 1 {
            per[level] = per[level-1]/4;
            width[level] = width[level-1]*4;
            level += 1;
        }
        let remain = leaves-per[1];
        Self { per, width, leaves, remain: remain+remain.div_ceil(3) }
    }

    fn boundary(&self, level: usize, child: usize) -> usize {
        let min = child*self.per[level];
        if min <= self.remain { min }
        else if self.per[level+1] != 0 { self.leaves-(self.width[level]-child)*self.per[level+1] }
        else { self.remain }
    }
}

fn partition_nth(ids: &mut [u32], mut begin: usize, mut end: usize, n: usize, key: impl Fn(u32) -> f32) {
    while end-begin > 3 {
        let (lo, mid, hi) = (key(ids[begin]),key(ids[(begin+end)/2]),key(ids[end-1]));
        let pivot = if mid < lo { if hi < mid { mid } else if hi < lo { hi } else { lo } }
            else if hi < mid { if hi < lo { lo } else { hi } } else { mid };
        let (mut i, mut j) = (begin, end);
        let cut = loop {
            while key(ids[i]) < pivot { i += 1; }
            j -= 1;
            while pivot < key(ids[j]) { j -= 1; }
            if i >= j { break i; }
            ids.swap(i,j);
            i += 1;
        };
        if cut <= n { begin = cut; } else { end = cut; }
    }
    for i in begin..end {
        let leaf = ids[i];
        let value = key(leaf);
        let mut j = i;
        while j != begin && value < key(ids[j-1]) {
            ids[j] = ids[j-1];
            j -= 1;
        }
        ids[j] = leaf;
    }
}
