use glam::Vec2;

/// UV loops share a location only at the same mesh vertex; edges additionally
/// need both UV endpoints to match on the same mesh edge.
pub struct EditorTopology {
    pub face: Vec<usize>,
    pub next: Vec<usize>,
    pub prev: Vec<usize>,
    pub vertex: Vec<usize>,
    pub edge: Vec<usize>,
    pub shared_vertex: Vec<usize>,
    pub shared_edge: Vec<usize>,
    pub vertex_rep: Vec<usize>,
    pub edge_rep: Vec<usize>,
    pub vertex_next: Vec<usize>,
    pub edge_next: Vec<usize>,
    pub island: Vec<usize>,
}

pub const NONE: usize = usize::MAX;

fn classes<const N: usize>(raw: &[i32], count: usize, face: &[usize], visible: &[bool], key: impl Fn(usize) -> [u32; N]) -> (Vec<usize>, Vec<usize>, Vec<usize>, Vec<usize>) {
    let mut groups = vec![NONE; raw.len()];
    let mut heads = vec![NONE; count];
    let mut links = vec![NONE; raw.len()];
    for (i, &r) in raw.iter().enumerate().rev() {
        if visible[face[i]] {
            let r = r as usize;
            links[i] = heads[r];
            heads[r] = i;
        }
    }
    let mut reps = Vec::new();
    let mut next = vec![NONE; raw.len()];
    let mut by_key = Vec::new();
    for &head in &heads {
        if head == NONE { continue; }
        if links[head] == NONE {
            groups[head] = reps.len();
            reps.push(head);
            continue;
        }
        by_key.clear();
        let mut i = head;
        while i != NONE { by_key.push((key(i), i)); i = links[i]; }
        by_key.sort_unstable();
        for items in by_key.chunk_by(|a, b| a.0 == b.0) {
            let group = reps.len();
            reps.push(items[0].1);
            for &(_, i) in items { groups[i] = group; }
            for pair in items.windows(2) { next[pair[0].1] = pair[1].1; }
        }
    }
    (groups, reps, next, links)
}

impl EditorTopology {
    pub fn new(offsets: &[i32], verts: &[i32], edges: &[i32], counts: [usize; 2], uv: &[Vec2], visible: &[bool]) -> Self {
        let mut face = Vec::with_capacity(uv.len());
        let mut next = Vec::with_capacity(uv.len());
        let mut prev = Vec::with_capacity(uv.len());
        for (f, pair) in offsets.windows(2).enumerate() {
            let (a, b) = (pair[0] as usize, pair[1] as usize);
            for i in a..b {
                face.push(f);
                next.push(if i + 1 == b { a } else { i + 1 });
                prev.push(if i == a { b - 1 } else { i - 1 });
            }
        }
        let coord = |i: usize| uv[i].to_array().map(|n| if n == 0. { 0 } else { n.to_bits() });
        let (vertex, vertex_rep, vertex_next, shared_vertex) = classes(verts, counts[0], &face, visible, coord);
        let (edge, edge_rep, edge_next, shared_edge) = classes(edges, counts[1], &face, visible, |i| {
            let j = next[i];
            let (a, b) = if verts[i] <= verts[j] { (coord(i), coord(j)) } else { (coord(j), coord(i)) };
            [a[0], a[1], b[0], b[1]]
        });
        let mut island: Vec<_> = (0..visible.len()).collect();
        for (i, &j) in edge_next.iter().enumerate() {
            if j != NONE {
                let a = root(&mut island, face[i]);
                let b = root(&mut island, face[j]);
                island[a.max(b)] = a.min(b);
            }
        }
        for f in 0..island.len() { island[f] = root(&mut island, f); }
        Self { face, next, prev, vertex, edge, shared_vertex, shared_edge, vertex_rep, edge_rep, vertex_next, edge_next, island }
    }

    pub fn equivalent_vertex(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        chain(&self.vertex_next, self.vertex_rep[self.vertex[i]])
    }

    pub fn equivalent_edge(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        chain(&self.edge_next, self.edge_rep[self.edge[i]])
    }
}

pub fn chain(links: &[usize], head: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors((head != NONE).then_some(head), |&i| {
        let j = links[i]; (j != NONE).then_some(j)
    })
}

fn root(parent: &mut [usize], mut n: usize) -> usize {
    while parent[n] != n {
        parent[n] = parent[parent[n]];
        n = parent[n];
    }
    n
}
