use super::*;
use spade::{ConstrainedDelaunayTriangulation, Point2, Triangulation};
use std::collections::BTreeMap;

pub(super) fn fill(curves: &Geo, groups: &[i32], ngons: bool, non_zero: bool, budget: &mut usize) -> Result<Geo> {
    let layout = curves.curves.as_ref().context("expected curves to fill")?;
    let mut by_group = BTreeMap::<_, Vec<_>>::new();
    for (i, &group) in groups.iter().enumerate() {
        let range = simzone_splines::spline_range(layout, i);
        if range.len() >= 3 { by_group.entry(group).or_default().push(&curves.positions[range]); }
    }
    let mut out = Geo { complete: curves.complete, ..Geo::default() };
    out.face_offsets.push(0);
    for contours in by_group.into_values() {
        let mut cdt = ConstrainedDelaunayTriangulation::<Point2<f64>>::new();
        let mut constraints = Vec::new();
        let mut original = Vec::new();
        for contour in contours {
            charge(budget, contour.len().saturating_mul(5))?;
            let xy = |p: [f32;3]| Point2::new(f64::from(p[0]), f64::from(p[1]));
            let first = cdt.insert(xy(contour[0]))?;
            let mut last = first;
            for &p in &contour[1..] {
                let v = cdt.insert(xy(p))?;
                constraints.push((last,v));
                last = v;
            }
            constraints.push((last,first));
        }
        for (a,b) in constraints {
            if a == b { continue; }
            let (p,q) = (cdt.vertex(a).position(),cdt.vertex(b).position());
            original.push((p,q));
            if !cdt.try_add_constraint(a,b).is_empty() { continue; }
            let splits = cdt.get_conflicting_edges_between_vertices(a,b).count();
            charge(budget,splits.saturating_mul(8))?;
            cdt.add_constraint_and_split(a,b,|p|p);
        }
        let mut polygons = Vec::new();
        let mut adjacency = HashMap::new();
        let mut diagonals = Vec::new();
        for f in cdt.inner_faces() {
            let [a,b,c] = f.positions();
            let p = Point2::new((a.x+b.x+c.x)/3.0,(a.y+b.y+c.y)/3.0);
            charge(budget,original.len())?;
            let winding = original.iter().fold(0i64,|w,&(a,b)| {
                if (a.y>p.y) != (b.y>p.y) && p.x < a.x+(p.y-a.y)*(b.x-a.x)/(b.y-a.y) {
                    w + if b.y>a.y {1} else {-1}
                } else {w}
            });
            if if non_zero { winding==0 } else { winding%2==0 } { continue; }
            if ngons {
                for edge in f.adjacent_edges() {
                    if edge.as_undirected().is_constraint_edge() { continue; }
                    let [i,j] = edge.vertices().map(|v|v.index());
                    if let Some(other) = adjacency.remove(&(j,i)) {
                        diagonals.push((polygons.len(), other, i,j));
                    } else { adjacency.insert((i,j),polygons.len()); }
                }
            }
            polygons.push(f.vertices().map(|v|v.index()).to_vec());
        }
        if ngons {
            let mut parents: Vec<_> = (0..polygons.len()).collect();
            for (a,b,i,j) in diagonals {
                let a = super::gn_element_ops::disjoint_root(&mut parents,a);
                let b = super::gn_element_ops::disjoint_root(&mut parents,b);
                if a == b { continue; }
                let (p,q) = (&polygons[a],&polygons[b]);
                charge(budget,p.len().saturating_add(q.len()))?;
                let side = |face: &[usize], i,j| (0..face.len()).find(|&k|face[k]==i && face[(k+1)%face.len()]==j);
                let (Some(pa),Some(pb)) = (side(p,i,j),side(q,j,i)) else { continue; };
                if p.iter().filter(|&&v|v!=i && v!=j).any(|v|q.contains(v)) { continue; }
                let joined = p.iter().cycle().skip(pa+1).take(p.len()).chain(q.iter().cycle().skip(pb+2).take(q.len()-2)).copied().collect();
                polygons[a] = joined;
                polygons[b].clear();
                parents[b] = a;
            }
        }
        let mut remap = vec![None;cdt.num_vertices()];
        for polygon in polygons.into_iter().filter(|p| !p.is_empty()) {
            charge(budget,polygon.len()*2)?;
            for vertex in polygon {
                let v = match remap[vertex] {
                    Some(v) => v,
                    None => {
                        let p = cdt.vertex(spade::handles::FixedVertexHandle::from_index(vertex)).position();
                        let v = i32::try_from(out.positions.len())?;
                        remap[vertex] = Some(v);
                        out.positions.push([p.x as f32,p.y as f32,0.0]);
                        v
                    }
                };
                out.corner_verts.push(v);
            }
            out.face_offsets.push(i32::try_from(out.corner_verts.len())?);
        }
    }
    let (edges, corner_edges) = gn_volume::build_edges_from_faces(&out.corner_verts, &out.face_offsets);
    out.edges = edges.into();
    out.corner_edges = corner_edges.into();
    out.check()?;
    Ok(out)
}
