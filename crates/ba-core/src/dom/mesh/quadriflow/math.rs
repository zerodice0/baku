use glam::{DVec3, IVec2};

pub(super) const TINY: f64 = 2.938_735_9e-39_f32 as f64;

pub(super) fn normalized(v: DVec3) -> DVec3 {
    let length = v.length();
    if length > 0.0 { v / length } else { v }
}

pub(super) fn fast_acos(x: f64) -> f64 {
    let neg = f64::from(u8::from(x < 0.0));
    let x = x.abs();
    let r = -0.0187293_f32 as f64 * x + 0.0742610_f32 as f64;
    let r = r * x - 0.2121144_f32 as f64;
    let r = (r * x + 1.5707288_f32 as f64) * (1.0 - x).sqrt();
    neg * std::f64::consts::PI + (r - 2.0 * neg * r)
}

pub(super) fn basis(a: DVec3) -> (DVec3, DVec3) {
    let c = if a.x.abs() > a.y.abs() {
        let inv = 1.0 / (a.x * a.x + a.z * a.z).sqrt();
        DVec3::new(a.z * inv, 0.0, -a.x * inv)
    } else {
        let inv = 1.0 / (a.y * a.y + a.z * a.z).sqrt();
        DVec3::new(0.0, a.z * inv, -a.y * inv)
    };
    (c.cross(a), c)
}

pub(super) fn rotate(q: DVec3, n: DVec3, rank: i32) -> DVec3 {
    let r = if rank & 1 == 0 { q } else { n.cross(q) };
    if rank < 2 { r } else { -r }
}

pub(super) fn shift(v: IVec2, rank: i32) -> IVec2 {
    let r = if rank & 1 == 0 { v } else { IVec2::new(-v.y, v.x) };
    if rank < 2 { r } else { -r }
}

fn orientation(a: [DVec3;2], b: [DVec3;2], tolerance: f64) -> (usize, usize, f64) {
    let mut best = f64::NEG_INFINITY;
    let mut result = (0, 0, 0.0);
    for (i, &a) in a.iter().enumerate() {
        for (j, &b) in b.iter().enumerate() {
            let d = a.dot(b);
            if d.abs() > best + tolerance {
                best = d.abs();
                result = (i, j, d);
            }
        }
    }
    result
}

pub(super) fn rank(q: DVec3, n: DVec3, r: DVec3, m: DVec3) -> (i32, i32) {
    let (i,j,d)=orientation([q,n.cross(q)],[r,m.cross(r)],0.0);
    (i as i32,j as i32+if d<0.0{2}else{0})
}

pub(super) fn align(q: DVec3, n: DVec3, r: DVec3, m: DVec3) -> (DVec3, DVec3) {
    let a=[q,n.cross(q)];let b=[r,m.cross(r)];
    let (i,j,d)=orientation(a,b,1e-6);
    (a[i],b[j]*1.0_f64.copysign(d))
}

#[derive(Clone, Copy)]
pub(super) struct Frame {
    pub p: DVec3,
    pub n: DVec3,
    pub q: DVec3,
    pub o: DVec3,
}

fn middle(a: Frame, b: Frame) -> DVec3 {
    let x = a.n.dot(b.p) - a.n.dot(a.p);
    let y = b.n.dot(a.p) - b.n.dot(b.p);
    let d = a.n.dot(b.n);
    let den = 1.0 / (1.0 - d * d + 1e-4_f32 as f64);
    0.5 * (a.p + b.p) - 0.25 * (a.n * (2.0 * (x - d * y) * den) + b.n * (2.0 * (y - d * x) * den))
}

fn cell_corners(frame: Frame, p: DVec3, scale: f64, inv: f64, indices: bool) -> (IVec2, [DVec3; 4], DVec3) {
    let axis = frame.n.cross(frame.q);
    let d = p - frame.o;
    let base = IVec2::new((frame.q.dot(d) * inv).floor() as i32, (axis.dot(d) * inv).floor() as i32);
    let origin = frame.o + frame.q * f64::from(base.x) * scale + axis * f64::from(base.y) * scale;
    let corners = std::array::from_fn(|i| {
        let offset = IVec2::new(i as i32 & 1, i as i32 >> 1);
        let (start, cell) = if indices { (frame.o, base + offset) } else { (origin, offset) };
        start + (frame.q * f64::from(cell.x) * scale + axis * f64::from(cell.y) * scale)
    });
    (base, corners, origin)
}

pub(super) fn snap(f: Frame, scale: f64) -> DVec3 {
    let t = f.n.cross(f.q);
    let d = f.p - f.o;
    let inv = 1.0 / scale;
    f.o + f.q * (f.q.dot(d) * inv).round() * scale + t * (t.dot(d) * inv).round() * scale
}

pub(super) fn compatible(a: Frame, b: Frame, scale: f64, indices: bool) -> (DVec3, DVec3, IVec2, IVec2) {
    let p = middle(a, b);
    let inv = 1.0 / scale;
    let (ax, a_corners, pa) = cell_corners(a, p, scale, inv, indices);
    let (bx, b_corners, pb) = cell_corners(b, p, scale, inv, indices);
    let mut best = f64::INFINITY;
    let mut result = (pa, pb, ax, bx);
    for (i, x) in a_corners.into_iter().enumerate() {
        for (j, y) in b_corners.into_iter().enumerate() {
            let cost = (x - y).length_squared();
            if cost < best {
                best = cost;
                let offset = |i: usize| IVec2::new(i as i32 & 1, i as i32 >> 1);
                result = (x, y, ax + offset(i), bx + offset(j));
            }
        }
    }
    result
}

// The reference's srand/rand sequence on Blender's Linux builds, without global RNG state.
pub(super) struct FieldRng { ring: [u32; 31], next: usize }

impl FieldRng {
    pub fn new(seed: u32) -> Self {
        let mut ring = [0; 31];
        ring[0] = seed.max(1);
        let mut word = i64::from(ring[0] as i32);
        for x in &mut ring[1..] {
            word = (16807 * word) % 2147483647;
            if word < 0 { word += 2147483647; }
            *x = word as u32;
        }
        let mut rng = Self { ring, next: 3 };
        for _ in 0..310 { rng.next(); }
        rng
    }

    pub fn next(&mut self) -> f64 {
        let i = self.next;
        self.ring[i] = self.ring[i].wrapping_add(self.ring[(i + 28) % 31]);
        self.next = (i + 1) % 31;
        f64::from(self.ring[i] >> 1) / f64::from(i32::MAX)
    }
}

pub(super) fn det(x: IVec2, y: IVec2) -> i64 {
    i64::from(x.x) * i64::from(y.y) - i64::from(x.y) * i64::from(y.x)
}
