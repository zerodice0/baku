use super::{M, Obs, Row, V2, V3, accumulate, dot, factor_block};
use rayon::prelude::*;
use std::{collections::BTreeSet, ops::Range};

type Block = [[f64; 6]; 3];

struct Pattern {
    columns: Vec<Vec<usize>>,
    offsets: Vec<usize>,
}

impl Pattern {
    fn index(&self, i: usize, j: usize) -> usize {
        self.offsets[j] + if self.columns[j].len() == self.columns.len() - j {
            i - j
        } else {
            self.columns[j].binary_search(&i).unwrap()
        }
    }

    fn factor_solve(&self, a: &mut [M], rhs: &mut [V3]) -> bool {
        for (j, col) in self.columns.iter().enumerate() {
            let start = self.offsets[j];
            let (factored, rest) = a.split_at_mut(self.offsets[j + 1]);
            let Some(l) = cholesky(factored[start]) else { return false; };
            let inv = l.inverse();
            factored[start] = inv;
            for v in &mut factored[start + 1..] { *v *= inv.transpose(); }
            for (p, (&k, &b)) in col[1..].iter().zip(&factored[start + 1..]).enumerate() {
                let b = b.transpose();
                for (&i, &c) in col[p + 1..].iter().zip(&factored[start + p + 1..]) {
                    rest[self.index(i, k) - self.offsets[j + 1]] -= c * b;
                }
            }
        }
        for (j, col) in self.columns.iter().enumerate() {
            let start = self.offsets[j];
            rhs[j] = a[start] * rhs[j];
            let x = rhs[j];
            for (&i, &l) in col[1..].iter().zip(&a[start + 1..]) { rhs[i] -= l * x; }
        }
        for (j, col) in self.columns.iter().enumerate().rev() {
            let start = self.offsets[j];
            let mut x = rhs[j];
            for (&i, &l) in col[1..].iter().zip(&a[start + 1..]) { x -= l.transpose() * rhs[i]; }
            rhs[j] = a[start].transpose() * x;
        }
        true
    }
}

fn cholesky(a: M) -> Option<M> {
    let [a, b, c, _, d, e, _, _, f] = a.to_cols_array();
    let x = a.sqrt();
    let y = b / x;
    let z = c / x;
    let u = (d - y * y).sqrt();
    let v = (e - y * z) / u;
    let w = (f - z * z - v * v).sqrt();
    (x > 0. && u > 0. && w > 0. && w.is_finite()).then(|| {
        M::from_cols(V3::new(x, y, z), V3::new(0., u, v), V3::new(0., 0., w))
    })
}

struct Reduced { a: Vec<M>, b: Vec<V3> }
impl Reduced {
    fn clear(&mut self) { self.a.fill(M::ZERO); self.b.fill(V3::ZERO); }
}

struct Camera {
    rows: Range<usize>,
    fixed: bool,
    factor: [[f64; 6]; 6],
    rhs: [f64; 6],
    cross: Vec<(usize, Block)>,
}

pub(super) struct System {
    pattern: Pattern,
    cameras: Vec<Camera>,
    pieces: Vec<Reduced>,
    points: usize,
    lens: usize,
    d: usize,
}

impl System {
    pub(super) fn new(obs: &[Obs], cameras: usize, points: usize, d: usize, lens: usize, anchor: usize) -> Self {
        let n = points + lens.div_ceil(3);
        let mut graph = (0..n).map(|i| BTreeSet::from([i])).collect::<Vec<_>>();
        let mut begin = 0;
        let mut dense = false;
        let cameras = (0..cameras).map(|id| {
            let end = begin + obs[begin..].partition_point(|o| o.camera == id);
            let fixed = id == anchor;
            let rows = begin..end;
            let ids = obs[rows.clone()].iter().map(|o| o.track).chain(points..n);
            if !fixed && !rows.is_empty() && rows.len() == points {dense = true;}
            if !dense && begin != end {
                for (j, key) in ids.clone().enumerate() {
                    if !fixed || key >= points { graph[key].extend(ids.clone().skip(j + 1)); }
                    else { graph[key].extend(points..n); }
                }
            }
            let cross = if fixed || begin == end { Vec::new() }
                else { ids.map(|i| (i, [[0.; 6]; 3])).collect() };
            begin = end;
            Camera { rows, fixed, factor: [[0.; 6]; 6], rhs: [0.; 6], cross }
        }).collect::<Vec<_>>();
        // Symbolic fill is shared by all LM iterations. Lens blocks are last since
        // they touch every point observed in their camera.
        let mut columns = Vec::with_capacity(n);
        let mut offsets = vec![0];
        for j in 0..n {
            let col = if dense {
                (j..n).collect::<Vec<_>>()
            } else {
                let col=std::mem::take(&mut graph[j]).into_iter().collect::<Vec<_>>();
                for (p, &i) in col[1..].iter().enumerate() {graph[i].extend(col[p + 2..].iter().copied());}
                col
            };
            offsets.push(offsets[j] + col.len());
            columns.push(col);
        }
        let blocks = offsets[n];
        let chunks = if obs.len() >= 2048 && blocks <= 65_536 {
            rayon::current_num_threads().min(8).min(cameras.len())
        } else { 1 };
        let pieces = (0..chunks).map(|_| Reduced { a: vec![M::ZERO; blocks], b: vec![V3::ZERO; n] }).collect();
        Self { pattern: Pattern { columns, offsets }, cameras, pieces, points, d, lens }
    }

    pub(super) fn solve(&mut self, j: &[Row], lambda: f64, step: &mut [f64]) -> bool {
        let d = self.d;
        let points = self.points;
        let n = self.pattern.columns.len();
        let index = |i, j| self.pattern.index(i, j);
        let matrix = |a: [V2; 3], b: [V2; 3]| {
            M::from_cols_array_2d(&b.map(|u| a.map(|v| v.dot(u))))
        };
        let chunks = self.cameras.len().div_ceil(self.pieces.len());
        let build = |cameras: &mut [Camera], out: &mut Reduced| {
            out.clear();
            let mut packed = Vec::new();
            for camera in cameras {
                if camera.rows.is_empty() { continue; }
                camera.factor = [[0.; 6]; 6];
                camera.rhs = [0.; 6];
                let rows = &j[camera.rows.clone()];
                let n_lens = n - points;
                for (_, b) in &mut camera.cross[if camera.fixed { 0 } else { rows.len() }..] { *b = [[0.; 6]; 3]; }
                for (i, row) in rows.iter().enumerate() {
                    let p = row.pt;
                    let lens: [[V2; 3]; 3] = std::array::from_fn(|i| row.lens[3 * i..][..3].try_into().unwrap());
                    out.a[index(p, p)] += matrix(row.point, row.point);
                    out.b[p] += V3::from_array(row.point.map(|v| v.dot(row.r)));
                    for u in 0..n_lens {
                        let a = points + u;
                        out.a[index(a, p)] += matrix(lens[u], row.point);
                        out.b[a] += V3::from_array(lens[u].map(|v| v.dot(row.r)));
                        for v in 0..=u { out.a[index(a, points + v)] += matrix(lens[u], lens[v]); }
                    }
                    if camera.fixed { continue; }
                    accumulate(&mut camera.factor, &mut camera.rhs, &row.pose[..d], row.r);
                    camera.cross[i].1 = row.point.map(|v| row.pose.map(|u| v.dot(u)));
                    for u in 0..n_lens {
                        let target = &mut camera.cross[rows.len() + u].1;
                        for (dst, v) in target.iter_mut().zip(lens[u]) {
                            for (x, &p) in dst[..d].iter_mut().zip(&row.pose) { *x += p.dot(v); }
                        }
                    }
                }
                if camera.fixed { continue; }
                factor_block(&mut camera.factor, d, lambda);
                let lower = |b: &mut [f64; 6]| {
                    for i in 0..d { b[i] = (b[i] - dot(&camera.factor[i][..i], &b[..i])) / camera.factor[i][i]; }
                };
                lower(&mut camera.rhs);
                for (_, a) in &mut camera.cross { for v in a { lower(v); } }
                packed.clear();
                for &(i, a) in &camera.cross {
                    let low=M::from_cols_array_2d(&a.map(|x|[x[0],x[1],x[2]]));
                    let high=M::from_cols_array_2d(&a.map(|x|[x[3],x[4],x[5]]));
                    packed.push((i,low,high,low.transpose(),high.transpose()));
                    out.b[i] -= V3::from_array(a.map(|x| dot(&x[..d], &camera.rhs[..d])));
                }
                for (k, &(v, c, e, _, _)) in packed.iter().enumerate() {
                    for &(u, _, _, a, b) in &packed[k..] {
                        out.a[index(u, v)] -= if d==3{a*c}else{a*c+b*e};
                    }
                }
            }
        };
        if self.pieces.len() == 1 {
            build(&mut self.cameras, &mut self.pieces[0]);
        } else {
            self.cameras.par_chunks_mut(chunks).zip(&mut self.pieces).for_each(|(c, p)| build(c, p));
        }
        let (first, rest) = self.pieces.split_first_mut().unwrap();
        for p in rest.iter().take(self.cameras.len().div_ceil(chunks) - 1) {
            for (a, &b) in first.a.iter_mut().zip(&p.a) { *a += b; }
            for (a, &b) in first.b.iter_mut().zip(&p.b) { *a += b; }
        }
        // Damping belongs to the original diagonal, before eliminating cameras.
        for row in j {
            let point = &mut first.a[index(row.pt, row.pt)];
            let [x, y, z] = row.point.map(|v| lambda * v.length_squared());
            point.x_axis.x += x; point.y_axis.y += y; point.z_axis.z += z;
            for (i, vars) in row.lens[..self.lens].chunks(3).enumerate() {
                let a = &mut first.a[index(points + i, points + i)];
                a.x_axis.x += lambda * vars[0].length_squared();
                if vars.len() > 1 { a.y_axis.y += lambda * vars[1].length_squared(); }
                if vars.len() > 2 { a.z_axis.z += lambda * vars[2].length_squared(); }
            }
        }
        for i in 0..n { first.a[index(i, i)] += M::IDENTITY * (lambda * 1e-10); }
        if !self.pattern.factor_solve(&mut first.a, &mut first.b) { return false; }
        let (pose, reduced) = step.split_at_mut(self.cameras.len() * d);
        for (dst, p) in reduced.iter_mut().zip(first.b.iter().flat_map(|v| v.to_array())) { *dst = p; }
        for (camera, out) in self.cameras.iter().zip(pose.chunks_exact_mut(d)) {
            out.fill(0.);
            if camera.fixed || camera.rows.is_empty() { continue; }
            out.copy_from_slice(&camera.rhs[..d]);
            for &(i, ref a) in &camera.cross {
                for (row, k) in a.iter().zip(first.b[i].to_array()) {
                    for (v, &x) in out.iter_mut().zip(row) { *v -= x * k; }
                }
            }
            for i in (0..d).rev() {
                let remainder = camera.factor[i + 1..d].iter().zip(&out[i + 1..]).map(|(row, &b)| row[i] * b).sum::<f64>();
                out[i] = (out[i] - remainder) / camera.factor[i][i];
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_camera_elimination_matches_dense_normal_equations() {
        // The first visibility pattern needs symbolic fill; the second has a full camera clique.
        let sparse: [&[usize];4]=[&[0,2],&[0,1],&[0,2],&[0,3]];
        let dense: [&[usize];4]=[&[0,2],&[0,1,2,3],&[0,2],&[0,3]];
        for (frames,d,lens) in [sparse,dense].into_iter().flat_map(|f|[(f,3,0),(f,6,4)]) {
            let obs = frames.into_iter().enumerate().flat_map(|(camera, tracks)| {
                tracks.iter().copied().map(move |track| Obs { camera, track, xy: V2::ZERO, weight: 1. })
            }).collect::<Vec<_>>();
            let rows = obs.iter().map(|o| {
                let j = |i:usize| {
                    let x=(i+19*o.camera+7*o.track) as f64;
                    V2::new((x*0.83).sin(),(x*1.17).cos())
                };
                Row { pt:o.track, pose: if o.camera==0{[V2::ZERO;6]}else{std::array::from_fn(j)},
                    point: std::array::from_fn(|i|j(i+6)),
                    lens: std::array::from_fn(|i|if i<lens{j(i+9)}else{V2::ZERO}), r:j(18) }
            }).collect::<Vec<_>>();
            let lambda=0.01;
            let g=4*d+12;
            let n=g+lens;
            let mut dense=vec![0.;n*n];
            let mut want=vec![0.;n];
            let mut jac=vec![V2::ZERO;n];
            for (o,row) in obs.iter().zip(&rows) {
                jac.fill(V2::ZERO);
                jac[o.camera*d..][..d].copy_from_slice(&row.pose[..d]);
                jac[4*d+o.track*3..][..3].copy_from_slice(&row.point);
                jac[g..].copy_from_slice(&row.lens[..lens]);
                for (i,&a) in jac.iter().enumerate(){
                    want[i]+=a.dot(row.r);
                    for (j,&b) in jac.iter().enumerate(){dense[i*n+j]+=a.dot(b);}
                }
            }
            for i in 0..n {dense[i*n+i]+=lambda*dense[i*n+i].max(1e-10);}
            assert!(super::super::solve_linear(&mut dense,&mut want));
            let mut have=vec![0.;n];
            assert!(System::new(&obs,4,4,d,lens,0).solve(&rows,lambda,&mut have));
            for (i,(&a,&b)) in have.iter().zip(&want).enumerate() {
                assert!((a-b).abs()<1e-8, "step {i}: {a} vs {b}");
            }
        }
    }
}
