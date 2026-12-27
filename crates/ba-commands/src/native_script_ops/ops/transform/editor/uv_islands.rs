use super::*;

struct Components(Vec<usize>);

impl Components {
    fn new(n: usize) -> Self { Self((0..n).collect()) }

    fn root(&mut self, mut i: usize) -> usize {
        while self.0[i] != i {
            self.0[i] = self.0[self.0[i]];
            i = self.0[i];
        }
        i
    }

    fn join(&mut self, a: usize, b: usize) {
        let a = self.root(a);
        let b = self.root(b);
        self.0[a.max(b)] = a.min(b);
    }
}

pub(super) fn centers(e: &NativeEngine, mesh: &uv_edit::Uv, settings: uv_edit::Settings, aspect: DVec2) -> Rna<Vec<Option<DVec3>>> {
    let (faces, verts) = mesh.transform_topology();
    let (edges, seams) = mesh.transform_island_edges(e)?;
    let by_edge = mesh.transform_island_uses_edges(settings);
    let mut selected = vec![false; verts.len()];
    let mut visible = vec![false; verts.len()];
    for (i, sel) in mesh.transform_loops(settings, true) { visible[i] = true; selected[i] = sel; }
    let mut weld = Components::new(verts.len());
    let mut island = Components::new(verts.len());
    let mut radial = vec![None; seams.len()];
    let mut links = Vec::new();
    let equal = |a: usize, b: usize| mesh.coords[a].abs_diff_eq(mesh.coords[b], f64::from(0.0001_f32));
    for range in faces.windows(2) {
        let (start, end) = (range[0] as usize, range[1] as usize);
        if start == end || !visible[start] { continue; }
        let first = (start..end).find(|&i| selected[i]);
        for i in start..end {
            let j = if i + 1 == end { start } else { i + 1 };
            if selected[i] {
                if by_edge {
                    if selected[j] && mesh.transform_edge_selected(settings, i) { island.join(i, j); }
                } else if let Some(first) = first { island.join(i, first); }
            }
            let edge = edges[i] as usize;
            if seams[edge] { continue; }
            let (a, b) = if verts[i] < verts[j] { (i, j) } else { (j, i) };
            let mut link = radial[edge];
            while let Some(index) = link {
                let (c, d, prev): (usize, usize, Option<usize>) = links[index];
                if equal(a, c) && equal(b, d) { weld.join(a, c); weld.join(b, d); }
                link = prev;
            }
            links.push((a, b, radial[edge]));
            radial[edge] = Some(links.len() - 1);
        }
    }
    let mut representative = vec![None; verts.len()];
    for (i, &sel) in selected.iter().enumerate() {
        if !sel { continue; }
        let root = weld.root(i);
        if let Some(other) = representative[root] { island.join(i, other); }
        else { representative[root] = Some(i); }
    }
    let mut sums = vec![(DVec2::ZERO, 0usize); verts.len()];
    for i in representative.into_iter().flatten() {
        let center = &mut sums[island.root(i)];
        center.0 += mesh.coords[i];
        center.1 += 1;
    }
    Ok(selected.into_iter().enumerate().map(|(i, sel)| sel.then(|| {
        let (sum, n) = sums[island.root(i)];
        (sum * aspect / n as f64).extend(0.)
    })).collect())
}
