pub(crate) fn solve_linear(a: &mut [f64], b: &mut [f64]) -> bool {
    let n = b.len();
    for k in 0..n {
        let p = (k..n).max_by(|&i, &j| a[i*n+k].abs().total_cmp(&a[j*n+k].abs())).unwrap();
        let pivot = a[p*n+k];
        if !pivot.is_finite() || pivot.abs() < 1e-25 { return false; }
        if p != k {
            for j in k..n { a.swap(p*n+j, k*n+j); }
            b.swap(p,k);
        }
        for i in k+1..n {
            let m = a[i*n+k] / pivot;
            for j in k+1..n { a[i*n+j] -= m * a[k*n+j]; }
            b[i] -= m * b[k];
        }
    }
    for i in (0..n).rev() {
        for j in i+1..n { b[i] -= a[i*n+j] * b[j]; }
        b[i] /= a[i*n+i];
    }
    b.iter().all(|v| v.is_finite())
}

pub(crate) fn outer<const N: usize>(m: &mut [[f64;N];N], v: [f64;N]) {
    for i in 0..N { for j in 0..N { m[i][j] += v[i] * v[j]; } }
}

// Jacobi diagonalization for the small symmetric design matrices in DLT.
pub(crate) fn eigen<const N: usize>(mut a: [[f64;N];N]) -> ([f64;N], [[f64;N];N]) {
    let mut v: [[f64;N];N] = std::array::from_fn(|i| std::array::from_fn(|j| if i==j {1.} else {0.}));
    let scale = (0..N).map(|i| a[i][i].abs()).fold(0.,f64::max);
    for _ in 0..64 {
        let mut changed = false;
        for p in 0..N { for q in p+1..N {
            let apq = a[p][q];
            if apq.abs() <= scale * 2e-16 { continue; }
            changed = true;
            let d = (a[q][q] - a[p][p]) / (2. * apq);
            let t = d.signum() / (d.abs() + d.hypot(1.));
            let c = 1. / t.hypot(1.);
            let s = t*c;
            a[p][p] -= t*apq;
            a[q][q] += t*apq;
            a[p][q] = 0.; a[q][p] = 0.;
            for k in 0..N {
                if k != p && k != q {
                    let (x,y) = (a[k][p], a[k][q]);
                    a[k][p] = c*x - s*y; a[p][k] = a[k][p];
                    a[k][q] = s*x + c*y; a[q][k] = a[k][q];
                }
                let (x,y) = (v[k][p],v[k][q]);
                v[k][p] = c*x - s*y; v[k][q] = s*x + c*y;
            }
        }}
        if !changed { break; }
    }
    (std::array::from_fn(|i| a[i][i]), v)
}

pub(crate) fn null<const N: usize>(a: [[f64;N];N]) -> [f64;N] {
    let (l,v) = eigen(a);
    let i = (0..N).min_by(|&i,&j| l[i].total_cmp(&l[j])).unwrap();
    std::array::from_fn(|k| v[k][i])
}
