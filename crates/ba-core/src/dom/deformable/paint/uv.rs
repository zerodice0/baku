use glam::Vec2;
use std::collections::HashMap;

const NONE: usize = usize::MAX;
const AROUND: [[i32; 2]; 8] = [[1,0],[1,1],[0,1],[-1,1],[-1,0],[-1,-1],[0,-1],[1,-1]];

fn edge(verts: [i32; 3], i: usize) -> (i32, i32) {
    let [a,b] = [verts[i], verts[(i+1)%3]];
    (a.min(b), b.max(a))
}

/// Find the first other mesh triangle across each edge, regardless of its UV island.
pub(super) fn triangle_links(tris: &[[usize; 3]], corners: &[i32]) -> Vec<[Option<(usize, usize)>; 3]> {
    let mut by_edge = HashMap::<_, [(usize, usize); 2]>::new();
    for (t, tri) in tris.iter().enumerate() {
        let ids = tri.map(|p| corners[p]);
        for i in 0..3 {
            let pair = by_edge.entry(edge(ids, i)).or_insert([(NONE, 0); 2]);
            if let Some(slot) = pair.iter_mut().find(|s| s.0 == NONE) { *slot = (t, i); }
        }
    }
    tris.iter().enumerate().map(|(t, tri)| {
        let ids = tri.map(|p| corners[p]);
        std::array::from_fn(|i| by_edge[&edge(ids, i)].iter().copied().find(|&(n, _)| n != NONE && n != t))
    }).collect()
}

#[derive(Clone, Copy)]
enum Neighbor { Missing, Boundary, Pixel(usize) }

struct Atlas<'a> {
    size: usize,
    triangles: &'a [[usize; 3]],
    triangle_links: &'a [[Option<(usize, usize)>; 3]],
    corners: &'a [i32],
    uv: &'a [[f32; 2]],
    pixel_tri: &'a [usize],
    margin: &'a [usize],
}

fn segment_parameter(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let e = b - a;
    if e == Vec2::ZERO { 0. } else { ((p - a).dot(e) / e.length_squared()).clamp(0., 1.) }
}

impl Atlas<'_> {
    fn index(&self, [x, y]: [i32; 2]) -> Option<usize> {
        (x >= 0 && y >= 0 && (x as usize) < self.size && (y as usize) < self.size)
            .then(|| x as usize + self.size * y as usize)
    }

    fn center(&self, pixel: usize) -> Vec2 {
        Vec2::new((pixel % self.size) as f32 + 0.5, (pixel / self.size) as f32 + 0.5) / self.size as f32
    }

    fn walk(&self, origin: usize, tri: usize, entry: Option<usize>, p: Vec2, depth: u8, best: &mut (Neighbor, f32)) {
        let pts = self.triangles[tri].map(|i| Vec2::from_array(self.uv[i]));
        for i in 0..3 {
            if entry == Some(i) { continue; }
            let [a,b,c] = [pts[i], pts[(i+1)%3], pts[(i+2)%3]];
            let d = (b-a).perp_dot(c-a);
            if d == 0. { continue; }
            let side = (b-a).perp_dot(p-a);
            let cross = entry.is_none() || (side != 0. && d.is_sign_positive() != side.is_sign_positive());
            if !cross && side != 0. { continue; }
            let Some((t, j)) = self.triangle_links[tri][i] else {
                if !matches!(best.0, Neighbor::Pixel(_)) { best.0 = Neighbor::Boundary; }
                continue;
            };
            let mut target = [self.triangles[t][j], self.triangles[t][(j+1)%3]];
            if self.corners[target[0]] != self.corners[self.triangles[tri][i]] { target.swap(0, 1); }
            let [ta,tb] = target.map(|idx| Vec2::from_array(self.uv[idx]));
            if ta == a && tb == b {
                if depth > 0 && cross { self.walk(origin, t, Some(j), p, depth-1, best); }
                continue;
            }
            let lambda = segment_parameter(p,a,b);
            let dist = p.distance_squared(a.lerp(b,lambda));
            if matches!(best.0, Neighbor::Pixel(_)) && dist >= best.1 { continue; }
            let xy = (ta.lerp(tb,lambda)*self.size as f32).floor().as_ivec2().to_array();
            let Some(mut pixel) = self.index(xy) else {
                if matches!(best.0, Neighbor::Missing) { best.0 = Neighbor::Boundary; }
                continue;
            };
            if self.margin[pixel] != NONE { pixel = self.margin[pixel]; }
            if pixel == origin || self.pixel_tri[pixel] == NONE { continue; }
            if self.pixel_tri[pixel] != t {
                let tri = self.triangles[self.pixel_tri[pixel]].map(|i| Vec2::from_array(self.uv[i]));
                let center = self.center(pixel);
                let threshold = (0.7/self.size as f32).powi(2);
                if (0..3).all(|i| {
                    let (a,b) = (tri[i],tri[(i+1)%3]);
                    center.distance_squared(a.lerp(b,segment_parameter(center,a,b))) > threshold
                }) { continue; }
            }
            *best = (Neighbor::Pixel(pixel), dist);
        }
    }

    fn neighbor(&self, origin: usize, xy: [i32; 2]) -> Neighbor {
        let Some(index) = self.index(xy) else { return Neighbor::Boundary; };
        if self.pixel_tri[index] != NONE && self.margin[index] == NONE { return Neighbor::Pixel(index); }
        let mut best = (Neighbor::Missing, 1.);
        self.walk(origin, self.pixel_tri[origin], None, self.center(index), 5, &mut best);
        best.0
    }
}

pub(super) fn adjacency(
    size: usize, tris: &[[usize; 3]], corners: &[i32], uv: &[[f32; 2]],
    pixel_tri: &[usize], margin: &[usize], sample: &[usize], n: usize,
) -> (Vec<usize>, Vec<usize>, Vec<bool>) {
    let triangle_links = triangle_links(tris, corners);
    let atlas = Atlas { size, triangles: tris, triangle_links: &triangle_links, corners, uv, pixel_tri, margin };
    let mut edges = Vec::with_capacity(n.saturating_mul(8));
    let mut offsets = Vec::with_capacity(n+1);
    let mut boundary = vec![false; n];
    for (p,&i) in sample.iter().enumerate() {
        if i == NONE { continue; }
        let start = edges.len();
        offsets.push(start);
        let (x, y) = ((p%size) as i32, (p/size) as i32);
        for [dx,dy] in AROUND {
            match atlas.neighbor(p, [x+dx,y+dy]) {
                Neighbor::Pixel(q) if q != p && !edges[start..].contains(&sample[q]) => edges.push(sample[q]),
                Neighbor::Boundary => boundary[i] = true,
                _ => {}
            }
        }
    }
    offsets.push(edges.len());

    // Island margin pixels read their neighbors but do not feed back into the island.
    let mut reversed = Vec::new();
    for (p,&i) in sample.iter().enumerate() {
        if i == NONE || margin[p] != NONE { continue; }
        for &j in &edges[offsets[i]..offsets[i+1]] {
            if !edges[offsets[j]..offsets[j+1]].contains(&i) { reversed.push((j,i)); }
        }
    }
    if !reversed.is_empty() {
        reversed.sort_by_key(|&(target,_)| target);
        let mut reverse = reversed.into_iter().peekable();
        let mut combined = Vec::with_capacity(edges.len() + reverse.len());
        let mut old_start = 0;
        for i in 0..n {
            let old_end = offsets[i+1];
            offsets[i] = combined.len();
            combined.extend_from_slice(&edges[old_start..old_end]);
            while reverse.peek().is_some_and(|&(target,_)| target == i) {
                combined.push(reverse.next().unwrap().1);
            }
            old_start = old_end;
        }
        offsets[n] = combined.len();
        edges = combined;
    }
    (edges, offsets, boundary)
}
