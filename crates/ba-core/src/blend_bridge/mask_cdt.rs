use spade::{ConstrainedDelaunayTriangulation, Point2, Triangulation};

/// Visit the filled triangles of a mask layer. The constrained edges partition
/// the triangulation into regions; winding is constant within each region.
pub fn mask_cdt<'a>(
    contours: impl Iterator<Item = &'a [[f32; 2]]>,
    holes: bool,
    mut triangle: impl FnMut([[f32; 2]; 3]),
) {
    let mut cdt = ConstrainedDelaunayTriangulation::<Point2<f64>>::new();
    let mut constraints = Vec::new();
    for contour in contours {
        let Some((first, rest)) = contour.split_first() else { continue; };
        let mut insert = |[x, y]: [f32; 2]| cdt.insert(Point2::new(f64::from(x), f64::from(y)));
        let Ok(first) = insert(*first) else { return; };
        let mut previous = first;
        for &p in rest {
            let Ok(next) = insert(p) else { return; };
            if previous != next { constraints.push((previous, next)); }
            previous = next;
        }
        if previous != first { constraints.push((previous, first)); }
    }
    for &(a, b) in &constraints {
        if cdt.try_add_constraint(a, b).is_empty() { cdt.add_constraint_and_split(a, b, |p| p); }
    }
    let mut region = vec![usize::MAX; cdt.num_inner_faces() + 1];
    let mut filled = Vec::new();
    let mut stack = Vec::new();
    for face in cdt.inner_faces() {
        if region[face.index()] != usize::MAX { continue; }
        let id = filled.len();
        let [a, b, c] = face.positions();
        let p = Point2::new((a.x + b.x + c.x) / 3., (a.y + b.y + c.y) / 3.);
        region[face.index()] = id;
        stack.push(face);
        let mut outside = false;
        while let Some(f) = stack.pop() {
            for e in f.adjacent_edges() {
                if e.as_undirected().is_constraint_edge() { continue; }
                if let Some(next) = e.rev().face().as_inner() {
                    if region[next.index()] == usize::MAX {
                        region[next.index()] = id;
                        stack.push(next);
                    }
                } else {
                    outside = true;
                }
            }
        }
        let inside = !outside && (!holes || constraints.iter().fold(0i32, |winding, &(a, b)| {
            let a = cdt.vertex(a).position();
            let b = cdt.vertex(b).position();
            if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (p.y - a.y) * (b.x - a.x) / (b.y - a.y) {
                winding + if b.y > a.y { 1 } else { -1 }
            } else { winding }
        }) != 0);
        filled.push(inside);
    }
    for face in cdt.inner_faces().filter(|f| filled[region[f.index()]]) {
        triangle(face.positions().map(|p| [p.x as f32, p.y as f32]));
    }
}
