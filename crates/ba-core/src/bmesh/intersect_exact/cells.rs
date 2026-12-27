use super::*;
use glam::DVec3;
use num_traits::Zero;

#[derive(Clone, Copy, PartialEq)]
struct Side(usize);

impl Side {
    fn new(face:usize,reversed:bool) -> Self { Self(2*face+usize::from(reversed)) }
    fn face(self) -> usize { self.0/2 }
    fn reversed(self) -> bool { self.0&1 != 0 }
    fn after(self) -> usize { self.0 }
    fn before(self) -> usize { self.0^1 }
}

/// One bucket per smaller endpoint. The transient lists store one index
/// per triangle side, not an entry in a hash table for each geometric edge.
struct EdgeSides<'a> {
    tris: &'a [nary::Tri],
    heads: Vec<AtomicUsize>,
    next: Vec<usize>,
}

impl<'a> EdgeSides<'a> {
    fn new(tris: &'a [nary::Tri], npoints: usize, valid: &[bool]) -> Self {
        let heads: Vec<_> = (0..npoints).map(|_| AtomicUsize::new(IGNORE)).collect();
        let mut next = vec![IGNORE;3*tris.len()];
        let write = |(f,row): (usize,&mut [usize])| {
            if !valid[f] { return; }
            let tri = &tris[f];
            for (i,to) in row.iter_mut().enumerate() {
                let (a,b) = (tri.verts[i],tri.verts[(i+1)%3]);
                if a != b {
                    *to = heads[a.min(b)].swap(3*f+i,Relaxed);
                }
            }
        };
        if tris.len()>=32_768 {
            next.par_chunks_mut(3).enumerate().for_each(write);
        } else {
            next.chunks_mut(3).enumerate().for_each(write);
        }
        Self {tris,heads,next}
    }

    fn endpoints(&self, i: usize) -> (usize,usize) {
        let verts = self.tris[i/3].verts;
        (verts[i%3],verts[(i+1)%3])
    }

    fn side(&self, i: usize) -> Side {
        let (a,b) = self.endpoints(i);
        Side::new(i/3,a>b)
    }

    fn bucket(&self, v: usize) -> impl Iterator<Item=usize> + '_ {
        let mut i = self.heads[v].load(Relaxed);
        std::iter::from_fn(move || {
            if i == IGNORE { return None; }
            let out = i;
            i = self.next[i];
            Some(out)
        })
    }

    fn upper(&self, i: usize) -> usize {
        let (a,b) = self.endpoints(i);
        a.max(b)
    }

    fn first_face(&self,[lo,hi]: Edge) -> Option<usize> {
        self.bucket(lo).filter(|&i| self.upper(i)==hi).min().map(|i| i/3)
    }

    fn sides(&self,[lo,hi]: Edge) -> Vec<Side> {
        let mut row: Vec<_> = self.bucket(lo).filter(|&i| self.upper(i)==hi).collect();
        row.sort_unstable();
        row.into_iter().map(|i|self.side(i)).collect()
    }

    fn sectors(
        &self, points: &[Point], cells: &Groups, components: &Groups,
    ) -> Result<(),()> {
        type Bucket = (Vec<(usize,usize)>,Vec<(Side,[exact::Int;2])>);
        let visit = |(edges,radial): &mut Bucket, lo| {
            edges.clear();
            edges.extend(self.bucket(lo).map(|i| (self.upper(i),i)));
            // Directed sides of an edge must be in source order, even
            // though bucket insertion and sector linking are concurrent.
            edges.sort_unstable();
            for sides in edges.chunk_by(|a,b| a.0==b.0) {
                if let [(_,p),(_,q)] = sides {
                    let (p,q) = (self.side(*p),self.side(*q));
                    if p.reversed()==q.reversed() { return Err(()); }
                    components.join_shared(p.face(),q.face());
                    cells.join_shared(p.after(),q.before());
                    cells.join_shared(q.after(),p.before());
                    continue;
                }
                let hi = sides[0].0;
                let sides = || sides.iter().map(|&(_,i)| self.side(i));
                if sides().filter(|s|s.reversed()).count()*2!=sides().count() {
                    return Err(());
                }
                let first = sides().next().unwrap();
                let endpoints = [lo,hi].map(|v|&points[v]);
                let reference = Triangle::new(self.tris[first.face()].verts,points).unwrap();
                radial.clear();
                radial.extend(sides().map(|s| {
                    let tri = Triangle::new(self.tris[s.face()].verts,points).unwrap();
                    components.join_shared(first.face(),s.face());
                    (s,tri.radial_coordinates(endpoints,&reference,s.reversed(),points))
                }));
                radial.sort_unstable_by(|(s,a),(t,b)| {
                    let signed = |s: &Side| if s.reversed() {-(s.face() as i64)} else {s.face() as i64};
                    exact::radial_compare(a,b).then_with(|| signed(s).cmp(&signed(t)))
                });
                for ((p,_),(q,_)) in radial.iter().zip(radial.iter().cycle().skip(1)).take(radial.len()) {
                    cells.join_shared(p.after(),q.before());
                }
            }
            Ok(())
        };
        if self.tris.len()>=32_768 {
            (0..self.heads.len()).into_par_iter().try_for_each_init(Bucket::default,visit)
        } else {
            let mut work = Bucket::default();
            (0..self.heads.len()).try_for_each(|v|visit(&mut work,v))
        }
    }
}

use super::Groups;

pub(super) fn inside(action: Action, winding: &[i32]) -> bool {
    match action {
        Action::Intersect => winding.iter().all(|&w| w != 0),
        Action::Union => winding.iter().any(|&w| w != 0),
        Action::Difference => winding[0] != 0 && winding[1..].iter().all(|&w| w <= 0),
        Action::Knife { .. } => unreachable!(),
    }
}

pub(super) fn classify(
    a: &Arrangement,
    tris: &[nary::Tri],
    action: Action,
    hole_tolerant: bool,
) -> (Vec<bool>, Vec<bool>, Vec<usize>) {
    let mut perf = exact::BooleanTrace::start();
    let n = tris.len();
    let mut keep = vec![false; n];
    let mut flip = vec![false; n];
    let shape = |f: usize| a.shape[tris[f].face];
    let valid: Vec<_> = tris.iter().map(|t| !t.split || Triangle::new(t.verts,&a.points).is_some()).collect();
    let edge_sides = EdgeSides::new(tris,a.points.len(),&valid);
    perf.phase("exact cell edges");
    // The two oriented sides of each triangle are linked through radial
    // sectors. Components that touch only at a vertex remain separate here.
    let mut cells = Groups::new(n * 2);
    let mut components = Groups::new(n);
    let sample = |f: usize| Triangle::new(tris[f].verts,&a.points).unwrap();
    if edge_sides.sectors(&a.points,&cells,&components).is_err() {
        drop((edge_sides,cells,components));
        let (keep,flip) = open::classify(a,tris,action,hole_tolerant);
        return (keep,flip,Vec::new());
    }

    perf.phase("exact cell sectors");
    let topology = CellTopology { points: &a.points, tris, valid: &valid, edges: &edge_sides };
    let origin = topology.join_components(&mut cells, &mut components).map(|i| cells.find(i));
    perf.phase("exact cell components");
    drop(edge_sides);
    drop(components);
    let face_cells: Vec<_> = (0..n).map(|i| [cells.find(2*i), cells.find(2*i+1)]).collect();
    drop(cells);
    // Packed incidence lists for the cell graph. No per-cell allocation.
    let mut heads = vec![usize::MAX; 2*n];
    let mut next = vec![usize::MAX; 2*n];
    for (f, sides) in face_cells.iter().enumerate() {
        if !valid[f] { continue; }
        for (i, &cell) in sides.iter().enumerate() {
            let side = 2*f+i;
            next[side] = heads[cell];
            heads[cell] = side;
        }
    }
    let sheet = |cell: usize| {
        let first = heads[cell];
        if first == usize::MAX { return None; }
        let second = next[first];
        if second == usize::MAX || next[second] != usize::MAX || first/2 == second/2 { return None; }
        let mut a = tris[first/2].verts;
        let mut b = tris[second/2].verts;
        a.sort_unstable();
        b.sort_unstable();
        (a==b).then_some([first,second])
    };

    let mut output = vec![None; 2*n];
    let mut walk = Vec::<(usize, usize)>::new();
    let mut winding = exact::Winding::new(a.shapes);
    let delta = |side| if side & 1 == 0 {1} else {-1};
    let seeds = origin.into_iter().chain(face_cells.iter().zip(&valid)
        .filter_map(|(c,&valid)| valid.then_some(c[0])));
    for seed in seeds {
        if output[seed].is_some() { continue; }
        let first = heads[seed];
        if Some(seed) != origin {
            let tri = sample(first/2);
            let p = Point::centroid(tri.vertices.map(|v| &a.points[v]));
            a.cast(&mut winding, &p, &tri);
            if first & 1 == 1 { winding.positive.clone_from(&winding.negative); }
        }
        let w = &mut winding.positive;
        output[seed] = Some(inside(action, w));
        walk.push((first, usize::MAX));
        while let Some((side, back)) = walk.last_mut() {
            if *side == usize::MAX {
                if *back != usize::MAX { w[shape(*back / 2)] -= delta(*back); }
                walk.pop();
                continue;
            }
            let via = *side;
            let f = via / 2;
            *side = next[via];
            let other = face_cells[f][(via & 1) ^ 1];
            if output[other].is_none() {
                w[shape(f)] += delta(via);
                output[other] = Some(inside(action, w));
                walk.push((heads[other], via));
            }
        }
    }
    let mut extracted = vec![false; n];
    let mut stack = Vec::new();
    let mut sheets = Vec::new();
    for (f, &[above,below]) in face_cells.iter().enumerate() {
        if !valid[f] || extracted[f] { continue; }
        if sheet(above).is_none() && sheet(below).is_none() {
            let (above,below) = (output[above].unwrap(),output[below].unwrap());
            keep[f] = above != below;
            flip[f] = keep[f] && above;
            continue;
        }
        stack.clear();
        stack.push((f,false));
        extracted[f] = true;
        let mut outside = [false;2];
        for (initial, r) in outside.iter_mut().enumerate() {
            let mut side = 2*f + initial;
            loop {
                let cell = face_cells[side/2][side&1];
                let Some([x,y]) = sheet(cell) else { *r = output[cell].unwrap(); break; };
                let opposite = if x == side { y } else { x };
                let triangle = opposite/2;
                if std::mem::replace(&mut extracted[triangle],true) { *r = output[cell].unwrap(); break; }
                side = opposite ^ 1;
                stack.push((triangle,(side&1) != initial));
            }
        }
        if outside[0] == outside[1] { continue; }
        let want_flipped = outside[0];
        let selected = stack.iter().find(|&&(_,flip)| flip == want_flipped).map(|&(t,_)| t);
        let t = selected.unwrap_or(f);
        sheets.push(t);
        flip[t] = selected.is_none() && want_flipped;
    }
    (keep,flip,sheets)
}

struct CellTopology<'a> {
    points: &'a [Point],
    tris: &'a [nary::Tri],
    valid: &'a [bool],
    edges: &'a EdgeSides<'a>,
}

impl CellTopology<'_> {
    fn sector(&self, edge: Edge, point: &Point) -> Option<usize> {
        let sides = self.edges.sides(edge);
        let first = *sides.first()?;
        let endpoints = edge.map(|v| &self.points[v]);
        let sample = |f:usize| Triangle::new(self.tris[f].verts,self.points);
        let reference = sample(first.face())?;
        let mut target = reference.radial_point(endpoints,point,self.points);
        if target.iter().all(Zero::is_zero) {
            target[0] = if first.reversed() { 1 } else { -1 }.into();
        }
        let mut previous: Option<([exact::Int;2],Side)> = None;
        let mut last: Option<([exact::Int;2],Side)> = None;
        let compare = |(a,p): &([exact::Int;2],Side), (b,q): &([exact::Int;2],Side)| {
            let signed = |s: &Side| if s.reversed() { -(s.face() as i64) } else { s.face() as i64 };
            exact::radial_compare(a,b).then_with(|| signed(p).cmp(&signed(q)))
        };
        for side in sides {
            let tri = sample(side.face())?;
            let coords = tri.radial_coordinates(endpoints,&reference,side.reversed(),self.points);
            let item = (coords,side);
            if exact::radial_compare(&item.0,&target).is_le() {
                if previous.as_ref().is_none_or(|old| compare(old,&item).is_lt()) { previous = Some(item); }
            } else if last.as_ref().is_none_or(|old| compare(old,&item).is_lt()) { last = Some(item); }
        }
        previous.or(last).map(|(_,side)| side.after())
    }

    fn join_components(&self, cells: &mut Groups, components: &mut Groups) -> Option<usize> {
        let mut first_component = None;
        let mut multiple = false;
        let mut extreme: Option<usize> = None;
        let triangles = || self.tris.iter().enumerate().filter(|&(f,_)| self.valid[f]);
        for (f,tri) in triangles() {
            if !multiple {
                let root = components.find(f);
                multiple = *first_component.get_or_insert(root)!=root;
            }
            for &v in &tri.verts {
                if extreme.is_none_or(|at| self.points[at].cmp_axis(&self.points[v],0).is_lt()) { extreme = Some(v); }
            }
        }
        let extreme = extreme?;
        let edge_ends = |f, tri: &nary::Tri| {
            let v=tri.verts;
            [[v[0],v[1]],[v[1],v[2]],[v[2],v[0]]].into_iter().filter_map(move |[a,b]| {
                let e = key(a,b);
                (self.edges.first_face(e)==Some(f)).then_some(e)
            })
        };
        let extreme_sides = triangles().filter(|(_,tri)| tri.verts.contains(&extreme))
            .flat_map(|(f,tri)| edge_ends(f,tri)).filter_map(|[a,b]| {
            if a==extreme {Some(b)} else if b==extreme {Some(a)} else {None}
        });
        let other = exact::steepest_edge(&self.points[extreme],None,extreme_sides,self.points)?;
        let origin = self.sector(key(extreme,other),&self.points[extreme].translated_x())?;
        if !multiple { return Some(origin); }

        let mut roots = FxHashMap::default();
        let mut groups = Vec::<Vec<usize>>::new();
        let mut adjacency = vec![Vec::new(); self.points.len()];
        for (f,tri) in triangles() {
            let root = components.find(f);
            let i = *roots.entry(root).or_insert_with(|| { groups.push(Vec::new()); groups.len()-1 });
            groups[i].push(f);
            for [a,b] in edge_ends(f,tri) {
                adjacency[a].push(b);
                adjacency[b].push(a);
            }
        }
        let edge_at = |at: usize, towards| {
            exact::steepest_edge(&self.points[at],towards,adjacency[at].iter().copied(),self.points)
                .map(|other| key(at,other))
        };
        let ambient_at = |at| self.sector(edge_at(at,None)?, &self.points[at].translated_x());

        let vertices = |f: usize| self.tris[f].verts;
        let mut ambient = Vec::with_capacity(groups.len());
        let mut bounds = Vec::with_capacity(groups.len());
        for group in &groups {
            let mut at = vertices(group[0])[0];
            let (mut low, mut high) = (DVec3::splat(f64::INFINITY),DVec3::splat(f64::NEG_INFINITY));
            for v in group.iter().flat_map(|&f| vertices(f)) {
                let p = self.points[v].to_double();
                low = low.min(p);
                high = high.max(p);
                if self.points[at].cmp_axis(&self.points[v],0).is_lt() { at = v; }
            }
            ambient.push(ambient_at(at).unwrap_or(origin));
            bounds.push((low,high));
        }
        let less = |a: &[exact::Int;2], b: &[exact::Int;2]| &a[0]*&b[1] < &b[0]*&a[1];
        let mut containers = Vec::with_capacity(groups.len());
        for (i, group) in groups.iter().enumerate() {
            let point = vertices(group[0])[0];
            let p = &self.points[point];
            let mut container: Option<(usize,[exact::Int;2])> = None;
            for (j, other) in groups.iter().enumerate() {
                if i==j { continue; }
                let (lo,hi) = bounds[j];
                let (a,b) = bounds[i];
                if (a-hi).max_element()>1e-6 || (lo-b).max_element()>1e-6 { continue; }
                let mut near: Option<(usize,exact::NearestFeature,[exact::Int;2])> = None;
                for &f in other {
                    let (region, distance) = exact::nearest_triangle(p,vertices(f).map(|v| &self.points[v]));
                    if near.as_ref().is_none_or(|(_,_,old)| less(&distance,old)) {
                        near = Some((f,region,distance));
                    }
                }
                let Some((f, feature, distance)) = near else { continue; };
                let verts = vertices(f);
                let edge = match feature {
                    exact::NearestFeature::Vertex(k) => {
                        let v = if verts[k]==point { verts[(k+1)%3] } else { verts[k] };
                        edge_at(v,Some(p))
                    }
                    exact::NearestFeature::Edge(k) => Some(key(verts[k],verts[(k+1)%3])),
                    exact::NearestFeature::Face => Some(key(verts[0],verts[1])),
                };
                if let Some(cell) = edge.and_then(|e| self.sector(e,p))
                    && cells.find(cell) != cells.find(ambient[j])
                    && container.as_ref().is_none_or(|(_,old)| less(&distance,old))
                {
                    container = Some((cell,distance));
                }
            }
            containers.push(container.map(|(c,_)| c));
        }
        let mut outside = None;
        for (a, target) in ambient.into_iter().zip(containers) {
            if let Some(b) = target { cells.join(a,b); }
            else if let Some(b) = outside { cells.join(a,b); }
            else { outside = Some(a); }
        }
        Some(origin)
    }
}
