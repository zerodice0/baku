//! Exact OpenSubdiv 3.7.0 adaptive Catmull-Clark limit evaluator (`RefineAdaptive` +
//! `StencilTableFactory` + `ENDCAP_GREGORY_BASIS` `EvalStencils`/`EvalPatches`)
//! for closed manifold cages, including samples inside Gregory endcaps when
//! the output grid is finer than the adaptive isolation level.
#![allow(clippy::needless_range_loop)]
use anyhow::Result;
use ba_geonodes_gpu::{Engine, Mesh as Cage, Topology};
use glam::Vec4;
use std::{mem::size_of, sync::Arc};
use crate::blend_bridge::shared_plan::SharedPlans;

#[derive(Clone, Default)]
struct Stencil {
    ids: Vec<u32>,
    w: Vec<f32>,
}

impl Stencil {
    fn add_atom(&mut self, id: u32, weight: f32) {
        for (i, &existing) in self.ids.iter().enumerate() {
            if existing == id {
                self.w[i] += weight;
                return;
            }
        }
        self.ids.push(id);
        self.w.push(weight);
    }

    fn add(&mut self, other: &Self, weight: f32) {
        for (&id, &ow) in other.ids.iter().zip(&other.w) {
            self.add_atom(id, ow * weight);
        }
    }

    fn heap_bytes(&self) -> usize {
        self.ids.capacity() * size_of::<u32>() + self.w.capacity() * size_of::<f32>()
    }

    fn eval(&self, coarse: &[Vec4]) -> [f32; 3] {
        let (mut x, mut y, mut z) = (0.0f32, 0.0f32, 0.0f32);
        for (&id, &wi) in self.ids.iter().zip(&self.w) {
            let p = coarse[id as usize];
            x += p.x * wi;
            y += p.y * wi;
            z += p.z * wi;
        }
        [x, y, z]
    }
}

struct Level {
    nv: usize,
    faces: Vec<Vec<u32>>,
    edges: Vec<[u32; 2]>,
    face_edges: Vec<Vec<u32>>,
    edge_faces: Vec<Vec<u32>>,
    vert_faces: Vec<Vec<u32>>,
    vert_edges: Vec<Vec<u32>>,
    stencils: Vec<Stencil>,
    child_face_offsets: Vec<usize>,
}

impl Level {
    fn vert_is_regular(&self, v: u32) -> bool {
        let vi = v as usize;
        let nf = self.vert_faces[vi].len();
        let ne = self.vert_edges[vi].len();
        nf == 4 && ne == 4
    }
}

fn build_level0(faces: Vec<Vec<u32>>, nv: usize, linear_boundary: bool) -> Option<Level> {
    if nv == 0 {
        return None;
    }
    if faces.is_empty() {
        return None;
    }
    let mut vert_faces = vec![Vec::<u32>::new(); nv];
    let mut vert_edges = vec![Vec::<u32>::new(); nv];
    let mut edges = Vec::<[u32; 2]>::new();
    let mut edge_faces = Vec::<Vec<u32>>::new();
    let mut face_edges = Vec::with_capacity(faces.len());
    let mut child_face_offsets = Vec::with_capacity(faces.len() + 1);
    let mut off = 0usize;
    for (f_idx, fv) in faces.iter().enumerate() {
        let m = fv.len();
        if m < 3 {
            return None;
        }
        child_face_offsets.push(off);
        off = off.checked_add(m)?;
        let mut fe = Vec::with_capacity(m);
        for k in 0..m {
            let a = fv[k];
            let b = fv[(k + 1) % m];
            if a == b || a as usize >= nv || b as usize >= nv {
                return None;
            }
            if vert_faces[a as usize].contains(&(f_idx as u32)) {
                return None;
            }
            vert_faces[a as usize].push(f_idx as u32);
            let mut found = None;
            for &e in &vert_edges[a as usize] {
                let ev = edges[e as usize];
                if (ev[0] == a && ev[1] == b) || (ev[0] == b && ev[1] == a) {
                    found = Some(e);
                    break;
                }
            }
            let ei = match found {
                Some(e) => e,
                None => {
                    let e = u32::try_from(edges.len()).ok()?;
                    edges.push([a, b]);
                    edge_faces.push(Vec::with_capacity(2));
                    vert_edges[a as usize].push(e);
                    vert_edges[b as usize].push(e);
                    e
                }
            };
            fe.push(ei);
            edge_faces[ei as usize].push(f_idx as u32);
        }
        face_edges.push(fe);
    }
    child_face_offsets.push(off);

    // Closed manifold check: every edge shared by 2 oppositely oriented faces,
    // and every vertex has a single closed 1-ring (or loose unreferenced vertex? decline).
    for ef in &edge_faces {
        if ef.len() != 2 && !(linear_boundary && ef.len() == 1) {
            return None;
        }
    }
    for v in 0..nv {
        let nf = vert_faces[v].len();
        let ne = vert_edges[v].len();
        if !(nf == ne && nf >= 3 || linear_boundary && ne == nf + 1) {
            return None;
        }
    }

    let stencils = (0..nv)
        .map(|v| Stencil { ids: vec![v as u32], w: vec![1.0] })
        .collect();
    let lvl = Level {
        nv,
        faces,
        edges,
        face_edges,
        edge_faces,
        vert_faces,
        vert_edges,
        stencils,
        child_face_offsets,
    };
    // Verify every vertex has a valid single closed oriented 1-ring.
    for v in 0..nv as u32 {
        if lvl.vert_faces[v as usize].len() == lvl.vert_edges[v as usize].len() {
            order_interior_ring(&lvl, v)?;
        }
    }
    Some(lvl)
}

fn order_interior_ring(lvl: &Level, v: u32) -> Option<(Vec<u32>, Vec<u32>)> {
    let vi = v as usize;
    let nf = lvl.vert_faces[vi].len();
    if nf != lvl.vert_edges[vi].len() || nf < 3 {
        return None;
    }
    let mut ring_edges = Vec::with_capacity(nf);
    let mut ring_faces = Vec::with_capacity(nf);
    let start_f = lvl.vert_faces[vi][0];
    let mut f = start_f;
    for _ in 0..nf {
        let fv = &lvl.faces[f as usize];
        let m = fv.len();
        let k = fv.iter().position(|&x| x == v)?;
        let e_out = lvl.face_edges[f as usize][k];
        let e_in = lvl.face_edges[f as usize][(k + m - 1) % m];
        ring_edges.push(e_out);
        ring_faces.push(f);
        let ef = &lvl.edge_faces[e_in as usize];
        if ef.len() != 2 {
            return None;
        }
        let next_f = if ef[0] == f {
            ef[1]
        } else if ef[1] == f {
            ef[0]
        } else {
            return None;
        };
        // Check consistent orientation across e_in: in next_f, v must have e_in as its outgoing edge.
        let nfv = &lvl.faces[next_f as usize];
        let nk = nfv.iter().position(|&x| x == v)?;
        if lvl.face_edges[next_f as usize][nk] != e_in {
            return None;
        }
        f = next_f;
    }
    (f == start_f).then_some((ring_edges, ring_faces))
}

fn subdivide_uniform(parent: &Level, linear_boundary: bool) -> Option<Level> {
    let v_num = parent.nv;
    let f_num = parent.faces.len();
    let e_num = parent.edges.len();
    let c_nv = v_num.checked_add(f_num)?.checked_add(e_num)?;

    let mut fp_st = Vec::with_capacity(f_num);
    for fv in &parent.faces {
        let wf = 1.0f32 / fv.len() as f32;
        let mut st = Stencil::default();
        for &v in fv {
            st.add(&parent.stencils[v as usize], wf);
        }
        fp_st.push(st);
    }

    let mut ep_st = Vec::with_capacity(e_num);
    for (e, &[a, b]) in parent.edges.iter().enumerate() {
        let ef = &parent.edge_faces[e];
        let mut st = Stencil::default();
        if linear_boundary && ef.len() == 1 {
            st.add(&parent.stencils[a as usize], 0.5);
            st.add(&parent.stencils[b as usize], 0.5);
        } else {
            let &[first, second] = ef.as_slice() else { return None; };
            st.add(&parent.stencils[a as usize], 0.25);
            st.add(&parent.stencils[b as usize], 0.25);
            st.add(&fp_st[first as usize], 0.25);
            st.add(&fp_st[second as usize], 0.25);
        }
        ep_st.push(st);
    }

    let mut vp_st = Vec::with_capacity(v_num);
    for v in 0..v_num as u32 {
        let vi = v as usize;
        if linear_boundary && parent.vert_faces[vi].len() + 1 == parent.vert_edges[vi].len() {
            vp_st.push(parent.stencils[vi].clone());
            continue;
        }
        let (re, rf) = order_interior_ring(parent, v)?;
        let n = rf.len() as f32;
        let inv_n2 = 1.0f32 / (n * n);
        let mut st = Stencil::default();
        for &f in &rf {
            st.add(&fp_st[f as usize], inv_n2);
        }
        for &e in &re {
            let [a, b] = parent.edges[e as usize];
            let o = if a == v { b } else { a };
            st.add(&parent.stencils[o as usize], inv_n2);
        }
        st.add(&parent.stencils[v as usize], (n - 2.0) / n);
        vp_st.push(st);
    }

    let mut stencils = Vec::with_capacity(c_nv);
    stencils.extend(vp_st);
    stencils.extend(fp_st);
    stencils.extend(ep_st);

    let f_off = &parent.child_face_offsets;
    let total_c_faces = *f_off.last()?;
    let mut c_faces = Vec::with_capacity(total_c_faces);
    for (f, fv) in parent.faces.iter().enumerate() {
        let fe = &parent.face_edges[f];
        let fp = (v_num + f) as u32;
        let m = fv.len();
        if m == 4 {
            let (v0, v1, v2, v3) = (fv[0], fv[1], fv[2], fv[3]);
            let ep0 = (v_num + f_num + fe[0] as usize) as u32;
            let ep1 = (v_num + f_num + fe[1] as usize) as u32;
            let ep2 = (v_num + f_num + fe[2] as usize) as u32;
            let ep3 = (v_num + f_num + fe[3] as usize) as u32;
            c_faces.push(vec![v0, ep0, fp, ep3]);
            c_faces.push(vec![ep0, v1, ep1, fp]);
            c_faces.push(vec![fp, ep1, v2, ep2]);
            c_faces.push(vec![ep3, fp, ep2, v3]);
        } else {
            for k in 0..m {
                let ep_prev = (v_num + f_num + fe[(k + m - 1) % m] as usize) as u32;
                let ep_cur = (v_num + f_num + fe[k] as usize) as u32;
                c_faces.push(vec![fv[k], ep_cur, fp, ep_prev]);
            }
        }
    }

    // Child edges: first interior face edges (fp, ep_k), then split parent edges (ep, a), (ep, b).
    let total_c_edges = total_c_faces.checked_add(2 * e_num)?;
    let mut c_edges = Vec::with_capacity(total_c_edges);
    let mut c_edge_faces = Vec::with_capacity(total_c_edges);
    let mut edge_lookup =
        std::collections::HashMap::<(u32, u32), u32>::with_capacity(total_c_edges);

    for (f, fe) in parent.face_edges.iter().enumerate() {
        let fp = (v_num + f) as u32;
        let m = fe.len();
        let base = f_off[f] as u32;
        for (k, &pe) in fe.iter().enumerate() {
            let ep = (v_num + f_num + pe as usize) as u32;
            let ei = c_edges.len() as u32;
            c_edges.push([fp, ep]);
            c_edge_faces.push(vec![base + k as u32, base + ((k + 1) % m) as u32]);
            let key = if fp < ep { (fp, ep) } else { (ep, fp) };
            edge_lookup.insert(key, ei);
        }
    }

    for (e, &[a, b]) in parent.edges.iter().enumerate() {
        let ep = (v_num + f_num + e) as u32;
        for end_v in [a, b] {
            let ei = c_edges.len() as u32;
            c_edges.push([ep, end_v]);
            let mut ef = Vec::with_capacity(2);
            for &pf in &parent.edge_faces[e] {
                let pfi = pf as usize;
                for c in f_off[pfi]..f_off[pfi + 1] {
                    let q = &c_faces[c];
                    if q.contains(&ep) && q.contains(&end_v) {
                        ef.push(c as u32);
                        break;
                    }
                }
            }
            if ef.len() != 2 && !(linear_boundary && ef.len() == 1) {
                return None;
            }
            c_edge_faces.push(ef);
            let key = if ep < end_v { (ep, end_v) } else { (end_v, ep) };
            edge_lookup.insert(key, ei);
        }
    }

    let mut c_face_edges = Vec::with_capacity(total_c_faces);
    let mut c_vert_edges = vec![Vec::<u32>::new(); c_nv];
    for q in &c_faces {
        let mut fe = Vec::with_capacity(4);
        for k in 0..4 {
            let a = q[k];
            let b = q[(k + 1) % 4];
            let key = if a < b { (a, b) } else { (b, a) };
            let ei = *edge_lookup.get(&key)?;
            fe.push(ei);
            if !c_vert_edges[a as usize].contains(&ei) {
                c_vert_edges[a as usize].push(ei);
            }
            if !c_vert_edges[b as usize].contains(&ei) {
                c_vert_edges[b as usize].push(ei);
            }
        }
        c_face_edges.push(fe);
    }

    let mut seed_face = vec![u32::MAX; c_nv];
    for v in 0..v_num {
        if let Some(&pf) = parent.vert_faces[v].first() {
            let pfi = pf as usize;
            for c in f_off[pfi]..f_off[pfi + 1] {
                if c_faces[c].contains(&(v as u32)) {
                    seed_face[v] = c as u32;
                    break;
                }
            }
        }
    }
    for f in 0..f_num {
        seed_face[v_num + f] = f_off[f] as u32;
    }
    for e in 0..e_num {
        let ep = v_num + f_num + e;
        if let Some(&pf) = parent.edge_faces[e].first() {
            let pfi = pf as usize;
            let fp = (v_num + pfi) as u32;
            'outer: for c in f_off[pfi]..f_off[pfi + 1] {
                let q = &c_faces[c];
                for k in 0..4 {
                    if q[k] == ep as u32 && q[(k + 1) % 4] != fp {
                        seed_face[ep] = c as u32;
                        break 'outer;
                    }
                }
            }
        }
    }

    let mut c_vert_faces = vec![Vec::<u32>::new(); c_nv];
    for (v, &sf) in seed_face.iter().enumerate() {
        if sf != u32::MAX {
            c_vert_faces[v].push(sf);
        }
    }
    for (cf, q) in c_faces.iter().enumerate() {
        let cfu = cf as u32;
        for &a in q {
            if !c_vert_faces[a as usize].contains(&cfu) {
                c_vert_faces[a as usize].push(cfu);
            }
        }
    }

    let child_face_offsets: Vec<usize> = (0..=total_c_faces).map(|i| i * 4).collect();
    Some(Level {
        nv: c_nv,
        faces: c_faces,
        edges: c_edges,
        face_edges: c_face_edges,
        edge_faces: c_edge_faces,
        vert_faces: c_vert_faces,
        vert_edges: c_vert_edges,
        stencils,
        child_face_offsets,
    })
}

fn eval_bspline_1d(t: f32) -> [f32; 4] {
    let one6th = 1.0f32 / 6.0f32;
    let t2 = t * t;
    let t3 = t * t2;
    [
        one6th * (1.0 - 3.0 * (t - t2) - t3),
        one6th * (4.0 - 6.0 * t2 + 3.0 * t3),
        one6th * (1.0 + 3.0 * (t + t2 - t3)),
        one6th * t3,
    ]
}

fn opp_quad(lvl: &Level, f: usize, k: usize) -> Option<(usize, usize)> {
    if lvl.faces.get(f)?.len() != 4 {
        return None;
    }
    let e = *lvl.face_edges.get(f)?.get(k)? as usize;
    let ef = lvl.edge_faces.get(e)?;
    if ef.len() != 2 {
        return None;
    }
    let af = if ef[0] as usize == f {
        ef[1] as usize
    } else {
        ef[0] as usize
    };
    if lvl.faces.get(af)?.len() != 4 {
        return None;
    }
    let b = lvl.faces[f][(k + 1) % 4];
    let j = lvl.faces[af].iter().position(|&x| x == b)?;
    Some((af, j))
}

fn gather_regular_16(lvl: &Level, qf: usize) -> Option<[usize; 16]> {
    let fv = &lvl.faces[qf];
    let mut cv = [0usize; 16];
    cv[5] = fv[0] as usize;
    cv[6] = fv[1] as usize;
    cv[9] = fv[3] as usize;
    cv[10] = fv[2] as usize;

    let (fb, jb) = opp_quad(lvl, qf, 0)?;
    cv[1] = lvl.faces[fb][(jb + 2) % 4] as usize;
    cv[2] = lvl.faces[fb][(jb + 3) % 4] as usize;

    let (fr, jr) = opp_quad(lvl, qf, 1)?;
    cv[7] = lvl.faces[fr][(jr + 2) % 4] as usize;
    cv[11] = lvl.faces[fr][(jr + 3) % 4] as usize;

    let (ft, jt) = opp_quad(lvl, qf, 2)?;
    cv[14] = lvl.faces[ft][(jt + 2) % 4] as usize;
    cv[13] = lvl.faces[ft][(jt + 3) % 4] as usize;

    let (fl, jl) = opp_quad(lvl, qf, 3)?;
    cv[8] = lvl.faces[fl][(jl + 2) % 4] as usize;
    cv[4] = lvl.faces[fl][(jl + 3) % 4] as usize;

    let (fbl, jbl) = opp_quad(lvl, fb, (jb + 1) % 4)?;
    cv[0] = lvl.faces[fbl][(jbl + 3) % 4] as usize;

    let (fbr, jbr) = opp_quad(lvl, fr, (jr + 1) % 4)?;
    cv[3] = lvl.faces[fbr][(jbr + 3) % 4] as usize;

    let (ftr, jtr) = opp_quad(lvl, ft, (jt + 1) % 4)?;
    cv[15] = lvl.faces[ftr][(jtr + 3) % 4] as usize;

    let (ftl, jtl) = opp_quad(lvl, fl, (jl + 1) % 4)?;
    cv[12] = lvl.faces[ftl][(jtl + 3) % 4] as usize;
    Some(cv)
}

// At a dyadic sample, each step after the output level stays at the same
// corner of a child quad. Once that child is irregular, only its center
// corner can be extraordinary; a regular B-spline patch never takes over.
// Further isolation therefore needs just that vertex's one-ring. Keep the
// parent face/edge operand order: flattening the subdivision arithmetic or
// rotating these rings changes the last bits of the OpenSubdiv result.
fn corner_stencil(lvl: &Level, qf: usize, corner: usize, steps: usize) -> Option<Stencil> {
    let vc = *lvl.faces.get(qf)?.get(corner)?;
    let (edges, faces) = order_interior_ring(lvl, vc)?;
    let start = faces.iter().position(|&f| f as usize == qf)?;
    let n = faces.len();
    let nf = n as f32;
    let mut center = lvl.stencils[vc as usize].clone();
    let mut rings = Vec::with_capacity(n);
    for (i, (&f, &e)) in faces.iter().zip(&edges).enumerate() {
        let face = &lvl.faces[f as usize];
        let k = face.iter().position(|&v| v == vc)?;
        if face.len() != 4 {
            return None;
        }
        let before = faces[(i + n - 1) % n];
        let first_face = lvl.edge_faces[e as usize][0];
        let first = if first_face == f { i } else if first_face == before { (i + n - 1) % n } else { return None };
        rings.push((
            lvl.stencils[face[(k + 1) % 4] as usize].clone(),
            lvl.stencils[face[(k + 2) % 4] as usize].clone(),
            k,
            first,
            lvl.edges[e as usize][0] == vc,
        ));
    }

    let inv_n2 = 1.0 / (nf * nf);
    for step in 0..steps {
        let fpoints: Vec<_> = rings.iter().enumerate().map(|(i, (edge, diagonal, k, _, _))| {
            let mut row = Stencil::default();
            let quad = [&center, edge, diagonal, &rings[(i + 1) % n].0];
            for j in 0..4 {
                row.add(quad[(j + 4 - k) % 4], 0.25);
            }
            row
        }).collect();
        let mut vpoint = Stencil::default();
        for fp in &fpoints {
            vpoint.add(fp, inv_n2);
        }
        let mut epoints = Vec::with_capacity(n);
        for (i, (edge, _, _, first, center_first)) in rings.iter().enumerate() {
            vpoint.add(edge, inv_n2);
            let mut ep = Stencil::default();
            let ends = if step == 0 && *center_first { [&center, edge] } else { [edge, &center] };
            ep.add(ends[0], 0.25);
            ep.add(ends[1], 0.25);
            ep.add(&fpoints[*first], 0.25);
            ep.add(&fpoints[if *first == i { (i + n - 1) % n } else { i }], 0.25);
            epoints.push(ep);
        }
        vpoint.add(&center, (nf - 2.0) / nf);
        center = vpoint;
        for ((ring, ep), fp) in rings.iter_mut().zip(epoints).zip(fpoints) {
            ring.0 = ep;
            ring.1 = fp;
        }
    }

    let denom = nf * (nf + 5.0);
    let mut st = Stencil::default();
    st.add(&center, (nf * nf) / denom);
    for (edge, diag, ..) in rings.iter().cycle().skip(start).take(n) {
        st.add(edge, 4.0 / denom);
        st.add(diag, 1.0 / denom);
    }
    Some(st)
}

// Interior Gregory convert-to-Bezier masks (Loop, Schaefer, Ni and Castaño).
// The rings start at this patch's outgoing edge and follow its winding.
struct GregoryCorner {
    ring: Vec<[usize; 2]>,
    edge_points: [Stencil; 3],
    cos: f32,
}

fn gregory_corner(lvl: &Level, face: usize, vertex: u32) -> Option<GregoryCorner> {
    let (_, faces) = order_interior_ring(lvl, vertex)?;
    let start = faces.iter().position(|&f| f as usize == face)?;
    let n = faces.len();
    let ring = faces.iter().cycle().skip(start).take(n).map(|&f| {
        let quad: &[u32; 4] = lvl.faces[f as usize].as_slice().try_into().ok()?;
        let i = quad.iter().position(|&v| v == vertex)?;
        Some([quad[(i + 1) % 4] as usize, quad[(i + 2) % 4] as usize])
    }).collect::<Option<Vec<_>>>()?;
    let center = &lvl.stencils[vertex as usize];
    let valence = n as f64;
    let angle = std::f64::consts::TAU / valence;
    let cos = if n == 4 { 0. } else { angle.cos() };
    let p_weight = 1. / (valence * (valence + 5.));
    let eigen = 16. / (valence * (cos + 5. + ((cos + 9.) * (cos + 1.)).sqrt()));
    let tangent = eigen * 0.5 / (valence + 5.);
    let mut rows: [Stencil; 3] = std::array::from_fn(|_| Stencil::default());
    for (direction, row) in rows.iter_mut().enumerate() {
        row.add(center, (valence / (valence + 5.)) as f32);
        for (i, &[edge, diag]) in ring.iter().enumerate() {
            let (e, d) = if direction == 0 {
                (4. * p_weight, p_weight)
            } else {
                let j = (i + n - (direction - 1)) % n;
                let c = |k: usize| (angle * (k % n) as f64).cos() * tangent;
                let prev = c(j + n - 1);
                let here = c(j);
                let next = c(j + 1);
                (4. * (p_weight + here) + 2. * (prev + next), p_weight + here + next)
            };
            row.add(&lvl.stencils[edge], e as f32);
            row.add(&lvl.stencils[diag], d as f32);
        }
    }
    Some(GregoryCorner { ring, edge_points: rows, cos: cos as f32 })
}

fn gregory_face(lvl: &Level, face: usize) -> Option<[[Stencil; 5]; 4]> {
    let quad: &[u32; 4] = lvl.faces[face].as_slice().try_into().ok()?;
    let corners = quad.iter().map(|&v| gregory_corner(lvl, face, v))
        .collect::<Option<Vec<_>>>()?;
    Some(std::array::from_fn(|i| {
        let near = &corners[i];
        let make_inner = |forward: bool| {
            let far = &corners[(i + if forward { 1 } else { 3 }) % 4];
            let e = if forward { 1 } else { 2 };
            let mut row = Stencil::default();
            row.add(&near.edge_points[0], far.cos / 3.);
            row.add(&near.edge_points[e], (3. - 2. * near.cos - far.cos) / 3.);
            row.add(&far.edge_points[3 - e], 2. * near.cos / 3.);
            let n = near.ring.len();
            let edge = e - 1;
            let sign = if forward { 1. } else { -1. };
            let [prev_e, prev_d] = near.ring[(edge + n - 1) % n];
            let [next_e, _] = near.ring[(edge + 1) % n];
            let [_, next_d] = near.ring[edge];
            row.add(&lvl.stencils[prev_e], -sign / 9.);
            row.add(&lvl.stencils[prev_d], -sign / 18.);
            row.add(&lvl.stencils[next_d], sign / 18.);
            row.add(&lvl.stencils[next_e], sign / 9.);
            row
        };
        let [p, ep, em] = near.edge_points.clone();
        [p, ep, em, make_inner(true), make_inner(false)]
    }))
}

fn gregory_sample(face: &[[Stencil; 5]; 4], mut u: f32, mut v: f32) -> Stencil {
    let bezier = |t: f32| {
        let a = 1. - t;
        [a * a * a, 3. * a * a * t, 3. * a * t * t, t * t * t]
    };
    let mut result = Stencil::default();
    for controls in face {
        let x = bezier(u);
        let y = bezier(v);
        let face_weight = x[1] * y[1];
        let across = if u + v > 0. { u / (u + v) } else { 0. };
        let weights = [
            x[0] * y[0], x[1] * y[0], x[0] * y[1],
            face_weight * across, face_weight * (1. - across),
        ];
        for (point, weight) in controls.iter().zip(weights) {
            if weight != 0. {
                result.add(point, weight);
            }
        }
        (u, v) = (v, 1. - u);
    }
    result
}

type Patch = [(u32, f32); 16];

enum Sample {
    Limit(Stencil),
    Regular(Box<Patch>),
}

#[derive(Default)]
struct Plan {
    controls: Vec<Stencil>,
    samples: Vec<Option<Sample>>,
}

impl Plan {
    fn heap_bytes(&self) -> usize {
        self.controls.capacity() * size_of::<Stencil>()
            + self.controls.iter().map(Stencil::heap_bytes).sum::<usize>()
            + self.samples.capacity() * size_of::<Option<Sample>>()
            + self.samples.iter().flatten().map(|sample| match sample {
                Sample::Limit(row) => row.heap_bytes(),
                Sample::Regular(_) => size_of::<Patch>(),
            }).sum::<usize>()
    }

    fn project(&self, coarse: &[Vec4]) -> Option<Vec<Vec4>> {
        let controls: Vec<_> = self.controls.iter().map(|stencil| stencil.eval(coarse)).collect();
        self.samples.iter().map(|sample| {
            let p = match sample.as_ref()? {
                Sample::Limit(stencil) => stencil.eval(coarse),
                Sample::Regular(patch) => {
                    let mut p = [0.0f32; 3];
                    for &(control, w) in patch.as_ref() {
                        let pt = controls[control as usize];
                        p[0] += pt[0] * w;
                        p[1] += pt[1] * w;
                        p[2] += pt[2] * w;
                    }
                    p
                }
            };
            let p = Vec4::new(p[0], p[1], p[2], 1.0);
            p.is_finite().then_some(p)
        }).collect()
    }
}

fn compile_point(
    lvls: &[Level],
    control_ids: &mut [Vec<u32>],
    controls: &mut Vec<Stencil>,
    endcaps: &mut std::collections::HashMap<usize, [[Stencil; 5]; 4]>,
    quality: usize,
    mut d: usize,
    mut qf: usize,
    mut s: f32,
    mut t: f32,
) -> Option<Sample> {
    while d + 1 < lvls.len() {
        let fv = lvls.get(d)?.faces.get(qf)?;
        let reg = fv.len() == 4
            && fv.iter().all(|&x| lvls[d].vert_is_regular(x))
            && (d > 0 || gather_regular_16(&lvls[0], qf).is_some());
        if reg {
            break;
        }
        let cu = usize::from(s >= 0.5);
        let cv = usize::from(t >= 0.5);
        s = s * 2.0 - cu as f32;
        t = t * 2.0 - cv as f32;
        const CHILD_MAP: [usize; 4] = [0, 1, 3, 2];
        qf = lvls[d].child_face_offsets[qf] + CHILD_MAP[cv * 2 + cu];
        d += 1;
    }
    let fv = lvls.get(d)?.faces.get(qf)?;
    if fv.len() == 4
        && fv.iter().all(|&x| lvls[d].vert_is_regular(x))
        && (d > 0 || gather_regular_16(&lvls[0], qf).is_some())
    {
        let cv16 = gather_regular_16(&lvls[d], qf)?;
        let ws = eval_bspline_1d(s);
        let wt = eval_bspline_1d(t);
        let mut patch = Box::new([(0, 0.0); 16]);
        for r in 0..4 {
            for c in 0..4 {
                let v = cv16[r * 4 + c];
                let id = &mut control_ids[d][v];
                if *id == u32::MAX {
                    *id = u32::try_from(controls.len()).ok()?;
                    controls.push(lvls[d].stencils[v].clone());
                }
                patch[r * 4 + c] = (*id, ws[c] * wt[r]);
            }
        }
        Some(Sample::Regular(patch))
    } else if (s == 0.0 || s == 1.0) && (t == 0.0 || t == 1.0) {
        let corner = match (s == 1.0, t == 1.0) {
            (false, false) => 0,
            (true, false) => 1,
            (true, true) => 2,
            (false, true) => 3,
        };
        // A regular sampled corner of an irregular face becomes a regular
        // patch after at most one further refinement of a quad level.
        if d < quality && lvls[d].vert_is_regular(fv[corner]) {
            return None;
        }
        corner_stencil(&lvls[d], qf, corner, quality - d).map(Sample::Limit)
    } else if d == quality {
        use std::collections::hash_map::Entry;
        let face = match endcaps.entry(qf) {
            Entry::Occupied(face) => face.into_mut(),
            Entry::Vacant(face) => face.insert(gregory_face(&lvls[d], qf)?),
        };
        Some(Sample::Limit(gregory_sample(face, s, t)))
    } else {
        None
    }
}

fn corner_offset(corner: u32) -> (u32, u32) {
    match corner & 3 {
        0 => (0, 0),
        1 => (1, 0),
        2 => (1, 1),
        _ => (0, 1),
    }
}

fn compile(coarse: &Cage, mesh: &Cage, levels: u32, quality: u32, max_depth: usize) -> Option<Plan> {
    // Preserve the original dimension and overflow limits.
    4usize.checked_pow(quality)?.checked_mul(coarse.topology.indices.len())?;
    let l0 = build_level0(coarse.topology.faces().map(<[u32]>::to_vec).collect(), coarse.vertex_count(), false)?;
    let has_non_quad = l0.faces.iter().any(|f| f.len() != 4);
    let q = quality as usize + usize::from(has_non_quad);
    let depth = q.min(max_depth);
    let mut lvls = Vec::with_capacity(depth + 1);
    lvls.push(l0);
    for d in 0..depth {
        lvls.push(subdivide_uniform(&lvls[d], false)?);
    }
    let vcount = mesh.vertex_count();
    let per_corner = 4usize.checked_pow(levels - 1)?;
    let (quads, tail) = mesh.topology.indices.as_chunks::<4>();
    if !tail.is_empty()
        || coarse.topology.indices.len().checked_mul(per_corner) != Some(quads.len())
    {
        return None;
    }
    let max = 1u32.checked_shl(levels)?;
    let half = max / 2;
    let inv_max = 1.0f32 / max as f32;
    let inv_half = if half > 0 { 1.0f32 / half as f32 } else { 1.0 };

    let mut controls = Vec::new();
    let mut endcaps = std::collections::HashMap::new();
    let mut control_ids: Vec<_> = lvls.iter().map(|lvl| vec![u32::MAX; lvl.nv]).collect();
    let mut samples: Vec<Option<Sample>> = (0..vcount).map(|_| None).collect();
    let mut blocks = quads.chunks_exact(per_corner);
    for (fi, face) in lvls[0].faces.iter().enumerate() {
        let is_quad = face.len() == 4;
        for loop_index in 0..face.len() {
            let block = blocks.next()?;
            for (ordinal, quad) in block.iter().enumerate() {
                let (patch, mut start, mut x, mut y) = if is_quad {
                    let corner = loop_index as u32;
                    let (dx, dy) = corner_offset(corner);
                    (0usize, corner, dx, dy)
                } else {
                    (loop_index, 0u32, 0u32, 0u32)
                };
                for depth in (0..levels - 1).rev() {
                    let child = ((ordinal >> (2 * depth)) & 3) as u32;
                    start = (start + child) & 3;
                    let (dx, dy) = corner_offset(start);
                    x = 2 * x + dx;
                    y = 2 * y + dy;
                }
                for (pos, &vid) in quad.iter().enumerate() {
                    let vi = vid as usize;
                    let sample = samples.get_mut(vi)?;
                    if sample.is_some() {
                        continue;
                    }
                    let (dx, dy) = corner_offset((start + pos as u32) & 3);
                    let (ix, iy) = (x + dx, y + dy);
                    let (d, face, scale) = if is_quad {
                        (0, fi, inv_max)
                    } else {
                        (1, lvls[0].child_face_offsets[fi] + patch, inv_half)
                    };
                    *sample = Some(compile_point(&lvls, &mut control_ids, &mut controls,
                        &mut endcaps, q, d, face, ix as f32 * scale, iy as f32 * scale)?);
                }
            }
        }
    }
    samples.iter().all(Option::is_some).then_some(Plan { controls, samples })
}

// Match regular face-varying patches with linear boundaries. The patch depth is
// chosen on the geometry cage, but the control points come from the UV chart.
// The OpenSubdiv CPU evaluator fuses both the stencil and patch accumulations.
pub(in crate::blend_bridge) fn project_linear_boundary_fvar<const N: usize>(
    geometry: &Topology, faces: Vec<Vec<u32>>, coarse: &[[f32; N]], levels: u32, quality: u32,
) -> Option<Vec<[f32; N]>> {
    let charts = build_level0(faces, coarse.len(), true)?;
    let mut valence = vec![0u32; geometry.indices.iter().copied().max()? as usize + 1];
    for &v in &geometry.indices {
        valence[v as usize] += 1;
    }
    let quality = quality as usize;
    let depth = quality.min(levels as usize + 1);
    let mut tables = Vec::with_capacity(depth + 1);
    tables.push(charts);
    for d in 0..depth {
        tables.push(subdivide_uniform(&tables[d], true)?);
    }
    let mut controls: Vec<Vec<Option<[f32; N]>>> =
        tables.iter().map(|table| vec![None; table.nv]).collect();
    let per_corner = 4usize.checked_pow(levels - 1)?;
    let span = 1u32.checked_shl(levels)?;
    let inv_max = 1.0 / span as f32;
    let side = span as usize + 1;
    let mut samples = vec![None; side.checked_mul(side)?];
    let mut out = Vec::with_capacity(geometry.indices.len().checked_mul(per_corner)?.checked_mul(4)?);
    for (face, vertices) in geometry.faces().enumerate() {
        samples.fill(None);
        let fv: [u32; 4] = vertices.try_into().ok()?;
        let extraordinary = fv.iter().enumerate().fold(0u8, |mask, (i, &v)| {
            mask | (u8::from(valence[v as usize] != 4) << i)
        });
        for loop_index in 0..4 {
            for ordinal in 0..per_corner {
                let mut start = loop_index;
                let (mut x, mut y) = corner_offset(start);
                for step in (0..levels - 1).rev() {
                    start = (start + ((ordinal >> (2 * step)) & 3) as u32) & 3;
                    let (dx, dy) = corner_offset(start);
                    (x, y) = (2 * x + dx, 2 * y + dy);
                }
                for pos in 0..4 {
                     let (dx, dy) = corner_offset(start + pos);
                     let sample = &mut samples[(y + dy) as usize * side + (x + dx) as usize];
                     if let Some(value) = *sample {
                         out.push(value);
                         continue;
                     }
                     let (mut s, mut t) = ((x + dx) as f32 * inv_max, (y + dy) as f32 * inv_max);
                    let (mut d, mut patch, mut irregular) = (0, face, extraordinary);
                    while irregular != 0 && d < depth {
                        let (cx, cy) = (usize::from(s >= 0.5), usize::from(t >= 0.5));
                        let k = [0, 1, 3, 2][2 * cy + cx];
                        (s, t) = (2.0 * s - cx as f32, 2.0 * t - cy as f32);
                        patch = tables[d].child_face_offsets[patch] + k;
                        irregular &= 1 << k;
                        d += 1;
                    }
                     if irregular != 0 && (s == 0.0 || s == 1.0) && (t == 0.0 || t == 1.0) {
                         let corner = [0, 1, 3, 2][2 * usize::from(t == 1.0) + usize::from(s == 1.0)];
                         let vertex = tables[d].faces[patch][corner] as usize;
                         if irregular & (1 << corner) != 0
                             && tables[d].vert_faces[vertex].len() == 2
                             && tables[d].vert_edges[vertex].len() == 3
                         {
                             // A Gregory endpoint on a pinned UV boundary returns the
                             // authored corner, not the weight of a mirrored B-spline.
                             let value = *coarse.get(vertex)?;
                             *sample = Some(value);
                             out.push(value);
                             continue;
                         }
                     }
                     let (ids, boundary) = gather_boundary_patch(&tables[d], patch)?;
                    let w = boundary_patch_weights(s, t, boundary);
                    let mut value = [0.0; N];
                    for (id, weight) in ids.into_iter().zip(w) {
                        if weight == 0.0 { continue; }
                        let id = id?;
                        let control = controls[d][id].get_or_insert_with(|| {
                            let st = &tables[d].stencils[id];
                            let mut value = [0.0; N];
                            for (&vertex, &weight) in st.ids.iter().zip(&st.w) {
                                for (acc, component) in value.iter_mut().zip(coarse[vertex as usize]) {
                                    *acc = weight.mul_add(component, *acc);
                                }
                            }
                            value
                        });
                        for (acc, &component) in value.iter_mut().zip(control.iter()) {
                            *acc = weight.mul_add(component, *acc);
                        }
                    }
                    *sample = Some(value);
                    out.push(value);
                }
            }
        }
    }
    Some(out)
}

fn gather_boundary_patch(lvl: &Level, face: usize) -> Option<([Option<usize>; 16], u8)> {
    let &[a, b, c, d] = lvl.faces[face].as_slice() else { return None; };
    for v in [a, b, c, d] {
        let vi = v as usize;
        let f = lvl.vert_faces[vi].len();
        let e = lvl.vert_edges[vi].len();
        if !((f == 4 && e == 4) || (f <= 2 && e == f + 1)) { return None; }
    }
    let mut ids = [None; 16];
    for (i, v) in [(5, a), (6, b), (10, c), (9, d)] {
        ids[i] = Some(v as usize);
    }
    let mut boundary = 0;
    for (side, (outer, inner, diagonal)) in [(1, 2, 0), (7, 11, 3), (14, 13, 15), (8, 4, 12)]
        .into_iter().enumerate()
    {
        if let Some((next, k)) = opp_quad(lvl, face, side) {
            ids[outer] = Some(lvl.faces[next][(k + 2) % 4] as usize);
            ids[inner] = Some(lvl.faces[next][(k + 3) % 4] as usize);
            if let Some((far, j)) = opp_quad(lvl, next, (k + 1) % 4) {
                ids[diagonal] = Some(lvl.faces[far][(j + 3) % 4] as usize);
            }
        } else {
            boundary |= 1 << side;
        }
    }
    Some((ids, boundary))
}

fn boundary_patch_weights(s: f32, t: f32, boundary: u8) -> [f32; 16] {
    let (ws, wt) = (eval_bspline_1d(s), eval_bspline_1d(t));
    let mut weights = std::array::from_fn(|i| ws[i % 4] * wt[i / 4]);
    for (side, (from, to, subtract, step)) in [(0, 4, 8, 1), (3, 2, 1, 4), (12, 8, 4, 1), (0, 1, 2, 4)]
        .into_iter().enumerate()
    {
        if boundary & (1 << side) == 0 { continue; }
        for i in 0..4 {
            let i = i * step;
            let w = weights[from + i];
            weights[subtract + i] -= w;
            weights[to + i] += 2.0 * w;
            weights[from + i] = 0.0;
        }
    }
    weights
}

struct PlanKey {
    coarse: Arc<Topology>,
    refined: Arc<Topology>,
    dimensions: (usize, usize, u32, u32),
}

static PLANS: SharedPlans<PlanKey, Option<Arc<Plan>>> = SharedPlans::new(32 << 20, 16);

pub(super) fn try_project(
    engine: &Engine,
    coarse: &Cage,
    mesh: &mut Cage,
    levels: u32,
    quality: u32,
) -> Result<bool> {
    if levels == 0 {
        return Ok(false);
    }
    let dimensions = (coarse.vertex_count(), mesh.vertex_count(), levels, quality);
    let coarse_pos = coarse.positions.cpu()?;
    let plan = PLANS.get(
        |key| key.dimensions == dimensions
            && key.coarse == coarse.topology && key.refined == mesh.topology,
        || PlanKey {
            coarse: Arc::clone(&coarse.topology),
            refined: Arc::clone(&mesh.topology),
            dimensions,
        },
        || {
            let plan = compile(coarse, mesh, levels, quality, levels as usize + 1);
            let topology_bytes = |topo: &Topology| {
                (topo.indices.capacity() + topo.face_offsets.capacity()) * size_of::<u32>()
            };
            let bytes = size_of::<PlanKey>() + topology_bytes(&coarse.topology)
                + topology_bytes(&mesh.topology) + plan.as_ref().map_or(0, Plan::heap_bytes);
            (plan.map(Arc::new), bytes)
        },
    );
    let Some(out) = plan.as_ref().and_then(|plan| plan.project(coarse_pos)) else {
        return Ok(false);
    };
    *mesh = mesh.with_positions(engine, engine.upload_owned(out)?)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_isolation_preserves_uniform_rounding() -> Result<()> {
        let engine = Engine::cpu();
        let cases: &[&[&[u32]]] = &[
            &[
                &[0, 3, 2, 1], &[4, 5, 6, 7], &[0, 1, 5, 4],
                &[1, 2, 6, 5], &[2, 3, 7, 6], &[3, 0, 4, 7],
            ],
            &[&[0, 2, 1], &[0, 1, 3], &[1, 2, 3], &[2, 0, 3]],
        ];
        for &faces in cases {
            let mut topology = Topology::default();
            for &face in faces {
                topology.push(face);
            }
            let vertices = topology.indices.iter().max().copied().unwrap() as usize + 1;
            let positions: Vec<_> = (0..vertices).map(|i| {
                let x = i as f32 + 0.1;
                Vec4::new(x.sin(), (x * 3.141).cos(), (x * 2.37).sin(), 1.0)
            }).collect();
            let coarse = Cage::from_parts(
                &engine,
                engine.upload(&positions)?,
                engine.upload(&[])?,
                topology,
                engine.upload(&vec![0; faces.len()])?,
                engine.upload(&vec![1; faces.len()])?,
            )?;
            for levels in [1, 2] {
                let refined = ba_geonodes_gpu::Modifier::Subsurf(ba_geonodes_gpu::Subsurf {
                    levels, simple: false,
                }).apply(&engine, &coarse)?;
                let uniform = compile(&coarse, &refined, levels, 3, usize::MAX).unwrap();
                let sparse = compile(&coarse, &refined, levels, 3, levels as usize + 1).unwrap();
                let bits = |plan: Plan| plan.project(&positions).unwrap().into_iter()
                    .map(|p| p.to_array().map(f32::to_bits)).collect::<Vec<_>>();
                assert_eq!(bits(sparse), bits(uniform), "level {levels}, {vertices} vertices");
            }
        }
        Ok(())
    }
}
