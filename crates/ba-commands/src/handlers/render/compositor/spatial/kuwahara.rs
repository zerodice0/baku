use glam::{Vec2, Vec3, Vec4};

use super::super::pixels::{Data, Pixel, Shape, frame_pixels};
use super::gaussian;

pub(super) fn apply<'a>(a: &[Data<'a>]) -> Data<'a> {
    let input = a[0].realized();
    let Some((shape, pixels)) = input.plane() else { return input; };
    let setting = |i: usize| a[i].constant("Setting").unwrap_or([0.; 4])[0];
    let radius = a[1].constant("Size").ok().map(|v| v[0].max(0.));
    let output = if setting(2) == 1. {
        let eccentricity = 1. / setting(5).clamp(0.01, 2.);
        if radius.is_some_and(|r| r * (1. + 1. / eccentricity) < 1.) { return input; }
        anisotropic(shape, pixels, &a[1], setting(3).max(0.) as i32, setting(4).clamp(0., 1.).powi(2) * 16., eccentricity)
    } else {
        if radius.is_some_and(|r| r < 1.) { return input; }
        let table = (setting(6) == 0. && radius.is_none_or(|r| r > 5.)).then(|| integral(shape, pixels));
        frame_pixels(shape, |x, y| classic(shape, pixels, table.as_deref(), x, y, a[1].pixel(shape, x, y)[0].max(0.) as usize))
    };
    Data::owned(shape, output)
}

fn integral(shape: Shape, pixels: &[Pixel]) -> Vec<(Vec4, Vec4)> {
    let mut table = vec![(Vec4::ZERO, Vec4::ZERO); shape.len()];
    for y in (0..shape.h).rev() {
        let (mut sum, mut squares) = (Vec4::ZERO, Vec4::ZERO);
        for x in 0..shape.w {
            let i = y * shape.w + x;
            let v = Vec4::from_array(pixels[i]);
            sum += v;
            squares += v * v;
            let previous = if y + 1 < shape.h { table[i + shape.w] } else { (Vec4::ZERO, Vec4::ZERO) };
            table[i] = (sum + previous.0, squares + previous.1);
        }
    }
    table
}

fn classic(shape: Shape, pixels: &[Pixel], table: Option<&[(Vec4, Vec4)]>, x: usize, y: usize, radius: usize) -> Pixel {
    let mut variance = f32::MAX;
    let mut selected = Vec4::from_array(pixels[y * shape.w + x]);
    for up in [false, true] {
        for right in [false, true] {
            let (xmin, xmax) = if right { (x, x.saturating_add(radius).min(shape.w - 1)) } else { (x.saturating_sub(radius), x) };
            let (ymin, ymax) = if up { (y.saturating_sub(radius), y) } else { (y, y.saturating_add(radius).min(shape.h - 1)) };
            let (mut mean, mut square) = if let Some(table) = table {
                let get = |x: Option<usize>, y: usize| x.filter(|_| y < shape.h)
                    .map_or((Vec4::ZERO, Vec4::ZERO), |x| table[y * shape.w + x]);
                let p = get(Some(xmax), ymin);
                let q = get(xmin.checked_sub(1), ymin);
                let r = get(Some(xmax), ymax + 1);
                let s = get(xmin.checked_sub(1), ymax + 1);
                (p.0 - q.0 - r.0 + s.0, p.1 - q.1 - r.1 + s.1)
            } else {
                let (mut mean, mut square) = (Vec4::ZERO, Vec4::ZERO);
                for dy in 0..=ymax - ymin {
                    let v = if up { y - dy } else { y + dy };
                    for dx in 0..=xmax - xmin {
                        let u = if right { x + dx } else { x - dx };
                        let p = Vec4::from_array(pixels[v * shape.w + u]);
                        mean += p;
                        square += p * p;
                    }
                }
                (mean, square)
            };
            let count = ((xmax - xmin + 1) * (ymax - ymin + 1)) as f32;
            mean /= count;
            square /= count;
            let v = (square - mean * mean).truncate().element_sum();
            if v < variance { (variance, selected) = (v, mean); }
        }
    }
    selected.to_array()
}

fn anisotropic(shape: Shape, pixels: &[Pixel], size: &Data<'_>, uniformity: i32, sharpness: f32, eccentricity: f32) -> Vec<Pixel> {
    let get = |x: isize, y: isize| Vec4::from_array(pixels[y.clamp(0, shape.h as isize - 1) as usize * shape.w
        + x.clamp(0, shape.w as isize - 1) as usize]);
    let tensor = frame_pixels(shape, |x, y| {
        let (x, y) = (x as isize, y as isize);
        let p = |u, v| get(x + u, y - v).truncate();
        let w = 0.182;
        let c = 1. - 2. * w;
        let dx = p(-1, 1) * -w + p(-1, 0) * -c + p(-1, -1) * -w
            + p(1, 1) * w + p(1, 0) * c + p(1, -1) * w;
        let dy = p(-1, 1) * w + p(0, 1) * c + p(1, 1) * w
            + p(-1, -1) * -w + p(0, -1) * -c + p(1, -1) * -w;
        let cross = dx.dot(dy);
        [dx.dot(dx), cross, cross, dy.dot(dy)]
    });
    let tensor = if uniformity > 0 { gaussian(shape, &tensor, uniformity as f32) } else { tensor };
    let envelope = 1.5 * std::f32::consts::PI / 8.;
    let (cos_envelope, sin_envelope2) = (envelope.cos(), envelope.sin().powi(2));
    frame_pixels(shape, |x, y| {
        let index = y * shape.w + x;
        let radius = size.pixel(shape, x, y)[0].max(0.);
        if radius == 0. { return pixels[index]; }
        let [xx, xy, _, yy] = tensor[index];
        let mean = (xx + yy) / 2.;
        let root = ((xx - yy).powi(2) + 4. * xy.powi(2)).sqrt() / 2.;
        let (l1, l2) = (mean + root, mean - root);
        let v = Vec2::new(l1 - xx, -xy);
        let dir = if v == Vec2::ZERO { Vec2::ONE } else { v.normalize() };
        let anisotropy = if l1 + l2 > 0. { (l1 - l2) / (l1 + l2) } else { 0. };
        let factor = (eccentricity + anisotropy) / eccentricity;
        let (major, minor) = (factor * radius, radius / factor);
        let perpendicular = Vec2::new(-dir.y, dir.x);
        let bound = (dir * major).powf(2.) + (perpendicular * minor).powf(2.);
        let (bx, by) = (bound.x.sqrt().ceil() as isize, bound.y.sqrt().ceil() as isize);
        let center = Vec4::from_array(pixels[index]);
        let mut colors = [center / 8.; 8];
        let mut squares = [center * center / 8.; 8];
        let mut sums = [1. / 8.; 4];
        let eta = 2. / radius;
        let zeta = (eta + cos_envelope) / sin_envelope2;
        let weights = |p: Vec2| {
            let q = Vec2::splat(eta) - zeta * p * p;
            [p.y + q.x, -p.x + q.y, -p.y + q.x, p.x + q.y].map(|v| v.max(0.).powi(2))
        };
        for j in 0..=by {
            for i in (if j == 0 { 1 } else { -bx })..=bx {
                let offset = Vec2::new(i as f32, j as f32);
                let p = Vec2::new(dir.dot(offset) / major, perpendicular.dot(offset) / minor);
                let r = p.length_squared();
                if r > 1. { continue; }
                let even = weights(p);
                let odd = weights(Vec2::new(p.x - p.y, p.x + p.y) * std::f32::consts::FRAC_1_SQRT_2);
                let sector: [f32; 8] = std::array::from_fn(|k| if k % 2 == 0 { even[k / 2] } else { odd[k / 2] });
                let radial = 0.99963078 + r * (-3.12538948 + r * (4.76244166 + r * (-4.41057815 + r * (2.39937989 - r * 0.58256130))));
                let normalization = radial / sector.into_iter().sum::<f32>();
                let p = get(x as isize + i, y as isize - j);
                let q = get(x as isize - i, y as isize + j);
                for (k, sector) in sector.into_iter().enumerate() {
                    let w = sector * normalization;
                    if w == 0. { continue; }
                    let other = (k + 4) % 8;
                    sums[k % 4] += w;
                    colors[k] += p * w;
                    colors[other] += q * w;
                    squares[k] += (p * p) * w;
                    squares[other] += (q * q) * w;
                }
            }
        }
        let mut sum = 0.;
        let mut weighted = Vec4::ZERO;
        for k in 0..8 {
            let mean = colors[k] / sums[k % 4];
            let v: Vec3 = (squares[k] / sums[k % 4] - mean * mean).abs().truncate();
            let deviation = v.x.sqrt() + v.y.sqrt() + v.z.sqrt();
            let weight = 1. / deviation.max(0.02).powf(sharpness);
            weighted += mean * weight;
            sum += weight;
        }
        if sum == 0. { pixels[index] } else { (weighted / sum).to_array() }
    })
}
