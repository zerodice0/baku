pub(super) type Point = [f32; 3];

pub(super) fn bezier(
    points: &[Point],
    radii: &[f32],
    left: &[Point],
    right: &[Point],
    cyclic: bool,
    resolution: usize,
    out: &mut Vec<Point>,
    widths: &mut Vec<f32>,
) {
    if points.is_empty() {
        return;
    }
    for i in 0..points.len() - usize::from(!cyclic) {
        let j = (i + 1) % points.len();
        for k in 0..resolution {
            let t = k as f32 / resolution as f32;
            let q = 1. - t;
            out.push(std::array::from_fn(|a| {
                q * q * q * points[i][a]
                    + 3. * q * q * t * right[i][a]
                    + 3. * q * t * t * left[j][a]
                    + t * t * t * points[j][a]
            }));
            widths.push(radii[i] * q + radii[j] * t);
        }
    }
    if !cyclic {
        out.push(*points.last().unwrap());
        widths.push(*radii.last().unwrap());
    }
}

/// Blender's knots for the implicit knot modes. Imported Alembic samples use
/// normal or endpoint knots, but Blender users can also author the Bézier modes.
pub(super) fn knots(n: usize, order: usize, cyclic: bool, mode: u8) -> Vec<f32> {
    let bezier = matches!(mode, 2 | 3);
    let endpoint = matches!(mode, 1 | 3);
    let repeat = if bezier { order - 1 } else { 1 };
    let head = if endpoint {
        order - usize::from(cyclic)
    } else if bezier {
        repeat.min(2)
    } else {
        1
    };
    let tail = if cyclic {
        2 * order - 1
    } else if endpoint {
        order
    } else {
        0
    };
    let mut values = vec![0.; n + order + if cyclic { order - 1 } else { 0 }];
    let mut left = head;
    let offset = usize::from(endpoint && cyclic);
    let mut knot = offset as f32;
    let end = values.len() - tail;
    for val in &mut values[offset..end] {
        *val = knot;
        left -= 1;
        if left == 0 {
            knot += 1.;
            left = repeat;
        }
    }
    for i in 0..tail {
        values[end + i] = knot + values[i];
    }
    values
}

pub(super) fn nurbs(
    points: &[Point],
    radii: &[f32],
    weights: &[f32],
    order: usize,
    mode: u8,
    custom: &[f32],
    cyclic: bool,
    resolution: usize,
    out: &mut Vec<Point>,
    widths: &mut Vec<f32>,
) {
    let n = points.len();
    if order < 2
        || n < order
        || mode > 4
        || (mode == 2 && n <= order)
        || (matches!(mode, 2 | 3) && cyclic && n % (order - 1) != 0)
    {
        out.extend_from_slice(points);
        widths.extend_from_slice(radii);
        return;
    }
    let knots = if mode == 4 && custom.len() == n + order {
        let mut values = custom.to_vec();
        if cyclic {
            let shift = custom[custom.len() - 1] - custom[order - 1];
            values.extend(custom[order..2 * order - 1].iter().map(|x| x + shift));
        }
        values
    } else {
        knots(n, order, cyclic, if mode == 4 { 0 } else { mode })
    };
    let end = n + if cyclic { order - 1 } else { 0 };
    let mut d = vec![[0.; 5]; order];
    let mut sample = |span: usize, t: f32| {
        let start = span + 1 - order;
        for (k, p) in d.iter_mut().enumerate() {
            let i = (start + k) % n;
            let w = weights.get(i).copied().unwrap_or(1.);
            *p = [
                points[i][0] * w,
                points[i][1] * w,
                points[i][2] * w,
                radii[i] * w,
                w,
            ];
        }
        // De Boor in homogeneous coordinates.
        for r in 1..order {
            for j in (r..order).rev() {
                let i = start + j;
                let length = knots[i + order - r] - knots[i];
                let a = if length > 0. {
                    (t - knots[i]) / length
                } else {
                    0.
                };
                for k in 0..5 {
                    d[j][k] = (1. - a) * d[j - 1][k] + a * d[j][k];
                }
            }
        }
        let [x, y, z, r, w] = d[order - 1];
        let iw = if w == 0. { 0. } else { w.recip() };
        out.push([x * iw, y * iw, z * iw]);
        widths.push(r * iw);
    };
    let mut last = None;
    for span in order - 1..end {
        let a = knots[span];
        let step = (knots[span + 1] - a) / resolution as f32;
        if step <= 0. {
            continue;
        }
        for i in 0..resolution {
            sample(span, a + i as f32 * step);
        }
        last = Some(span);
    }
    if !cyclic && let Some(span) = last {
        sample(span, knots[span + 1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parity_alembic_non_uniform_custom_knots_match_blender_native() {
        let mut positions = Vec::new();
        let mut widths = Vec::new();
        nurbs(
            &[
                [0., 0., 0.],
                [0., 0., 1.],
                [2., 1., 0.],
                [3., 1., 1.],
                [4., 0., 0.],
            ],
            &[1.; 5],
            &[1., 0.75, 1., 0.5, 1.],
            3,
            4,
            &[0., 0., 0., 0.1, 0.8, 1., 1., 1.],
            false,
            12,
            &mut positions,
            &mut widths,
        );
        assert_eq!(positions.len(), 37);
        // Blender 5.3.1 Curve to Mesh with no profile, after re-opening the
        // native CurvesGeometry with a non-uniform rational knot vector.
        for (i, expected) in [
            (6, [0.076190494, 0.038095247, 0.65714294]),
            (18, [1.7277379, 0.8065506, 0.30808598]),
            (30, [3.2978718, 0.61702144, 0.531915]),
        ] {
            for (a, b) in positions[i].into_iter().zip(expected) {
                assert!((a - b).abs() < 1e-6, "point {i}: {a} != {b}");
            }
        }
    }

    #[test]
    fn parity_alembic_rational_quadratic_and_bezier_midpoints() {
        let mut p = Vec::new();
        let mut r = Vec::new();
        nurbs(
            &[[1., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
            &[1.; 3],
            &[1., std::f32::consts::FRAC_1_SQRT_2, 1.],
            3,
            1,
            &[],
            false,
            2,
            &mut p,
            &mut r,
        );
        assert_eq!(p.len(), 3);
        assert!((p[1][0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert!((p[1][1] - p[1][0]).abs() < 1e-6);
        p.clear();
        r.clear();
        bezier(
            &[[0., 0., 0.], [2., 0., 0.]],
            &[1., 3.],
            &[[0., 0., 0.], [2., 2., 0.]],
            &[[0., 2., 0.], [2., 0., 0.]],
            false,
            2,
            &mut p,
            &mut r,
        );
        assert_eq!(p[1], [1., 1.5, 0.]);
        assert_eq!(r[1], 2.);
    }
}
