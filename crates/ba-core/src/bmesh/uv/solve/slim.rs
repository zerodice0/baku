//! SLIM symmetric Dirichlet parameterization: convex MVC initialization, a
//! reweighted ARAP proxy, and an orientation-preserving line search.

use super::{ChartMesh, cholesky::BlockFactor, dot, metric, pcg};
use glam::{DMat2, DVec2};
use std::f64::consts::TAU;

fn initialize(mesh: &ChartMesh) -> Option<Vec<DVec2>> {
    let n = mesh.coords.len();
    let mut edges = Vec::with_capacity(mesh.tris.len() * 3);
    for (i, &[a, b, c]) in mesh.tris.iter().enumerate() {
        let face_order = u64::from(mesh.parametric_order.get(i).copied().unwrap_or(u32::MAX));
        for (corner, (a, b)) in [(a, b), (b, c), (c, a)].into_iter().enumerate() {
            edges.push((a.min(b), a.max(b), a, b, 3 * face_order + corner as u64));
        }
    }
    edges.sort_unstable();
    let mut next = vec![usize::MAX; n];
    let mut priority = vec![0; n];
    for sides in edges.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
        if let [(_, _, a, b, order)] = sides {
            next[*a] = *b;
            priority[*a] = *order;
        }
    }
    let mut ring = Vec::new();
    let mut outer = Vec::new();
    let mut perimeter = 0.;
    let mut outer_priority = 0;
    for first in 0..n {
        let mut a = first;
        let mut length = 0.;
        ring.clear();
        while next[a] != usize::MAX {
            let b = std::mem::replace(&mut next[a], usize::MAX);
            ring.push(a);
            length += mesh.points[a].distance(mesh.points[b]);
            a = b;
        }
        if a != first || ring.len() < 3 { continue; }
        let start = (0..ring.len()).max_by_key(|&i| priority[ring[i]]).unwrap();
        let order = priority[ring[start]];
        if length > perimeter || length == perimeter && order > outer_priority {
            perimeter = length;
            outer_priority = order;
            ring.rotate_left(start);
            std::mem::swap(&mut outer, &mut ring);
        }
    }
    if outer.is_empty() { return None; }
    let mut uv = vec![DVec2::ZERO; n];
    let mut fixed = vec![false; n];
    let step = TAU / outer.len() as f64;
    for (i, v) in outer.into_iter().enumerate() {
        let (y, x) = (step * i as f64).sin_cos();
        uv[v] = DVec2::new(x, y) * 0.5 + 0.5;
        fixed[v] = true;
    }
    if fixed.iter().all(|&f| f) { return Some(uv); }
    // The mean-value equations are directed and row-normalized. Solving them
    // directly avoids squaring their condition number in the normal equations.
    let mut arcs = Vec::with_capacity(mesh.tris.len() * 6);
    let mut sum = vec![0.; n];
    for &t in &mesh.tris {
        for r in 0..3 {
            let [i, j, k] = [t[r], t[(r + 1) % 3], t[(r + 2) % 3]];
            if fixed[i] { continue; }
            let a = mesh.points[j] - mesh.points[i];
            let b = mesh.points[k] - mesh.points[i];
            let (la, lb) = (a.length(), b.length());
            let cross = a.cross(b).length();
            let dot = a.dot(b);
            // Equivalent half-angle formulas with the non-cancelling numerator.
            let half_tan = if dot >= 0. { cross / (la*lb + dot) } else { (la*lb - dot) / cross };
            for (v, d) in [(j, la), (k, lb)] {
                let weight = half_tan / d;
                sum[i] += weight;
                arcs.push((i, v, weight));
            }
        }
    }
    let mut known = vec![DVec2::ZERO; n];
    arcs.sort_unstable_by_key(|&(i, j, _)| (i, j));
    let mut count = 0;
    for index in 0..arcs.len() {
        let (i, j, w) = arcs[index];
        if count != 0 && (arcs[count - 1].0, arcs[count - 1].1) == (i, j) {
            arcs[count - 1].2 += w;
        } else {
            arcs[count] = (i, j, w);
            count += 1;
        }
    }
    arcs.truncate(count);
    arcs.retain_mut(|(i, j, weight)| {
        *weight /= sum[*i];
        if fixed[*j] { known[*i] += uv[*j] * *weight; false }
        else { true }
    });
    let mut rhs = vec![0.; n];
    let mut x = rhs.clone();
    let mut work: [Vec<f64>; 6] = std::array::from_fn(|_| vec![0.; n]);
    for axis in 0..2 {
        for i in 0..n { rhs[i] = known[i][axis]; x[i] = if fixed[i] {0.}else{0.5}; }
        let apply = |a: &[f64], out: &mut [f64]| {
            out.copy_from_slice(a);
            for &(i, j, w) in &arcs { out[i] -= w * a[j]; }
        };
        if !bicgstab(&rhs, &mut x, &mut work, apply) {
            let mut diag = vec![1.; n];
            for &(i, j, w) in &arcs {
                diag[j] += w * w;
                rhs[j] -= w * known[i][axis];
            }
            for (x, &fixed) in x.iter_mut().zip(&fixed) { *x = if fixed { 0. } else { 0.5 }; }
            if !pcg(&rhs, &diag, &mut x, |a, out| {
                apply(a, &mut work[0]);
                out.copy_from_slice(&work[0]);
                for &(i, j, w) in &arcs { out[j] -= w * work[0][i]; }
            }) { return None; }
        }
        for (i, p) in uv.iter_mut().enumerate() { if !fixed[i] { p[axis] = x[i]; } }
    }
    Some(uv)
}

fn bicgstab(
    rhs: &[f64], x: &mut [f64], work: &mut [Vec<f64>; 6],
    apply: impl Fn(&[f64], &mut [f64]),
) -> bool {
    let [r, shadow, p, v, s, t] = work;
    apply(x, v);
    for ((r, &b), &a) in r.iter_mut().zip(rhs).zip(v.iter()) { *r = b - a; }
    shadow.copy_from_slice(r);
    let target = dot(r, r) * 1e-24;
    if target == 0. { return true; }
    p.fill(0.);
    v.fill(0.);
    let (mut previous, mut alpha, mut omega) = (1., 1., 1.);
    for _ in 0..rhs.len().clamp(32, 3000) {
        let rho = dot(shadow, r);
        if rho == 0. || omega == 0. || !rho.is_finite() { break; }
        let beta = (rho / previous) * (alpha / omega);
        for ((p, &r), &v) in p.iter_mut().zip(r.iter()).zip(v.iter()) { *p = r + beta * (*p - omega * v); }
        apply(p, v);
        let denominator = dot(shadow, v);
        if denominator == 0. || !denominator.is_finite() { break; }
        alpha = rho / denominator;
        for ((s, &r), &v) in s.iter_mut().zip(r.iter()).zip(v.iter()) { *s = r - alpha * v; }
        for (x, &p) in x.iter_mut().zip(p.iter()) { *x += alpha * p; }
        if dot(s, s) <= target { return true; }
        apply(s, t);
        let denominator = dot(t, t);
        if denominator == 0. || !denominator.is_finite() { break; }
        omega = dot(t, s) / denominator;
        for (((x, r), &s), &t) in x.iter_mut().zip(r.iter_mut()).zip(s.iter()).zip(t.iter()) {
            *x += omega * s;
            *r = s - omega * t;
        }
        if dot(r, r) <= target { return true; }
        previous = rho;
    }
    false
}

fn place_pins(uv: &mut [DVec2], pinned: &[(usize, DVec2)], no_flip: bool) -> Option<bool> {
    let (mat, source, target, flip) = match pinned {
        [] => return Some(false),
        &[(i, p)] => (DMat2::IDENTITY, uv[i], p, false),
        &[(i, p), (j, q)] => {
            let a = uv[i] - uv[j];
            let b = p - q;
            if a.length_squared() == 0. || b.length_squared() == 0. { return None; }
            let cos = a.normalize().dot(b.normalize()).clamp(-1., 1.);
            let sin = (1. - cos * cos).sqrt();
            (DMat2::from_cols(DVec2::new(cos, sin), DVec2::new(-sin, cos)) * (b.length() / a.length()), uv[i], p, false)
        }
        pins => {
            let count = pins.len() as f64;
            let source = pins.iter().map(|&(i, _)| uv[i]).sum::<DVec2>() / count;
            let target = pins.iter().map(|&(_, p)| p).sum::<DVec2>() / count;
            let mut cross = DMat2::ZERO;
            let mut norm = 0.;
            let mut dot = 0.;
            for &(i, p) in pins {
                let a = uv[i] - source;
                let b = p - target;
                cross.x_axis += b * a.x;
                cross.y_axis += b * a.y;
                norm += a.length_squared();
                dot += a.dot(b);
            }
            if norm == 0. || dot == 0. {return None;}
            let flip = !no_flip && cross.determinant() < 0.;
            if flip { cross.y_axis = -cross.y_axis; }
            let mut mat = polar(cross) * (dot / norm).abs();
            if flip { mat.y_axis = -mat.y_axis; }
            (mat, source, target, flip)
        }
    };
    for p in uv { *p = mat * (*p - source) + target; }
    Some(flip)
}

fn polar(a: DMat2) -> DMat2 {
    let u = DVec2::new(a.x_axis.x + a.y_axis.y, a.x_axis.y - a.y_axis.x).try_normalize().unwrap_or(DVec2::X);
    DMat2::from_cols(u, u.perp())
}

struct Face {
    ids: [usize; 3],
    grad: [DVec2; 3],
    area: f64,
    weight: f64,
}
impl Face {
    fn jacobian(&self, xy: impl Fn(usize) -> DVec2) -> DMat2 {
        let [a, b, c] = self.ids.map(xy);
        let [u, v] = [b - a, c - a];
        DMat2::from_cols(u * self.grad[1].x + v * self.grad[2].x, u * self.grad[1].y + v * self.grad[2].y)
    }
}

fn loss(faces: &[Face], uv: &[DVec2], pins: &[(usize,DVec2)], l: f64) -> (f64, f64, f64) {
    let mut a = 0.;
    let mut b = 0.;
    for f in faces {
        let j = f.jacobian(|i| uv[i]) * (f.weight * l);
        let norm = j.x_axis.length_squared() + j.y_axis.length_squared();
        a += f.area * norm;
        b += f.area * norm / j.determinant().powi(2);
    }
    let soft = pins.iter().map(|&(i, target)| uv[i].distance_squared(target)).sum::<f64>() * 1e101;
    (a + b + soft, a, b)
}

fn isotropic_proxy(j: DMat2) -> Option<DMat2> {
    let a = j.x_axis.x.powi(2) + j.y_axis.x.powi(2);
    let b = j.x_axis.x * j.x_axis.y + j.y_axis.x * j.y_axis.y;
    let c = j.x_axis.y.powi(2) + j.y_axis.y.powi(2);
    let gap = (a - c).hypot(2. * b);
    let s = ((a + c + gap) * 0.5).sqrt();
    let t = j.determinant().abs() / s;
    if !(t > 0.) { return None; }
    // Squared IRLS weights WᵀW. The quotient (s - s⁻³)/(s - 1)
    // simplifies to 1 + s⁻¹ + s⁻² + s⁻³ outside Blender's unit branch.
    let squared = |s:f64| if (s - 1.).abs() < 1e-8 { 1. } else { let q = 1. / s; 1. + q * (1. + q * (1. + q)) };
    let base = squared(t);
    if gap == 0. { return Some(DMat2::from_diagonal(DVec2::splat(base))); }
    // Apply the weights through the eigenprojectors of J Jᵀ directly. Compute
    // the smaller diagonal without subtracting nearly equal eigenvalues.
    let major = squared(s);
    let cross = b/gap;
    let small = (2.*cross) * (b/(gap + (a-c).abs()));
    let large = 1. - small;
    let (p,q) = if a >= c { (large,small) } else { (small,large) };
    let off = (major-base)*cross;
    Some(DMat2::from_cols(DVec2::new(major*p+base*q, off), DVec2::new(off, major*q+base*p)))
}

fn first_zero(a: f64, b: f64, c: f64) -> f64 {
    if a == 0. { return if b * c < 0. { -c / b } else { f64::INFINITY }; }
    let d = b * b - 4. * a * c;
    if d <= 0. { return f64::INFINITY; }
    let q = -(b + d.sqrt().copysign(b)) * 0.5;
    [q / a, c / q].into_iter().filter(|&x| x > 0.).fold(f64::INFINITY, f64::min)
}

pub(super) fn solve(mesh: &mut ChartMesh, iterations: usize, no_flip: bool, weights: &[f32], influence: f64, live: bool) -> Option<()> {
    const PROXIMAL: f64 = 0.0001;
    let mut uv = if live {mesh.coords.clone()}else{initialize(mesh)?};
    let mut pins: Vec<_> = mesh.pinned.iter().enumerate().filter(|&(_, &p)| p).map(|(i, _)| (i, mesh.coords[i])).collect();
    if iterations == 0 && pins.is_empty() && !mesh.tris.is_empty() {
        mesh.coords = uv;
        return Some(());
    }
    if !live && pins.len() > 1 {
        let order = mesh.vertex_order();
        pins.sort_unstable_by_key(|&(i, _)| std::cmp::Reverse(order[i]));
    }
    let flip = if live {
        let area=mesh.tris.iter().map(|&[a,b,c]|(uv[b]-uv[a]).perp_dot(uv[c]-uv[a])).sum::<f64>();
        area<0.
    }else{place_pins(&mut uv, &pins, no_flip)?};
    let faces: Vec<_> = mesh.tris.iter().map(|&ids| {
        let [l, u, h] = metric(ids.map(|i| mesh.points[i])).unwrap();
        let y = if flip { -h } else { h };
        let grad = [DVec2::new(-1./l, (u/l-1.)/y), DVec2::new(1./l,-u/(l*y)), DVec2::new(0.,1./y)];
        let weight=if weights.is_empty(){1.}else{
            let mean=(weights[ids[0]]+weights[ids[1]]+weights[ids[2]])/3.;
            f64::from((1.+influence).powf(f64::from(2.*(1.-mean-0.5))) as f32)
        };
        Face { ids, grad, area:l*h*0.5, weight }
    }).collect();
    let mesh_area: f64 = faces.iter().map(|f| f.area).sum();
    if mesh_area == 0. { return None; }
    let map_area = if pins.is_empty() { mesh_area } else {
        faces.iter().map(|f| { let [a,b,c]=f.ids.map(|i|uv[i]); (b-a).perp_dot(c-a) * if flip { -0.5 } else { 0.5 } }).sum::<f64>().abs()
    };
    if map_area == 0. { return None; }
    let geometry_scale = (map_area / mesh_area).sqrt();
    let mut gradient_scale = geometry_scale.recip();
    let proximal = PROXIMAL / geometry_scale.powi(2);
    let n = uv.len();
    let mut proxy = vec![DMat2::ZERO; faces.len()];
    let mut diagonal = vec![DMat2::ZERO; n];
    let mut rhs = vec![DVec2::ZERO; n];
    let mut factor = (iterations != 0).then(|| BlockFactor::new(&mesh.points, &mesh.tris, &mesh.pinned)).flatten();
    let mut iterative = None;
    let mut dest = uv.clone();
    let mut proposal = uv.clone();
    let mut energy = loss(&faces,&uv,&pins,gradient_scale).0;
    for _ in 0..iterations {
        diagonal.fill(DMat2::from_diagonal(DVec2::splat(proximal)));
        if let Some(factor) = &mut factor { factor.clear(); }
        for (r, &p) in rhs.iter_mut().zip(&uv) { *r=p*proximal; }
        for (f, h) in faces.iter().zip(&mut proxy) {
            let weight = f.weight * gradient_scale;
            let j = f.jacobian(|i| uv[i]) * weight;
            let g = isotropic_proxy(j)? * f.area;
            let fixed = f.jacobian(|i| if mesh.pinned[i] { mesh.coords[i] } else { DVec2::ZERO });
            let target = g * (polar(j) - fixed * weight) * weight;
            *h = g * (weight*weight);
            for k in 0..3 {
                let v = f.ids[k];
                if mesh.pinned[v] {continue;}
                let d = f.grad[k];
                rhs[v] += target*d;
                diagonal[v] += *h*d.length_squared();
                if let Some(factor) = &mut factor {
                    for j in 0..k {
                        let u = f.ids[j];
                        if !mesh.pinned[u] { factor.add_edge(v, u, *h*d.dot(f.grad[j])); }
                    }
                }
            }
        }
        if !factor.as_mut().is_some_and(|f| f.solve(&diagonal, &rhs, &mut dest)) {
            // The matrix-free path bounds memory on very large charts and is
            // also useful if a degenerate chart loses definiteness in LDLᵀ.
            let (d, b, x) = iterative.get_or_insert_with(|| (vec![0.; 2*n], vec![0.; 2*n], vec![0.; 2*n]));
            for i in 0..n {
                d[2*i]=diagonal[i].x_axis.x; d[2*i+1]=diagonal[i].y_axis.y;
                b[2*i]=rhs[i].x; b[2*i+1]=rhs[i].y;
                x[2*i]=uv[i].x; x[2*i+1]=uv[i].y;
            }
            if !pcg(b,d,x,|x,out| {
                for (v,&p) in out.iter_mut().zip(x) {*v=p*proximal;}
                for (f,h) in faces.iter().zip(&proxy) {
                    let j=f.jacobian(|i|if mesh.pinned[i]{DVec2::ZERO}else{DVec2::new(x[2*i],x[2*i+1])});
                    let a=*h*j;
                    for k in 0..3 {
                        let i=f.ids[k];
                        if !mesh.pinned[i] {let r=a*f.grad[k];out[2*i]+=r.x;out[2*i+1]+=r.y;}
                    }
                }
            }) {return None;}
            for (p, q) in dest.iter_mut().zip(x.chunks_exact(2)) { *p = DVec2::new(q[0], q[1]); }
        }
        for (i,p) in dest.iter_mut().enumerate() {
            if mesh.pinned[i] { *p = mesh.coords[i]; }
        }
        let mut alpha = 1.0f64;
        for f in &faces {
            let [a,b,c]=f.ids.map(|i|uv[i]);
            let [i,j,k]=f.ids.map(|i|dest[i]-uv[i]);
            let [e,g]=[b-a,c-a];
            let [u,v]=[j-i,k-i];
            alpha=alpha.min(0.8*first_zero(u.perp_dot(v),e.perp_dot(v)+u.perp_dot(g),e.perp_dot(g)));
        }
        for _ in 0..12 {
            for ((p,&a),&b) in proposal.iter_mut().zip(&uv).zip(&dest) {*p=a+(b-a)*alpha;}
            let e = loss(&faces,&proposal,&pins,gradient_scale).0;
            if e < energy {energy=e;std::mem::swap(&mut uv,&mut proposal);break;}
            alpha *= 0.5;
        }
        if !pins.is_empty() {
            let (_,a,b)=loss(&faces,&uv,&pins,gradient_scale);
            gradient_scale *= (b/a).sqrt().sqrt();
            energy=loss(&faces,&uv,&pins,gradient_scale).0;
        }
    }
    mesh.coords=uv;
    Some(())
}
