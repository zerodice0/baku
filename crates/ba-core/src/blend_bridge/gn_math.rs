//! Value nodes evaluated element by element: integer, bit, vector, color,
//! rotation and matrix functions, comparisons, hashes and the procedural
//! textures, ported from Blender's multi-functions.

use super::*;

use super::super::node_noise::{hash1, hash2, hash3, hash4, uint_to_float_01};

pub(super) type MapOp = Rc<dyn Fn(&[Rc<Data>], usize) -> Result<Data>>;

/// A field computed row by row from the columns of its arguments.
pub(super) fn map_field(
    kind: Kind,
    args: Vec<Rc<Field>>,
    op: impl Fn(&[Rc<Data>], usize) -> Result<Data> + 'static,
) -> Rc<Field> {
    Rc::new(Field::Map { kind, args, op: Rc::new(op) })
}

pub(super) fn ints(data: &Data) -> Result<&[i32]> {
    match data {
        Data::Int(v) => Ok(v),
        _ => bail!("field type mismatch"),
    }
}

fn value(field: Rc<Field>) -> Value {
    Value::Field(field)
}

fn constf(v: f32) -> Rc<Field> {
    Rc::new(Field::Const(Scalar::Float(v)))
}

fn color_value(rgb: Rc<Field>, alpha: Rc<Field>) -> Value {
    value(Rc::new(Field::Color(rgb, alpha)))
}

/// Blender's `IMB_colormanagement_get_luminance` with the default Rec.709 scene space.
pub(super) fn luminance([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

pub(super) fn luminance_field(rgb: Rc<Field>) -> Rc<Field> {
    map_field(Kind::Float, vec![rgb], |c, n| {
        let v = vectors(&c[0])?;
        Ok(Data::Float((0..n).map(|i| luminance(v[i])).collect()))
    })
}

fn divide_floor(a: i32, b: i32) -> i32 {
    let d = a.wrapping_div(b);
    if a.wrapping_rem(b) != 0 && ((a < 0) != (b < 0)) { d - 1 } else { d }
}

fn mod_periodic(a: i32, b: i32) -> i32 {
    let r = a.wrapping_rem(b);
    if r != 0 && ((r < 0) != (b < 0)) { r + b } else { r }
}

fn gcd(a: i32, b: i32) -> i32 {
    let (mut a, mut b) = (a.unsigned_abs(), b.unsigned_abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a as i32
}

pub(crate) fn integer_math(op: i16, a: i32, b: i32, c: i32) -> i32 {
    let sign = |v: i32| v.signum();
    let safe_div = |a: i32, b: i32| if b != 0 { a.wrapping_div(b) } else { 0 };
    match op {
        0 => a.wrapping_add(b),
        1 => a.wrapping_sub(b),
        2 => a.wrapping_mul(b),
        3 => safe_div(a, b),
        4 => a.wrapping_mul(b).wrapping_add(c),
        5 => {
            if b < 0 {
                if a == 1 || a == -1 { if a < 0 && b & 1 != 0 { -1 } else { 1 } } else { 0 }
            } else {
                let (mut base, mut exp, mut out) = (a, b as u32, 1i32);
                while exp != 0 {
                    if exp & 1 != 0 { out = out.wrapping_mul(base); }
                    base = base.wrapping_mul(base);
                    exp >>= 1;
                }
                out
            }
        }
        6 => if b != 0 { mod_periodic(a, b) } else { 0 },
        7 => a.wrapping_abs(),
        8 => a.min(b),
        9 => a.max(b),
        10 => gcd(a, b),
        11 => {
            let g = gcd(a, b);
            if g == 0 { 0 } else { ((a.unsigned_abs() / g as u32).wrapping_mul(b.unsigned_abs())) as i32 }
        }
        12 => a.wrapping_neg(),
        13 => sign(a),
        14 => if b != 0 { divide_floor(a, b) } else { 0 },
        15 => if b != 0 { divide_floor(a, b.wrapping_neg()).wrapping_neg() } else { 0 },
        16 => {
            let c = b.wrapping_abs();
            if a >= 0 {
                safe_div(a.wrapping_mul(2).wrapping_add(c), c.wrapping_mul(2)).wrapping_mul(sign(b))
            } else {
                safe_div(a.wrapping_neg().wrapping_mul(2).wrapping_add(c), c.wrapping_mul(2))
                    .wrapping_mul(sign(b)).wrapping_neg()
            }
        }
        17 => if b != 0 { a.wrapping_rem(b) } else { 0 },
        _ => 0,
    }
}

fn bit_math(op: i16, a: i32, b: i32) -> i32 {
    match op {
        0 => a & b,
        1 => a | b,
        2 => a ^ b,
        3 => !a,
        4 => {
            let shift = b.clamp(-32, 32);
            let wide = u64::from(a as u32) << 16;
            let out = if shift > 0 { wide << shift } else { wide >> -shift };
            ((out >> 16) as u32) as i32
        }
        5 => {
            let shift = b.rem_euclid(32) as u32;
            (a as u32).rotate_left(shift) as i32
        }
        _ => 0,
    }
}

fn vector_math(op: i32, a: Vec3, b: Vec3, c: Vec3, s: f32) -> (Vec3, f32) {
    let zip = |f: fn(f32, f32) -> f32| Vec3::new(f(a.x, b.x), f(a.y, b.y), f(a.z, b.z));
    let map = |f: fn(f32) -> f32| Vec3::new(f(a.x), f(a.y), f(a.z));
    let safe_div = |a: f32, b: f32| if b != 0.0 { a / b } else { 0.0 };
    let normalized = |v: Vec3| Vec3::from_array(mesh_nodes::normalize(v.to_array()));
    let mut v = Vec3::ZERO;
    let mut f = 0.0;
    match op {
        0 => v = a + b,
        1 => v = a - b,
        2 => v = a * b,
        3 => v = zip(|a, b| if b != 0.0 { a / b } else { 0.0 }),
        4 => v = Vec3::from_array(mesh_nodes::cross(a.to_array(), b.to_array())),
        5 => {
            let len = b.dot(b);
            v = if len != 0.0 { b * (a.dot(b) / len) } else { Vec3::ZERO };
        }
        6 => {
            let n = normalized(b);
            v = a - n * (2.0 * n.dot(a));
        }
        7 => f = a.dot(b),
        8 => f = a.distance(b),
        9 => f = a.length(),
        10 => v = a * s,
        11 => v = normalized(a),
        12 => v = Vec3::new(safe_div(a.x, b.x).floor(), safe_div(a.y, b.y).floor(), safe_div(a.z, b.z).floor()) * b,
        13 => v = map(f32::floor),
        14 => v = map(f32::ceil),
        15 => v = zip(|a, b| if b != 0.0 { a % b } else { 0.0 }),
        16 => v = map(|a| a - a.floor()),
        17 => v = map(f32::abs),
        18 => v = zip(|a, b| if b < a { b } else { a }),
        19 => v = zip(|a, b| if a < b { b } else { a }),
        20 => {
            let wrap = |a: f32, max: f32, min: f32| {
                let range = max - min;
                if range != 0.0 { a - range * ((a - min) / range).floor() } else { min }
            };
            v = Vec3::new(wrap(a.x, b.x, c.x), wrap(a.y, b.y, c.y), wrap(a.z, b.z, c.z));
        }
        21 => v = map(f32::sin),
        22 => v = map(f32::cos),
        23 => v = map(f32::tan),
        24 => {
            let n = normalized(b);
            let dot = n.dot(a);
            let k = 1.0 - s * s * (1.0 - dot * dot);
            v = if k < 0.0 { Vec3::ZERO } else { a * s - n * (s * dot + k.sqrt()) };
        }
        25 => v = if c.dot(b) < 0.0 { a } else { -a },
        26 => v = a * b + c,
        27 => {
            let pow = |a: f32, b: f32| if a < 0.0 && b != (b as i32) as f32 { 0.0 } else { a.powf(b) };
            v = Vec3::new(pow(a.x, b.x), pow(a.y, b.y), pow(a.z, b.z));
        }
        28 => v = map(|a| if a > 0.0 { 1.0 } else if a < 0.0 { -1.0 } else { 0.0 }),
        _ => (),
    }
    (v, f)
}

/// `angle_v3v3` of two directions.
fn angle(a: Vec3, b: Vec3) -> f32 {
    let (a, b) = (
        Vec3::from_array(mesh_nodes::normalize(a.to_array())),
        Vec3::from_array(mesh_nodes::normalize(b.to_array())),
    );
    let asin = |x: f32| x.clamp(-1.0, 1.0).asin();
    if a.dot(b) >= 0.0 {
        2.0 * asin((a - b).length() / 2.0)
    } else {
        std::f32::consts::PI - 2.0 * asin((a + b).length() / 2.0)
    }
}

fn ordered<T: PartialOrd>(op: i32, a: T, b: T) -> bool {
    match op {
        0 => a < b,
        1 => a <= b,
        2 => a > b,
        _ => a >= b,
    }
}

fn vector_compare(op: i32, mode: i32, a: Vec3, b: Vec3, c: f32, direction: f32, epsilon: f32) -> bool {
    let average = |v: Vec3| (v.x + v.y + v.z) / 3.0;
    let equal = op == 4 || op == 5;
    if mode == 0 {
        let pairs = [(a.x, b.x), (a.y, b.y), (a.z, b.z)];
        return match op {
            4 => pairs.iter().all(|(a, b)| (a - b).abs() <= epsilon),
            5 => pairs.iter().any(|(a, b)| (a - b).abs() > epsilon),
            _ => pairs.iter().all(|&(a, b)| ordered(op, a, b)),
        };
    }
    let (x, y) = match mode {
        1 => (a.length(), b.length()),
        2 => (average(a), average(b)),
        3 => (a.dot(b), c),
        _ => (angle(a, b), direction),
    };
    if equal { ((x - y).abs() <= epsilon) == (op == 4) } else { ordered(op, x, y) }
}

fn quaternion_of(v: [f32; 3]) -> Quat {
    euler(v)
}

fn axis_angle(axis: Vec3, angle: f32) -> glam::Mat3 {
    match axis.try_normalize() {
        Some(axis) => glam::Mat3::from_axis_angle(axis, angle),
        None => glam::Mat3::IDENTITY,
    }
}

/// `mat3_to_eul`, which normalizes the columns first.
fn matrix_euler(m: glam::Mat3) -> [f32; 3] {
    let normalized = glam::Mat3::from_cols(
        m.x_axis.try_normalize().unwrap_or(Vec3::ZERO),
        m.y_axis.try_normalize().unwrap_or(Vec3::ZERO),
        m.z_axis.try_normalize().unwrap_or(Vec3::ZERO),
    );
    gn_field_ops::euler_of_matrix(normalized)
}

/// `AxesToRotationFunction`, as XYZ Euler angles.
fn axes_rotation(primary: Vec3, secondary: Vec3, primary_axis: usize, secondary_axis: usize) -> [f32; 3] {
    let orthogonal = |v: Vec3| {
        if v.x != -v.y { Vec3::new(-v.y, v.x, 0.0) }
        else if v.x != -v.z { Vec3::new(-v.z, 0.0, v.x) }
        else { Vec3::new(0.0, -v.z, v.y) }
    };
    let mut a = primary.normalize_or_zero();
    let mut b = secondary;
    let c;
    if a != Vec3::ZERO && b != Vec3::ZERO {
        let mut third = a.cross(b);
        if third == Vec3::ZERO {
            third = orthogonal(a);
        }
        c = third.normalize_or_zero();
        b = c.cross(a);
    } else if a != Vec3::ZERO {
        b = orthogonal(a).normalize_or_zero();
        c = a.cross(b);
    } else if b != Vec3::ZERO {
        b = b.normalize_or_zero();
        a = orthogonal(b).normalize_or_zero();
        c = a.cross(b);
    } else {
        return [0.0; 3];
    }
    let flip = if (secondary_axis + 1) % 3 == primary_axis { -1.0 } else { 1.0 };
    let mut columns = [Vec3::ZERO; 3];
    columns[primary_axis] = a;
    columns[secondary_axis] = b;
    columns[3 - primary_axis - secondary_axis] = c * flip;
    gn_field_ops::euler_of_matrix(glam::Mat3::from_cols(columns[0], columns[1], columns[2]))
}

/// Eigen's `JacobiSVD` of a 3x3 float matrix: `(U, singular values, V)`.
fn jacobi_svd(matrix: glam::Mat3) -> (glam::Mat3, [f32; 3], glam::Mat3) {
    // Row-major working copies.
    let mut work = matrix.transpose().to_cols_array_2d();
    let scale = work.iter().flatten().fold(0.0f32, |m, v| m.max(v.abs()));
    let scale = if scale == 0.0 || !scale.is_finite() { 1.0 } else { scale };
    for v in work.iter_mut().flatten() {
        *v /= scale;
    }
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0f32]];
    let (mut u, mut v) = (identity, identity);
    let tiny = f32::MIN_POSITIVE;
    let precision = 2.0 * f32::EPSILON;
    let mut largest = (0..3).fold(0.0f32, |m, i| m.max(work[i][i].abs()));
    // Rotate two columns of `m`: `p' = c p + s q`, `q' = -s p + c q`.
    let rotate_columns = |m: &mut [[f32; 3]; 3], p: usize, q: usize, c: f32, s: f32| {
        for row in m.iter_mut() {
            let (x, y) = (row[p], row[q]);
            row[p] = c * x + s * y;
            row[q] = -s * x + c * y;
        }
    };
    let mut finished = false;
    for _ in 0..64 {
        if finished {
            break;
        }
        finished = true;
        for p in 1..3 {
            for q in 0..p {
                let threshold = tiny.max(precision * largest);
                if work[p][q].abs() <= threshold && work[q][p].abs() <= threshold {
                    continue;
                }
                finished = false;
                // `real_2x2_jacobi_svd`.
                let mut m = [[work[p][p], work[p][q]], [work[q][p], work[q][q]]];
                let t = m[0][0] + m[1][1];
                let d = m[1][0] - m[0][1];
                let (c1, s1) = if d.abs() < tiny {
                    (1.0, 0.0)
                } else {
                    let ratio = t / d;
                    let norm = (1.0 + ratio * ratio).sqrt();
                    (ratio / norm, 1.0 / norm)
                };
                for k in 0..2 {
                    let (x, y) = (m[0][k], m[1][k]);
                    m[0][k] = c1 * x + s1 * y;
                    m[1][k] = -s1 * x + c1 * y;
                }
                // `makeJacobi` on the symmetric result.
                let (x, y, z) = (m[0][0], m[0][1], m[1][1]);
                let deno = 2.0 * y.abs();
                let (c2, s2) = if deno < tiny {
                    (1.0, 0.0)
                } else {
                    let tau = (x - z) / deno;
                    let w = (tau * tau + 1.0).sqrt();
                    let t = if tau > 0.0 { 1.0 / (tau + w) } else { 1.0 / (tau - w) };
                    let sign = if t > 0.0 { 1.0 } else { -1.0 };
                    let n = 1.0 / (t * t + 1.0).sqrt();
                    (n, -sign * (y / y.abs()) * t.abs() * n)
                };
                // `j_left = rot1 * j_right.transpose()`.
                let (cl, sl) = (c1 * c2 + s1 * s2, c2 * s1 - c1 * s2);
                for k in 0..3 {
                    let (x, y) = (work[p][k], work[q][k]);
                    work[p][k] = cl * x + sl * y;
                    work[q][k] = -sl * x + cl * y;
                }
                rotate_columns(&mut u, p, q, cl, sl);
                rotate_columns(&mut work, p, q, c2, -s2);
                rotate_columns(&mut v, p, q, c2, -s2);
                largest = largest.max(work[p][p].abs().max(work[q][q].abs()));
            }
        }
    }
    let mut values = [0.0f32; 3];
    for i in 0..3 {
        values[i] = work[i][i].abs();
        if work[i][i] < 0.0 {
            for row in &mut u {
                row[i] = -row[i];
            }
        }
        values[i] *= scale;
    }
    for i in 0..3 {
        let mut best = i;
        for k in i + 1..3 {
            if values[k] > values[best] {
                best = k;
            }
        }
        if values[best] == 0.0 {
            break;
        }
        if best != i {
            values.swap(i, best);
            for m in [&mut u, &mut v] {
                for row in m.iter_mut() {
                    row.swap(i, best);
                }
            }
        }
    }
    let columns = |m: [[f32; 3]; 3]| glam::Mat3::from_cols_array_2d(&m).transpose();
    (columns(u), values, columns(v))
}

fn align_euler(rotation: [f32; 3], factor: f32, vector: Vec3, main: usize, pivot: i16) -> [f32; 3] {
    if vector == Vec3::ZERO {
        return rotation;
    }
    let old = glam::Mat3::from_quat(quaternion_of(rotation));
    let old_axis = old.col(main);
    if pivot == 0 {
        let new_axis = vector.normalize_or_zero();
        let mut axis = old_axis.cross(new_axis);
        if axis == Vec3::ZERO {
            axis = old_axis.cross(Vec3::X);
            if axis == Vec3::ZERO {
                axis = old_axis.cross(Vec3::Y);
            }
        }
        let full = angle(old_axis, new_axis);
        matrix_euler(axis_angle(axis, factor * full) * old)
    } else {
        let pivot_local = (pivot - 1) as usize;
        if pivot_local == main {
            return rotation;
        }
        let pivot_axis = old.col(pivot_local);
        let project = |v: Vec3| {
            let len = pivot_axis.dot(pivot_axis);
            v - pivot_axis * (v.dot(pivot_axis) / len)
        };
        let (from, to) = (project(vector), project(old_axis));
        let mut full = angle(from, to);
        if to.cross(from).dot(pivot_axis) < 0.0 {
            full = std::f32::consts::TAU - full;
        }
        if full > std::f32::consts::PI {
            full -= std::f32::consts::TAU;
        }
        matrix_euler(axis_angle(pivot_axis, factor * full) * old)
    }
}

fn hash_to_float(words: &[f32]) -> f32 {
    uint_to_float_01(hash_floats(words))
}

fn hash_floats(words: &[f32]) -> u32 {
    let w = |i: usize| words[i].to_bits();
    match words.len() {
        1 => hash1(w(0)),
        2 => hash2(w(0), w(1)),
        3 => hash3(w(0), w(1), w(2)),
        _ => hash4(w(0), w(1), w(2), w(3)),
    }
}

/// `BLI_hash_string`.
fn hash_string(text: &str) -> u32 {
    let mut i = 0u32;
    for byte in text.bytes().take_while(|&b| b != 0) {
        i = i.wrapping_mul(37).wrapping_add(u32::from(byte));
    }
    i
}

fn brick_noise(n: u32) -> f32 {
    let n = n.wrapping_add(1013) & 0x7fff_ffff;
    let n = (n >> 13) ^ n;
    let nn = n.wrapping_mul(n.wrapping_mul(n).wrapping_mul(60493).wrapping_add(19_990_303))
        .wrapping_add(1_376_312_589) & 0x7fff_ffff;
    0.5 * (nn as f32 / 1_073_741_824.0)
}

#[derive(Clone, Copy)]
struct Brick {
    offset: f32,
    offset_freq: i32,
    squash: f32,
    squash_freq: i32,
}

impl Brick {
    fn sample(self, p: Vec3, size: f32, smooth: f32, bias: f32, width: f32, height: f32) -> (f32, f32) {
        let mut width = width;
        let mut offset = 0.0;
        let row = (p.y / height).floor() as i32;
        if self.offset_freq != 0 && self.squash_freq != 0 {
            width *= if row % self.squash_freq != 0 { 1.0 } else { self.squash };
            offset = if row % self.offset_freq != 0 { 0.0 } else { width * self.offset };
        }
        let brick = ((p.x + offset) / width).floor() as i32;
        let x = (p.x + offset) - width * brick as f32;
        let y = p.y - height * row as f32;
        let n = (row << 16).wrapping_add(brick & 0xFFFF) as u32;
        let tint = (brick_noise(n) + bias).clamp(0.0, 1.0);
        let mut distance = x.min(y).min(width - x).min(height - y);
        let mortar = if distance >= size {
            0.0
        } else if smooth == 0.0 {
            1.0
        } else {
            distance = 1.0 - distance / size;
            if distance < smooth {
                let t = distance / smooth;
                let tt = t * t;
                3.0 * tt - 2.0 * tt * t
            } else {
                1.0
            }
        };
        (tint, mortar)
    }
}

fn magic(co: Vec3, distort: f32, depth: i32) -> [f32; 3] {
    let mut x = ((co.x + co.y + co.z) * 5.0).sin();
    let mut y = ((-co.x + co.y - co.z) * 5.0).cos();
    let mut z = -((-co.x - co.y + co.z) * 5.0).cos();
    if depth > 0 {
        x *= distort;
        y *= distort;
        z *= distort;
        y = -(x - y + z).cos();
        y *= distort;
        if depth > 1 { x = (x - y - z).cos(); x *= distort; }
        if depth > 2 { z = (-x - y - z).sin(); z *= distort; }
        if depth > 3 { x = -(-x + y - z).cos(); x *= distort; }
        if depth > 4 { y = -(-x + y + z).sin(); y *= distort; }
        if depth > 5 { y = -(-x + y + z).cos(); y *= distort; }
        if depth > 6 { x = (x + y + z).cos(); x *= distort; }
        if depth > 7 { z = (x + y - z).sin(); z *= distort; }
        if depth > 8 { x = -(-x - y + z).cos(); x *= distort; }
        if depth > 9 { y = -(x - y + z).sin(); y *= distort; }
    }
    if distort != 0.0 {
        let d = distort * 2.0;
        x /= d;
        y /= d;
        z /= d;
    }
    [0.5 - x, 0.5 - y, 0.5 - z]
}

fn gradient(kind: i64, p: Vec3) -> f32 {
    match kind {
        0 => p.x.clamp(0.0, 1.0),
        1 => {
            let r = p.x.max(0.0);
            (r * r).clamp(0.0, 1.0)
        }
        2 => {
            let r = p.x.clamp(0.0, 1.0);
            let t = r * r;
            3.0 * t - 2.0 * t * r
        }
        3 => ((p.x + p.y) * 0.5).clamp(0.0, 1.0),
        4 => p.y.atan2(p.x) / (std::f32::consts::PI * 2.0) + 0.5,
        6 => (0.999_999 - p.length()).max(0.0),
        5 => {
            let r = (0.999_999 - p.length()).max(0.0);
            r * r
        }
        _ => 0.0,
    }
}

/// Names of the columns a quaternion attribute travels as, `w, x, y, z`.
fn quaternion_columns(name: &str) -> [String; 4] {
    std::array::from_fn(|k| mesh_nodes::hidden_name(name, ba_blend::mesh::ATTR_QUATERNION, k))
}

/// A quaternion attribute read as the Euler columns rotation fields hold.
pub(super) fn quaternion_attribute(name: &str) -> Rc<Field> {
    let args = quaternion_columns(name).map(|column| Rc::new(Field::Attribute(column, Kind::Float)));
    map_field(Kind::Vector, args.into(), |c, n| {
        let (w, x, y, z) = (floats(&c[0])?, floats(&c[1])?, floats(&c[2])?, floats(&c[3])?);
        Ok(Data::Vector((0..n).map(|i| {
            let q = glam::Vec4::new(x[i], y[i], z[i], w[i]);
            gn_field_ops::rotation_angles(q.try_normalize().map_or(Quat::IDENTITY, Quat::from_vec4))
        }).collect()))
    })
}

impl Interp<'_, '_> {
    /// The columns, as `(attribute name, field)`, that store a `data_type`
    /// attribute named `name` from the node's Value input.
    pub(super) fn attribute_columns(
        &mut self, frame: &Rc<Frame>, index: usize, data_type: i64, name: &str,
    ) -> Result<Vec<(String, Rc<Field>)>> {
        use ba_blend::mesh::{ATTR_FLOAT4, ATTR_INT8, ATTR_INT16_2D, ATTR_INT32_2D};
        let component = |field: &Rc<Field>, kind: Kind, axis: usize| {
            map_field(kind, vec![field.clone()], move |c, _| {
                Ok(Data::Int(vectors(&c[0])?.iter().map(|v| v[axis] as i32).collect()))
            })
        };
        Ok(match data_type {
            52 => {
                let tree = frame.tree.clone();
                let value = self.input(frame, index, find_input(&tree.nodes[index], &["Value"])?)?;
                let quaternion = match value {
                    Value::Rotation(q) => q.to_array().map(constf),
                    Value::Field(angles) => std::array::from_fn(|part| {
                        let inputs = match &*angles {
                            Field::MaskedRotation { angles, valid } => vec![angles.clone(), valid.clone()],
                            _ => vec![angles.clone()],
                        };
                        map_field(Kind::Float, inputs, move |c, _| {
                            let valid = c.get(1).map(|a| bools(a)).transpose()?;
                            Ok(Data::Float(vectors(&c[0])?.iter().enumerate().map(|(i, &v)| {
                                if valid.is_none_or(|valid| valid[i]) { quaternion_of(v).to_array()[part] } else { 0.0 }
                            }).collect()))
                        })
                    }),
                    _ => bail!("expected a rotation value"),
                };
                let [x, y, z, w] = quaternion;
                quaternion_columns(name).into_iter().zip([w, x, y, z]).collect()
            }
            49 => {
                let value = convert(self.field(frame, index, &["Value"])?, Kind::Vector);
                vec![(format!(".ba_f2.{name}"), value)]
            }
            24 => {
                let value = convert(self.field(frame, index, &["Value"])?, Kind::Vector);
                (0..4).map(|axis| {
                    let field = if axis == 3 { constf(0.0) } else {
                        map_field(Kind::Float, vec![value.clone()], move |c, _| {
                            Ok(Data::Float(vectors(&c[0])?.iter().map(|v| v[axis]).collect()))
                        })
                    };
                    (mesh_nodes::hidden_name(name, ATTR_FLOAT4, axis), field)
                }).collect()
            }
            45 => {
                let value = convert(self.field(frame, index, &["Value"])?, Kind::Int);
                let clamped = map_field(Kind::Int, vec![value], |c, _| {
                    Ok(Data::Int(ints(&c[0])?.iter().map(|&v| v.clamp(-128, 127)).collect()))
                });
                vec![(mesh_nodes::hidden_name(name, ATTR_INT8, 0), clamped)]
            }
            _ => {
                let layer = if data_type == 46 { ATTR_INT32_2D } else { ATTR_INT16_2D };
                let value = convert(self.field(frame, index, &["Value"])?, Kind::Vector);
                (0..2).map(|k| (mesh_nodes::hidden_name(name, layer, k), component(&value, Kind::Int, k))).collect()
            }
        })
    }

    /// The `(rgb, alpha)` columns a color socket reads.
    fn color_input(&mut self, frame: &Rc<Frame>, index: usize, id: &str) -> Result<(Rc<Field>, Rc<Field>)> {
        let tree = frame.tree.clone();
        let socket = find_input(&tree.nodes[index], &[id])?;
        simzone_values::color_fields(self.input(frame, index, socket)?)
    }

    /// An unlinked texture coordinate reads the positions.
    fn coordinate_input(&mut self, frame: &Rc<Frame>, index: usize, id: &str) -> Result<Rc<Field>> {
        self.field_or(frame, index, id, Field::Position)
    }

    /// A rotation socket as an XYZ Euler column.
    pub(super) fn rotation_field(&mut self, frame: &Rc<Frame>, index: usize, id: &str) -> Result<Rc<Field>> {
        let tree = frame.tree.clone();
        Ok(match self.input(frame, index, find_input(&tree.nodes[index], &[id])?)? {
            Value::Field(f) => f,
            Value::Rotation(q) => Rc::new(Field::Const(Scalar::Vector(gn_field_ops::rotation_angles(q)))),
            _ => bail!("expected rotation input {id}"),
        })
    }

    fn map_inputs(&mut self, frame: &Rc<Frame>, index: usize, ids: &[&str]) -> Result<Vec<Rc<Field>>> {
        ids.iter().map(|id| self.field(frame, index, &[id])).collect()
    }

    #[inline(never)]
    pub(super) fn value_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        match node.idname.as_str() {
            "FunctionNodeIntegerMath" => {
                let op = node.custom1;
                let mut ids = vec!["Value"];
                if !matches!(op, 7 | 12 | 13) { ids.push("Value_001"); }
                if op == 4 { ids.push("Value_002"); }
                let args = self.map_inputs(frame, index, &ids)?.into_iter().map(|f| convert(f, Kind::Int)).collect();
                Ok(value(map_field(Kind::Int, args, move |c, n| {
                    let a = ints(&c[0])?;
                    let b = c.get(1).map(|d| ints(d)).transpose()?;
                    let d = c.get(2).map(|d| ints(d)).transpose()?;
                    Ok(Data::Int((0..n).map(|i| {
                        integer_math(op, a[i], b.map_or(0, |b| b[i]), d.map_or(0, |d| d[i]))
                    }).collect()))
                })))
            }
            "FunctionNodeBitMath" => {
                let op = node.custom1;
                let ids: &[&str] = if op == 3 { &["A"] } else if op >= 4 { &["A", "Shift"] } else { &["A", "B"] };
                let ids: Vec<&str> = ids.iter().map(|&id| {
                    if find_input(node, &[id]).is_ok() { id } else { "B" }
                }).collect();
                let args = self.map_inputs(frame, index, &ids)?.into_iter().map(|f| convert(f, Kind::Int)).collect();
                Ok(value(map_field(Kind::Int, args, move |c, n| {
                    let a = ints(&c[0])?;
                    let b = c.get(1).map(|d| ints(d)).transpose()?;
                    Ok(Data::Int((0..n).map(|i| bit_math(op, a[i], b.map_or(0, |b| b[i]))).collect()))
                })))
            }
            "ShaderNodeVectorMath" => {
                let op = i32::from(node.custom1);
                ensure!((0..=28).contains(&op), "invalid vector math operation");
                // Only the inputs an operation reads: an older file does not store the others.
                let binary = !matches!(op, 9..=11 | 13 | 14 | 16 | 17 | 21..=23 | 28);
                let last = match op { 20 | 25 | 26 => Some("Vector_002"), 10 | 24 => Some("Scale"), _ => None };
                let mut ids = vec!["Vector"];
                if binary { ids.push("Vector_001"); }
                ids.extend(last);
                let args = self.map_inputs(frame, index, &ids)?;
                let scalar = named(out, "Value");
                Ok(value(map_field(if scalar { Kind::Float } else { Kind::Vector }, args, move |c, n| {
                    let a = vectors(&c[0])?;
                    let b = if binary { Some(vectors(&c[1])?) } else { None };
                    let d = if last == Some("Vector_002") { Some(vectors(&c[2])?) } else { None };
                    let s = if last == Some("Scale") { Some(floats(&c[c.len() - 1])?) } else { None };
                    let vector = |v: Option<&[[f32; 3]]>, i: usize| v.map_or(Vec3::ZERO, |v| v[i].into());
                    let at = |i: usize| vector_math(op, a[i].into(), vector(b, i), vector(d, i), s.map_or(0.0, |s| s[i]));
                    Ok(if scalar {
                        Data::Float(collect_rows(n, |i| at(i).1))
                    } else {
                        Data::Vector(collect_rows(n, |i| at(i).0.to_array()))
                    })
                })))
            }
            "FunctionNodeCompare" => self.compare_node(frame, index),
            "FunctionNodeHashValue" => {
                let ty = node.custom1;
                let tree = frame.tree.clone();
                let node = &tree.nodes[index];
                let input = self.input(frame, index, find_input(node, &["Value"])?)?;
                let seed = self.field(frame, index, &["Seed"])?;
                let hashes = |columns: Vec<Rc<Field>>, f: fn(&[Rc<Data>], usize) -> Result<u32>, seed: Rc<Field>| {
                    let mut args = vec![seed];
                    args.extend(columns);
                    value(map_field(Kind::Int, args, move |c, n| {
                        let seed = ints(&c[0])?;
                        Ok(Data::Int((0..n).map(|i| Ok(hash2(f(&c[1..], i)?, seed[i] as u32) as i32))
                            .collect::<Result<_>>()?))
                    }))
                };
                Ok(match (ty, input) {
                    (7, Value::Text(text)) => {
                        let hash = hash_string(&text);
                        value(map_field(Kind::Int, vec![seed], move |c, _| {
                            Ok(Data::Int(ints(&c[0])?.iter().map(|&s| hash2(hash, s as u32) as i32).collect()))
                        }))
                    }
                    (0, Value::Field(f)) => hashes(vec![convert(f, Kind::Float)],
                        |c, i| Ok(hash1(floats(&c[0])?[i].to_bits())), seed),
                    (6, Value::Field(f)) => hashes(vec![convert(f, Kind::Int)],
                        |c, i| Ok(hash1(ints(&c[0])?[i] as u32)), seed),
                    (1, Value::Field(f)) => hashes(vec![convert(f, Kind::Vector)],
                        |c, i| Ok(hash_floats(&vectors(&c[0])?[i])), seed),
                    (2, input) => {
                        let (rgb, alpha) = simzone_values::color_fields(input)?;
                        hashes(vec![rgb, alpha], |c, i| {
                            let [r, g, b] = vectors(&c[0])?[i];
                            Ok(hash_floats(&[r, g, b, floats(&c[1])?[i]]))
                        }, seed)
                    }
                    (14, input) => {
                        let angles = match input {
                            Value::Field(f) => f,
                            Value::Rotation(q) => Rc::new(Field::Const(Scalar::Vector(gn_field_ops::rotation_angles(q)))),
                            _ => bail!("expected a rotation"),
                        };
                        hashes(vec![angles], |c, i| {
                            let q = quaternion_of(vectors(&c[0])?[i]);
                            Ok(hash_floats(&[q.w, q.x, q.y, q.z]))
                        }, seed)
                    }
                    (16, input) => {
                        let matrix = match input {
                            Value::Field(f) => f,
                            Value::Matrix(m) => gn_field_ops::matrix_const(m),
                            _ => bail!("expected a matrix"),
                        };
                        hashes(vec![matrix], |c, i| {
                            let cols = gn_field_ops::matrices(&c[0])?[i].to_cols_array_2d();
                            let [x, y, z, w] = cols.map(|col| hash_floats(&col));
                            Ok(hash4(x, y, z, w))
                        }, seed)
                    }
                    _ => bail!("unsupported hash input"),
                })
            }
            "FunctionNodeSeparateColor" => {
                let mode = self.storage_int(node, "NodeCombSepColor", "mode")?;
                let (rgb, alpha) = self.color_input(frame, index, "Color")?;
                if out.identifier == "Alpha" {
                    return Ok(value(alpha));
                }
                let channel = match out.identifier.as_str() {
                    "Red" => 0,
                    "Green" => 1,
                    "Blue" => 2,
                    other => bail!("unknown color channel {other}"),
                };
                Ok(value(map_field(Kind::Float, vec![rgb], move |c, n| {
                    let v = vectors(&c[0])?;
                    Ok(Data::Float((0..n).map(|i| match mode {
                        1 => gn_textures::rgb_to_hsv(v[i])[channel],
                        2 => crate::blend_bridge::ramp::rgb_to_hsl(v[i])[channel],
                        _ => v[i][channel],
                    }).collect()))
                })))
            }
            "FunctionNodeCombineColor" => {
                let mode = self.storage_int(node, "NodeCombSepColor", "mode")?;
                let args = self.map_inputs(frame, index, &["Red", "Green", "Blue"])?;
                let alpha = self.field(frame, index, &["Alpha"])?;
                let rgb = map_field(Kind::Vector, args, move |c, n| {
                    let (x, y, z) = (floats(&c[0])?, floats(&c[1])?, floats(&c[2])?);
                    Ok(Data::Vector((0..n).map(|i| {
                        let v = [x[i], y[i], z[i]];
                        match mode {
                            1 => gn_textures::hsv_to_rgb(v),
                            2 => crate::blend_bridge::ramp::hsl_to_rgb(v),
                            _ => v,
                        }
                    }).collect()))
                });
                Ok(color_value(rgb, alpha))
            }
            "FunctionNodeQuaternionToRotation" => {
                let args = self.map_inputs(frame, index, &["W", "X", "Y", "Z"])?;
                let rotation = map_field(Kind::Vector, args, |c, n| {
                    let (w, x, y, z) = (floats(&c[0])?, floats(&c[1])?, floats(&c[2])?, floats(&c[3])?);
                    Ok(Data::Vector((0..n).map(|i| {
                        let q = glam::Vec4::new(x[i], y[i], z[i], w[i]);
                        let q = q.try_normalize().map_or(Quat::IDENTITY, Quat::from_vec4);
                        gn_field_ops::rotation_angles(q)
                    }).collect()))
                });
                Ok(value(rotation))
            }
            "FunctionNodeRotationToQuaternion" => {
                let angles = self.rotation_field(frame, index, "Rotation")?;
                let part = match out.identifier.as_str() {
                    "W" => 3,
                    "X" => 0,
                    "Y" => 1,
                    _ => 2,
                };
                Ok(value(map_field(Kind::Float, vec![angles], move |c, _| {
                    Ok(Data::Float(vectors(&c[0])?.iter().map(|&v| quaternion_of(v).to_array()[part]).collect()))
                })))
            }
            "FunctionNodeRotateEuler" => {
                let (axis_angle_mode, local) = (node.custom1 == 1, node.custom2 == 1);
                let mut args = vec![self.field(frame, index, &["Rotation"])?];
                if axis_angle_mode {
                    args.push(self.field(frame, index, &["Axis"])?);
                    args.push(self.field(frame, index, &["Angle"])?);
                } else {
                    args.push(self.field(frame, index, &["Rotate By", "Rotate_By"])?);
                }
                Ok(value(map_field(Kind::Vector, args, move |c, n| {
                    let input = vectors(&c[0])?;
                    let second = vectors(&c[1])?;
                    let angles = c.get(2).map(|d| floats(d)).transpose()?;
                    Ok(Data::Vector((0..n).map(|i| {
                        let base = glam::Mat3::from_quat(quaternion_of(input[i]));
                        let rotation = match angles {
                            Some(angles) => self::axis_angle(second[i].into(), angles[i]),
                            None => glam::Mat3::from_quat(quaternion_of(second[i])),
                        };
                        matrix_euler(if local { base * rotation } else { rotation * base })
                    }).collect()))
                })))
            }
            "FunctionNodeAlignEulerToVector" => {
                let main = usize::try_from(node.custom1).ok().filter(|&i| i < 3).context("invalid align axis")?;
                let pivot = node.custom2;
                let rotation = self.field(frame, index, &["Rotation"])?;
                let factor = self.field(frame, index, &["Factor"])?;
                let vector = self.field(frame, index, &["Vector"])?;
                Ok(value(map_field(Kind::Vector, vec![rotation, factor, vector], move |c, n| {
                    let (r, f, v) = (vectors(&c[0])?, floats(&c[1])?, vectors(&c[2])?);
                    Ok(Data::Vector((0..n).map(|i| align_euler(r[i], f[i], v[i].into(), main, pivot)).collect()))
                })))
            }
            "FunctionNodeSeparateMatrix" => {
                let matrix = self.field(frame, index, &["Matrix"])?;
                let digits: Vec<usize> = out.identifier.split(' ')
                    .filter_map(|word| word.parse().ok()).collect();
                let [column, row] = digits[..] else { bail!("unknown matrix output {}", out.identifier) };
                ensure!((1..=4).contains(&column) && (1..=4).contains(&row), "unknown matrix output");
                Ok(value(map_field(Kind::Float, vec![matrix], move |c, _| {
                    Ok(Data::Float(gn_field_ops::matrices(&c[0])?.iter()
                        .map(|m| m.col(column - 1)[row - 1]).collect()))
                })))
            }
            "FunctionNodeTransposeMatrix" => {
                let matrix = self.field(frame, index, &["Matrix"])?;
                Ok(value(map_field(Kind::Matrix, vec![matrix], |c, _| {
                    Ok(Data::Matrix(gn_field_ops::matrices(&c[0])?.iter().map(|m| m.transpose()).collect()))
                })))
            }
            "FunctionNodeCombineMatrix" => {
                let mut args = Vec::with_capacity(16);
                for column in 1..=4 {
                    for row in 1..=4 {
                        args.push(self.field(frame, index, &[&format!("Column {column} Row {row}")])?);
                    }
                }
                Ok(value(map_field(Kind::Matrix, args, |c, n| {
                    let components: Vec<&[f32]> = c.iter().map(|d| floats(d)).collect::<Result<_>>()?;
                    Ok(Data::Matrix((0..n).map(|i| {
                        Mat4::from_cols_array(&std::array::from_fn(|k| components[k][i]))
                    }).collect()))
                })))
            }
            "FunctionNodeMatrixSVD" => {
                let matrix = self.field(frame, index, &["Matrix"])?;
                let output = out.identifier.clone();
                let kind = if output == "S" { Kind::Vector } else { Kind::Matrix };
                Ok(value(map_field(kind, vec![matrix], move |c, _| {
                    let decomposed = gn_field_ops::matrices(&c[0])?.iter()
                        .map(|&m| jacobi_svd(glam::Mat3::from_mat4(m)));
                    Ok(match output.as_str() {
                        "S" => Data::Vector(decomposed.map(|(_, s, _)| s).collect()),
                        "U" => Data::Matrix(decomposed.map(|(u, _, _)| Mat4::from_mat3(u)).collect()),
                        _ => Data::Matrix(decomposed.map(|(_, _, v)| Mat4::from_mat3(v)).collect()),
                    })
                })))
            }
            "FunctionNodeAxesToRotation" => {
                let primary = usize::try_from(node.custom1).ok().filter(|&i| i < 3).context("invalid axis")?;
                let secondary = usize::try_from(node.custom2).ok().filter(|&i| i < 3).context("invalid axis")?;
                if primary == secondary {
                    return Ok(value(Rc::new(Field::Const(Scalar::Vector([0.0; 3])))));
                }
                let a = self.field(frame, index, &["Primary Axis"])?;
                let b = self.field(frame, index, &["Secondary Axis"])?;
                Ok(value(map_field(Kind::Vector, vec![a, b], move |c, n| {
                    let (a, b) = (vectors(&c[0])?, vectors(&c[1])?);
                    Ok(Data::Vector((0..n)
                        .map(|i| axes_rotation(a[i].into(), b[i].into(), primary, secondary)).collect()))
                })))
            }
            "FunctionNodeMatrixDeterminant" => {
                let matrix = self.field(frame, index, &["Matrix"])?;
                Ok(value(map_field(Kind::Float, vec![matrix], |c, _| {
                    Ok(Data::Float(gn_field_ops::matrices(&c[0])?.iter().map(|m| m.determinant()).collect()))
                })))
            }
            "FunctionNodeProjectPoint" => {
                let point = self.field(frame, index, &["Vector"])?;
                let matrix = self.field(frame, index, &["Transform"])?;
                Ok(value(map_field(Kind::Vector, vec![point, matrix], |c, n| {
                    let (p, m) = (vectors(&c[0])?, gn_field_ops::matrices(&c[1])?);
                    Ok(Data::Vector((0..n).map(|i| {
                        let v = m[i] * Vec3::from_array(p[i]).extend(1.0);
                        if v.w != 0.0 { (v.truncate() / v.w).to_array() } else { [0.0; 3] }
                    }).collect()))
                })))
            }
            "FunctionNodeGetVectorComponent" => {
                let vector = self.field(frame, index, &["Vector"])?;
                let component = convert(self.field(frame, index, &["Index"])?, Kind::Int);
                Ok(value(map_field(Kind::Float, vec![vector, component], |c, n| {
                    let (v, k) = (vectors(&c[0])?, ints(&c[1])?);
                    Ok(Data::Float((0..n).map(|i| usize::try_from(k[i]).ok().and_then(|k| v[i].get(k).copied())
                        .unwrap_or(0.0)).collect()))
                })))
            }
            "ShaderNodeMixRGB" => {
                let blend = i32::from(node.custom1);
                let clamp_result = node.custom2 & 2 != 0;
                let factor = self.field(frame, index, &["Fac", "Factor"])?;
                let (a, alpha) = self.color_input(frame, index, "Color1")?;
                let (b, _) = self.color_input(frame, index, "Color2")?;
                let rgb = Rc::new(Field::Texture(gn_texture_nodes::Texture::ColorMix {
                    a, b, factor, blend, clamp_factor: true, clamp_result,
                }));
                let alpha = if clamp_result { Rc::new(Field::Clamp(false, [alpha, constf(0.0), constf(1.0)])) } else { alpha };
                Ok(color_value(rgb, alpha))
            }
            "ShaderNodeGamma" => {
                let (rgb, alpha) = self.color_input(frame, index, "Color")?;
                let gamma = self.field(frame, index, &["Gamma"])?;
                let rgb = map_field(Kind::Vector, vec![rgb, gamma], |c, n| {
                    let (v, g) = (vectors(&c[0])?, floats(&c[1])?);
                    Ok(Data::Vector((0..n).map(|i| v[i].map(|v| if v > 0.0 { v.powf(g[i]) } else { v })).collect()))
                });
                Ok(color_value(rgb, alpha))
            }
            "ShaderNodeBlackbody" => {
                let temperature = self.field(frame, index, &["Temperature"])?;
                let rgb = map_field(Kind::Vector, vec![temperature], |c, _| {
                    Ok(Data::Vector(floats(&c[0])?.iter().map(|&t| crate::blend_bridge::surface::spectral::blackbody_rgb(t)).collect()))
                });
                Ok(color_value(rgb, constf(1.0)))
            }
            "ShaderNodeRGBCurve" | "ShaderNodeVectorCurve" => {
                let color = node.idname == "ShaderNodeRGBCurve";
                let map = self.file.get(node.old).and_then(|n| n.follow("storage"))
                    .filter(|m| m.ty() == "CurveMapping").context("missing curve mapping")?;
                let read = |channel| ba_blend::hair::curve::read_channel(map, channel).context("invalid curve mapping");
                let curves = Rc::new([read(0)?, read(1)?, read(2)?]);
                let combined = if color { Some(Rc::new(read(3)?)) } else { None };
                let factor = self.field(frame, index, &["Fac", "Factor"])?;
                let (input, _) = if color { self.color_input(frame, index, "Color")? }
                    else { (self.field(frame, index, &["Vector"])?, constf(1.0)) };
                let out_rgb = map_field(Kind::Vector, vec![factor, input], move |c, n| {
                    let (f, v) = (floats(&c[0])?, vectors(&c[1])?);
                    Ok(Data::Vector((0..n).map(|i| {
                        let mapped: [f32; 3] = std::array::from_fn(|k| {
                            let x = combined.as_ref().map_or(v[i][k], |c| c.eval(v[i][k]));
                            curves[k].eval(x)
                        });
                        if f[i] == 1.0 { mapped } else {
                            std::array::from_fn(|k| (1.0 - f[i]) * v[i][k] + f[i] * mapped[k])
                        }
                    }).collect()))
                });
                Ok(if color { color_value(out_rgb, constf(1.0)) } else { value(out_rgb) })
            }
            "ShaderNodeValue" => match out.default {
                SocketValue::Float(v) => Ok(literal(Scalar::Float(v))),
                _ => bail!("missing Value output"),
            },
            "ShaderNodeTexGradient" => {
                let kind = self.storage_int(node, "NodeTexGradient", "gradient_type")?;
                let vector = self.coordinate_input(frame, index, "Vector")?;
                let factor = map_field(Kind::Float, vec![vector], move |c, _| {
                    Ok(Data::Float(vectors(&c[0])?.iter().map(|&v| gradient(kind, v.into())).collect()))
                });
                Ok(if named(out, "Color") {
                    color_value(convert(factor, Kind::Vector), constf(1.0))
                } else { value(factor) })
            }
            "ShaderNodeTexWhiteNoise" => {
                let dimensions = if node.custom1 == 0 { 3 } else { node.custom1 };
                let mut args = Vec::new();
                if dimensions > 1 { args.push(self.coordinate_input(frame, index, "Vector")?); }
                if dimensions == 1 || dimensions == 4 { args.push(self.field(frame, index, &["W"])?); }
                let words = move |c: &[Rc<Data>], i: usize| -> Result<Vec<f32>> {
                    Ok(match dimensions {
                        1 => vec![floats(&c[0])?[i]],
                        2 => vectors(&c[0])?[i][..2].to_vec(),
                        3 => vectors(&c[0])?[i].to_vec(),
                        _ => {
                            let [x, y, z] = vectors(&c[0])?[i];
                            vec![x, y, z, floats(&c[1])?[i]]
                        }
                    })
                };
                Ok(if named(out, "Value") {
                    value(map_field(Kind::Float, args, move |c, n| {
                        Ok(Data::Float((0..n).map(|i| Ok(hash_to_float(&words(c, i)?))).collect::<Result<_>>()?))
                    }))
                } else {
                    let rgb = map_field(Kind::Vector, args, move |c, n| {
                        Ok(Data::Vector((0..n).map(|i| {
                            let k = words(c, i)?;
                            Ok(match k[..] {
                                [k] => [hash_to_float(&[k]), hash_to_float(&[k, 1.0]), hash_to_float(&[k, 2.0])],
                                [x, y] => [hash_to_float(&[x, y]), hash_to_float(&[x, y, 1.0]), hash_to_float(&[x, y, 2.0])],
                                [x, y, z] => [hash_to_float(&[x, y, z]), hash_to_float(&[x, y, z, 1.0]),
                                    hash_to_float(&[x, y, z, 2.0])],
                                [x, y, z, w] => [hash_to_float(&[x, y, z, w]), hash_to_float(&[z, x, w, y]),
                                    hash_to_float(&[w, z, y, x])],
                                _ => bail!("invalid white noise dimensions"),
                            })
                        }).collect::<Result<_>>()?))
                    });
                    color_value(rgb, constf(1.0))
                })
            }
            "ShaderNodeTexChecker" => {
                let vector = self.coordinate_input(frame, index, "Vector")?;
                let scale = self.field(frame, index, &["Scale"])?;
                let factor = map_field(Kind::Float, vec![vector, scale], |c, n| {
                    let (v, s) = (vectors(&c[0])?, floats(&c[1])?);
                    Ok(Data::Float((0..n).map(|i| {
                        let [x, y, z] = v[i].map(|v| (((v * s[i] + 0.000001) * 0.999999).floor() as i32).wrapping_abs() % 2);
                        if (x == y) == (z != 0) { 1.0 } else { 0.0 }
                    }).collect()))
                });
                if !named(out, "Color") { return Ok(value(factor)); }
                let (a, alpha_a) = self.color_input(frame, index, "Color1")?;
                let (b, alpha_b) = self.color_input(frame, index, "Color2")?;
                let pick = |kind, x, y| Rc::new(Field::Switch {
                    kind, condition: convert(factor.clone(), Kind::Bool), if_false: y, if_true: x,
                });
                Ok(color_value(pick(Kind::Vector, a, b), pick(Kind::Float, alpha_a, alpha_b)))
            }
            "ShaderNodeTexBrick" => {
                let brick = Brick {
                    offset: self.file.get(node.old).and_then(|n| n.follow("storage"))
                        .map_or(0.5, |s| s.float("offset")),
                    offset_freq: self.storage_int(node, "NodeTexBrick", "offset_freq")? as i32,
                    squash: self.file.get(node.old).and_then(|n| n.follow("storage"))
                        .map_or(1.0, |s| s.float("squash")),
                    squash_freq: self.storage_int(node, "NodeTexBrick", "squash_freq")? as i32,
                };
                let vector = self.coordinate_input(frame, index, "Vector")?;
                let mut args = vec![vector];
                args.extend(self.map_inputs(frame, index,
                    &["Scale", "Mortar Size", "Mortar Smooth", "Bias", "Brick Width", "Row Height"])?);
                let sample = move |c: &[Rc<Data>], i: usize| -> Result<(f32, f32)> {
                    let p = Vec3::from_array(vectors(&c[0])?[i]) * floats(&c[1])?[i];
                    Ok(brick.sample(p, floats(&c[2])?[i], floats(&c[3])?[i], floats(&c[4])?[i],
                        floats(&c[5])?[i], floats(&c[6])?[i]))
                };
                if !named(out, "Color") {
                    return Ok(value(map_field(Kind::Float, args, move |c, n| {
                        Ok(Data::Float((0..n).map(|i| Ok(sample(c, i)?.1)).collect::<Result<_>>()?))
                    })));
                }
                for id in ["Color1", "Color2", "Mortar"] {
                    let (rgb, alpha) = self.color_input(frame, index, id)?;
                    args.push(rgb);
                    args.push(alpha);
                }
                let blend = move |c: &[Rc<Data>], i: usize, offset: usize| -> Result<[f32; 4]> {
                    let [r, g, b] = vectors(&c[offset])?[i];
                    Ok([r, g, b, floats(&c[offset + 1])?[i]])
                };
                let color = Rc::new(move |c: &[Rc<Data>], i: usize| -> Result<[f32; 4]> {
                    let (tint, mortar) = sample(c, i)?;
                    let (a, b, m) = (blend(c, i, 7)?, blend(c, i, 9)?, blend(c, i, 11)?);
                    let base: [f32; 4] = if mortar != 1.0 {
                        std::array::from_fn(|k| a[k] * (1.0 - tint) + b[k] * tint)
                    } else { a };
                    Ok(std::array::from_fn(|k| base[k] * (1.0 - mortar) + m[k] * mortar))
                });
                let alpha_color = color.clone();
                let rgb = map_field(Kind::Vector, args.clone(), move |c, n| {
                    Ok(Data::Vector((0..n).map(|i| {
                        let [r, g, b, _] = color(c, i)?;
                        Ok([r, g, b])
                    }).collect::<Result<_>>()?))
                });
                let alpha = map_field(Kind::Float, args, move |c, n| {
                    Ok(Data::Float((0..n).map(|i| Ok(alpha_color(c, i)?[3])).collect::<Result<_>>()?))
                });
                Ok(color_value(rgb, alpha))
            }
            "ShaderNodeTexMagic" => {
                let depth = self.storage_int(node, "NodeTexMagic", "depth")? as i32;
                let vector = self.coordinate_input(frame, index, "Vector")?;
                let scale = self.field(frame, index, &["Scale"])?;
                let distortion = self.field(frame, index, &["Distortion"])?;
                let rgb = map_field(Kind::Vector, vec![vector, scale, distortion], move |c, n| {
                    let (v, s, d) = (vectors(&c[0])?, floats(&c[1])?, floats(&c[2])?);
                    Ok(Data::Vector((0..n).map(|i| magic(Vec3::from_array(v[i]) * s[i], d[i], depth)).collect()))
                });
                Ok(if named(out, "Color") {
                    color_value(rgb, constf(1.0))
                } else {
                    value(map_field(Kind::Float, vec![rgb], |c, _| {
                        Ok(Data::Float(vectors(&c[0])?.iter().map(|v| (v[0] + v[1] + v[2]) * (1.0 / 3.0)).collect()))
                    }))
                })
            }
            other => bail!("unsupported value node {other}"),
        }
    }

    #[inline(never)]
    fn compare_node(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let tree = frame.tree.clone();
        let node = &tree.nodes[index];
        let ty = "NodeFunctionCompare";
        let data_type = self.storage_int(node, ty, "data_type")?;
        let op = self.storage_int(node, ty, "operation")? as i32;
        ensure!((0..=7).contains(&op), "invalid comparison");
        let equal = matches!(op, 4 | 5);
        // Older files keep one socket pair per type; current ones retype `A`/`B`.
        let sockets = |typed: &'static str, plain: &'static str| {
            if node.inputs.iter().any(|s| s.identifier == typed) { typed } else { plain }
        };
        let out = match data_type {
            0 => {
                let mut args = self.map_inputs(frame, index, &["A", "B"])?;
                if equal { args.push(self.field(frame, index, &["Epsilon"])?); }
                map_field(Kind::Bool, args, move |c, n| {
                    let (a, b) = (floats(&c[0])?, floats(&c[1])?);
                    let e = c.get(2).map(|d| floats(d)).transpose()?;
                    Ok(Data::Bool((0..n).map(|i| match e {
                        Some(e) => ((a[i] - b[i]).abs() <= e[i]) == (op == 4),
                        None => ordered(op, a[i], b[i]),
                    }).collect()))
                })
            }
            6 => {
                let args = self.map_inputs(frame, index, &[sockets("A_INT", "A"), sockets("B_INT", "B")])?;
                map_field(Kind::Bool, args, move |c, n| {
                    let (a, b) = (ints(&c[0])?, ints(&c[1])?);
                    Ok(Data::Bool((0..n).map(|i| match op {
                        4 => a[i] == b[i],
                        5 => a[i] != b[i],
                        _ => ordered(op, a[i], b[i]),
                    }).collect()))
                })
            }
            1 => {
                let mode = self.storage_int(node, ty, "mode")? as i32;
                let mut args = self.map_inputs(frame, index, &[sockets("A_VEC3", "A"), sockets("B_VEC3", "B")])?;
                args.push(if mode == 3 { self.field(frame, index, &["C"])? } else { constf(0.0) });
                args.push(if mode == 4 { self.field(frame, index, &["Angle"])? } else { constf(0.0) });
                args.push(if equal { self.field(frame, index, &["Epsilon"])? } else { constf(0.0) });
                map_field(Kind::Bool, args, move |c, n| {
                    let (a, b) = (vectors(&c[0])?, vectors(&c[1])?);
                    let (d, angle, e) = (floats(&c[2])?, floats(&c[3])?, floats(&c[4])?);
                    Ok(Data::Bool((0..n).map(|i| {
                        vector_compare(op, mode, a[i].into(), b[i].into(), d[i], angle[i], e[i])
                    }).collect()))
                })
            }
            2 => {
                let (a, _) = self.color_input(frame, index, sockets("A_COL", "A"))?;
                let (b, _) = self.color_input(frame, index, sockets("B_COL", "B"))?;
                let e = if equal { self.field(frame, index, &["Epsilon"])? } else { constf(0.0) };
                map_field(Kind::Bool, vec![a, b, e], move |c, n| {
                    let (a, b, e) = (vectors(&c[0])?, vectors(&c[1])?, floats(&c[2])?);
                    Ok(Data::Bool((0..n).map(|i| match op {
                        4 => (0..3).all(|k| (a[i][k] - b[i][k]).abs() <= e[i]),
                        5 => (0..3).any(|k| (a[i][k] - b[i][k]).abs() > e[i]),
                        6 => luminance(a[i]) > luminance(b[i]),
                        _ => luminance(a[i]) < luminance(b[i]),
                    }).collect()))
                })
            }
            7 => {
                let a = self.text(frame, index, sockets("A_STR", "A"))?;
                let b = self.text(frame, index, sockets("B_STR", "B"))?;
                return Ok(literal(Scalar::Bool((a == b) == (op == 4))));
            }
            _ => {
                let mut ids = node.inputs.iter().filter(|s| i64::from(s.type_code) == data_type);
                let (Some(a), Some(b)) = (ids.next(), ids.next()) else { bail!("unsupported comparison type") };
                let id = |value: Value| Ok::<u64, anyhow::Error>(match value {
                    Value::Object(id) | Value::Collection(id) | Value::Material(id)
                    | Value::Image(id) | Value::Font(id) | Value::Sound(id) => id,
                    _ => bail!("unsupported comparison type"),
                });
                let a = id(self.input(frame, index, a)?)?;
                let b = id(self.input(frame, index, b)?)?;
                return Ok(literal(Scalar::Bool((a == b) == (op == 4))));
            }
        };
        Ok(value(out))
    }
}
