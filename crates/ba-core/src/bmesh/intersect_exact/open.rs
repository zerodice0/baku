use super::{Action, Arrangement, Edge, bounds::{Bounds, Tree}, cells::inside, exact, key, nary};
use glam::{DVec3, Vec3};
use rustc_hash::FxHashMap;

struct Fragment {
    verts: [usize; 3],
    shape: usize,
    vertices: [DVec3; 3],
}

impl Fragment {
    fn origin(&self) -> Vec3 {
        let [a, b, c] = self.vertices;
        (a / 3.0 + b / 3.0 + c / 3.0 + (b - a).cross(c - a).normalize_or_zero() * 1e-5).as_vec3()
    }

    fn hit_parity(&self, origin: Vec3, direction: Vec3) -> i32 {
        let [a, b, c] = self.vertices.map(|v| v.as_vec3());
        let ab = b - a;
        let ac = c - a;
        let p = direction.cross(ac);
        let det = ab.dot(p);
        if det == 0.0 { return 0; }
        let inv = det.recip();
        let s = origin - a;
        let u = s.dot(p) * inv;
        if u < -f32::EPSILON || u > 1.0 + f32::EPSILON { return 0; }
        let q = s.cross(ab);
        let v = direction.dot(q) * inv;
        if v < -f32::EPSILON || u + v > 1.0 + f32::EPSILON || ac.dot(q) * inv < 0.0 { return 0; }
        exact::orient3d(self.vertices, origin.as_dvec3())
    }
}

fn selected_triangles(
    fragments: &[Fragment],
    vertex_ids: &[usize],
    holes: bool,
    select: impl FnMut(usize) -> Option<bool>,
) -> Vec<Option<bool>> {
    if holes { return (0..fragments.len()).map(select).collect(); }
    let mut select = select;
    let mut radial = FxHashMap::<Edge, [(usize, usize); 2]>::default();
    let mut adjacency = vec![[usize::MAX; 3]; fragments.len()];
    const NON_MANIFOLD: usize = usize::MAX;
    for (i, frag) in fragments.iter().enumerate() {
        let ids = frag.verts.map(|v| vertex_ids[v]);
        for j in 0..3 {
            let [a,b] = [ids[j],ids[(j+1)%3]];
            radial.entry(key(a,b)).and_modify(|r| {
                if r[1].0 != NON_MANIFOLD { r[0].0 = NON_MANIFOLD; }
                else { r[1] = (i,j); }
            }).or_insert([(i,j),(NON_MANIFOLD,0)]);
        }
    }
    for (_,[(a,e),(b,f)]) in radial {
        if a == NON_MANIFOLD || b == NON_MANIFOLD { continue; }
        adjacency[a][e] = b;
        adjacency[b][f] = a;
    }
    let mut seen = vec![false; fragments.len()];
    let mut keep = vec![None; fragments.len()];
    let mut stack = Vec::new();
    let mut patch = Vec::new();
    for i in 0..fragments.len() {
        if seen[i] { continue; }
        patch.clear();
        stack.push(i);
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i],true) { continue; }
            patch.push(i);
            stack.extend(adjacency[i].iter().copied().filter(|&j| j != NON_MANIFOLD && !seen[j]));
        }
        if let Some(reverse) = select(patch[patch.len()/2]) {
            for &j in &patch { keep[j] = Some(reverse); }
        }
    }
    keep
}

pub(super) fn classify(
    a: &Arrangement,
    tris: &[nary::Tri],
    action: Action,
    holes: bool,
) -> (Vec<bool>, Vec<bool>) {
    let vertices: Vec<_> = a.points.iter().map(exact::Point::to_double).collect();
    let vertex_ids: Vec<_> = (0..a.points.len()).collect();
    let fragments: Vec<_> = tris.iter()
        .map(|t| Fragment { verts: t.verts, shape: a.shape[t.face], vertices: t.verts.map(|v| vertices[v]) })
        .collect();
    let padding = Vec3::splat(f32::EPSILON);
    let tree = Tree::new(fragments.iter().map(|f| {
        let Bounds {lo,hi} = Bounds::triangle(f.vertices.map(|v| v.as_vec3()));
        Bounds {lo:lo-padding,hi:hi+padding}
    }).collect());
    let [r,s,t] = [0.9987025295199663_f32,0.04993512647599832,0.009987025295199663];
    let directions = [Vec3::new(r,s,t),Vec3::new(t,r,s),Vec3::new(s,t,r)];
    let mut hits = vec![0u8; a.shapes];
    let mut winding = vec![0; a.shapes];
    let mut candidates = Vec::new();
    let selected = selected_triangles(&fragments,&vertex_ids,holes,|i| {
        let frag = &fragments[i];
        let origin = frag.origin();
        hits.fill(0);
        for dir in directions.into_iter().flat_map(|d| [d,-d]) {
            winding.fill(0);
            tree.ray(origin,dir.as_dvec3(),&mut candidates);
            for &j in &candidates {
                let other = &fragments[j];
                if other.shape != frag.shape { winding[other.shape] += other.hit_parity(origin,dir); }
            }
            for (hit,&count) in hits.iter_mut().zip(&winding) { *hit += u8::from(count>0); }
        }
        let threshold = if matches!(action,Action::Intersect)
            || matches!(action,Action::Difference) && frag.shape!=0 {3} else {1};
        for (w,&hit) in winding.iter_mut().zip(&hits) { *w = i32::from(hit>=threshold); }
        let above = inside(action,&winding);
        winding[frag.shape] = 1;
        (above != inside(action,&winding)).then_some(matches!(action,Action::Difference)&&frag.shape!=0)
    });
    let keep = selected.iter().map(Option::is_some).collect();
    let flip = selected.iter().map(|&s| s == Some(true)).collect();
    (keep, flip)
}
