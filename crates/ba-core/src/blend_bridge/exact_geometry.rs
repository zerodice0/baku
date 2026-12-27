//! Exact predicates and constructions shared by polygon Boolean operations.
//!
//! Blender's coordinates originate as binary32 values. Lift them to integer
//! multiples of 2^-149 and keep intersection points in homogeneous form.
use glam::{DVec3, Vec3};
use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_traits::{ToPrimitive, Zero};
use std::{borrow::Cow, hash::{Hash,Hasher}, sync::{Arc,LazyLock,OnceLock}, time::Instant};

pub(crate) struct BooleanTrace(Option<(Instant,f64)>);

impl BooleanTrace {
    pub(crate) fn start() -> Self { Self::start_when(|| true) }

    pub(crate) fn start_when(active: impl FnOnce() -> bool) -> Self {
        static ENABLED: LazyLock<bool> = LazyLock::new(|| std::env::var_os("BAKU_BOOLEAN_PROFILE").is_some());
        Self((*ENABLED && active()).then(|| (Instant::now(),process_ms())))
    }

    pub(crate) fn enabled(&self) -> bool { self.0.is_some() }

    pub(crate) fn phase(&mut self, label: &str) {
        if let Some((last,cpu)) = &mut self.0 {
            let now = Instant::now();
            let cpu_now = process_ms();
            eprintln!("boolean profile {label}: {:.3} ms wall, {:.3} ms CPU", (now-*last).as_secs_f64()*1000.0,cpu_now-*cpu);
            *last = now;
            *cpu = cpu_now;
        }
    }
}

#[cfg(target_os = "linux")]
fn process_ms() -> f64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    t.tv_sec as f64 * 1000.0 + t.tv_nsec as f64 * 1e-6
}

#[cfg(not(target_os = "linux"))]
fn process_ms() -> f64 { f64::NAN }

pub(crate) fn interpolation_axes(normal: Vec3) -> [Vec3; 2] {
    let [x,y,z] = normal.to_array();
    let xy = x*x+y*y;
    if xy <= f32::EPSILON {
        return [if z < 0.0 { -Vec3::X } else { Vec3::X }, Vec3::Y];
    }
    let a = Vec3::new(y,-x,0.0) * xy.sqrt().recip();
    [a,Vec3::new(-z*a.y,z*a.x,x*a.y-y*a.x)]
}

pub(crate) type Int = BigInt;
type V = [Int; 3];

/// Hash of Blender's canonical plane, whose first nonzero normal term is 1.
pub(crate) fn plane_hash(key: &[Int;4]) -> u64 {
    let scale = key[..3].iter().find(|n| !n.is_zero()).unwrap();
    let bits = |i: usize| {
        let q = quotient(&key[i],scale);
        if q==0.0 { 0 } else if i==3 { (-q*2.0f64.powi(-149)).to_bits() } else { q.to_bits() }
    };
    (0..4).map(|i| {
        let b = bits(i);
        (b>>(56-i))^(b>>(46-i))^b
    }).fold(0,|a,b| a^b)
}

#[derive(Clone,Debug)]
pub(crate) struct Point {
    co: DVec3,
    exact: Option<Arc<Homogeneous>>,
}

#[derive(Clone,Debug,PartialEq,Eq)]
struct Homogeneous {
    xyz: V,
    w: Int,
}

impl Hash for Point {
    fn hash<H:Hasher>(&self,state:&mut H) {
        for x in self.co.to_array() { (if x==0.0 {0} else {x.to_bits()}).hash(state); }
    }
}

impl PartialEq for Point {
    fn eq(&self,other:&Self)->bool {
        self.co==other.co && match (&self.exact,&other.exact) {
            (None,None)=>true,
            (Some(a),Some(b))=>a==b,
            (Some(a),None)=>**a==*other.homogeneous(),
            (None,Some(b))=>*self.homogeneous()==**b,
        }
    }
}

impl Eq for Point {}

fn from_float(v: f32) -> Int {
    let bits = v.to_bits();
    let exp = (bits >> 23) & 255;
    let frac = bits & 0x7fffff;
    if exp == 255 { return Int::default(); }
    let n = if exp == 0 { Int::from(frac) }
        else { Int::from(frac | 0x800000) << (exp - 1) as usize };
    if bits >> 31 == 0 { n } else { -n }
}

fn quotient(num: &Int, den: &Int) -> f64 {
    if num.is_zero() { return 0.0; }
    let (n,d) = (num.magnitude(),den.magnitude());
    let exp = n.bits() as i32 - d.bits() as i32;
    if exp >= 0 && n < &(d << exp as usize) || exp < 0 && &(n << (-exp) as usize) < d {
        return scaled_quotient(num,den,53-exp);
    }
    scaled_quotient(num,den,52-exp)
}

fn scaled_quotient(num: &Int, den: &Int, shift: i32) -> f64 {
    let (n,d) = (num.magnitude(),den.magnitude());
    let bits = if shift >= 0 { (n << shift as usize)/d } else { n/(d << (-shift) as usize) };
    let sign = if num.sign()==den.sign() {1.0}else{-1.0};
    sign*bits.to_f64().unwrap()*2.0_f64.powi(-shift)
}

impl Point {
    pub(crate) fn from_vec(p:Vec3)->Self {
        Self {co:p.as_dvec3(),exact:None}
    }
    fn homogeneous(&self)->Cow<'_,Homogeneous> {
        self.exact.as_deref().map_or_else(|| Cow::Owned(Homogeneous {
            xyz:self.co.as_vec3().to_array().map(from_float),w:1.into(),
        }),Cow::Borrowed)
    }
    fn new(mut xyz: V, mut w: Int) -> Self {
        debug_assert!(!w.is_zero());
        if w.sign() == Sign::Minus { xyz = xyz.map(std::ops::Neg::neg); w = -w; }
        let g = xyz.iter().fold(w.clone(), |g, c| g.gcd(c));
        if g != Int::from(1) { for c in &mut xyz { *c /= &g; } w /= g; }
        let co = DVec3::from_array(std::array::from_fn(|i| quotient(&xyz[i],&w)*2.0f64.powi(-149)));
        Self {co,exact:Some(Arc::new(Homogeneous {xyz,w}))}
    }
    pub(crate) fn to_double(&self) -> DVec3 { self.co }
    pub(crate) fn translated_x(&self) -> Self {
        let h = self.homogeneous();
        let mut xyz = h.xyz.clone();
        xyz[0] += &h.w << 149;
        Self::new(xyz, h.w.clone())
    }
    pub(crate) fn to_vec(&self) -> Vec3 { self.to_double().as_vec3() }
    fn delta(&self, other: &Self) -> V {
        let (a,b) = (self.homogeneous(),other.homogeneous());
        std::array::from_fn(|i| &a.xyz[i]*&b.w - &b.xyz[i]*&a.w)
    }
    fn crossing(a: &Self, da: &Int, b: &Self, db: &Int) -> Self {
        // da and db are plane numerators; the denominators cancel.
        let (a,b) = (a.homogeneous(),b.homogeneous());
        Self::new(std::array::from_fn(|i| &a.xyz[i]*db - &b.xyz[i]*da), &a.w*db - &b.w*da)
    }
    pub(crate) fn centroid([a,b,c]: [&Self; 3]) -> Self {
        let [a,b,c] = [a,b,c].map(Self::homogeneous);
        let [ab, bc, ac] = [&a.w*&b.w, &b.w*&c.w, &a.w*&c.w];
        Self::new(std::array::from_fn(|i| &a.xyz[i]*&bc + &b.xyz[i]*&ac + &c.xyz[i]*&ab), &ab*&c.w*3)
    }
    pub(crate) fn cmp_axis(&self, other: &Self, axis: usize) -> std::cmp::Ordering {
        self.co[axis].partial_cmp(&other.co[axis]).unwrap().then_with(|| {
            if self.exact.is_none() && other.exact.is_none() { return std::cmp::Ordering::Equal; }
            let (a,b) = (self.homogeneous(),other.homogeneous());
            (&a.xyz[axis]*&b.w).cmp(&(&b.xyz[axis]*&a.w))
        })
    }
}

fn vector_cross(a: &V, b: &V) -> V {
    std::array::from_fn(|i| &a[(i+1)%3]*&b[(i+2)%3] - &a[(i+2)%3]*&b[(i+1)%3])
}
fn dot(a: &V, b: &V) -> Int { (0..3).map(|i| &a[i]*&b[i]).sum() }

pub(crate) struct Triangle {
    pub(crate) vertices: [usize; 3],
    normal: OnceLock<Box<V>>,
    sign: Sign,
    pub(crate) axis: usize,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Hit { Outside, Edge, Inside }

/// An outward-rounded enclosure for the filtered rational predicates.
#[derive(Clone, Copy)]
struct Interval(f64,f64);

impl Interval {
    fn sub(self, b: Self) -> Self {
        Self((self.0-b.1).next_down(),(self.1-b.0).next_up())
    }

    fn add(self, b: Self) -> Self {
        Self((self.0+b.0).next_down(),(self.1+b.1).next_up())
    }

    fn mul(self, b: Self) -> Self {
        let [a,b,c,d] = [self.0*b.0,self.0*b.1,self.1*b.0,self.1*b.1];
        Self(a.min(b).min(c).min(d).next_down(),a.max(b).max(c).max(d).next_up())
    }

    fn sign(self) -> Option<i8> {
        if self.0>0.0 {Some(1)} else if self.1<0.0 {Some(-1)} else {None}
    }

    fn magnitude(self) -> Self {
        let (a,b) = (self.0.abs(),self.1.abs());
        Self(if self.0<=0.0 && self.1>=0.0 {0.0} else {a.min(b)}, a.max(b))
    }
}

impl Point {
    fn interval(&self) -> Option<[Interval;3]> {
        let co = self.co.to_array();
        let Some(exact) = &self.exact else {
            return self.co.is_finite().then(|| co.map(|v|Interval(v,v)));
        };
        let mut out = co.map(|v| Interval(v,v));
        for i in 0..3 {
            let v = co[i];
            if v.is_normal() {
                // scaled_quotient truncates the magnitude to 53 bits. Its
                // power-of-two scaling is exact for a normal result.
                if v<0.0 { out[i].0=v.next_down(); }
                else { out[i].1=v.next_up(); }
            } else if !exact.xyz[i].is_zero() {
                return None;
            }
        }
        Some(out)
    }
}

fn interval_normal(a: &Point, b: &Point, c: &Point) -> Option<[Interval;3]> {
    let (a,b,c) = (a.interval()?,b.interval()?,c.interval()?);
    let ab = std::array::from_fn::<_,3,_>(|i| b[i].sub(a[i]));
    let ac = std::array::from_fn::<_,3,_>(|i| c[i].sub(a[i]));
    Some(std::array::from_fn(|i| {
        let (j,k) = ((i+1)%3,(i+2)%3);
        ab[j].mul(ac[k]).sub(ab[k].mul(ac[j]))
    }))
}

impl Triangle {
    pub(crate) fn new(vertices: [usize; 3], points: &[Point]) -> Option<Self> {
        let [a,b,c] = vertices.map(|i| &points[i]);
        if [a,b,c].iter().all(|p| p.exact.is_none()) {
            let (ab,ac) = (b.co-a.co,c.co-a.co);
            let n = ab.cross(ac);
            let error = DVec3::from_array(std::array::from_fn(|i| {
                let [j,k] = [(i+1)%3,(i+2)%3];
                (ab[j].abs()*ac[k].abs()+ab[k].abs()*ac[j].abs())*f64::EPSILON*4.0
            }));
            let axis = (0..3).max_by(|&a,&b| n[a].abs().total_cmp(&n[b].abs())).unwrap();
            let strength = n[axis].abs()-error[axis];
            if strength>0.0 && (0..3).all(|i| i==axis || strength>n[i].abs()+error[i]) {
                let sign = if n[axis]>0.0 {Sign::Plus} else {Sign::Minus};
                return Some(Self {vertices,normal:OnceLock::new(),sign,axis});
            }
        }
        if let Some(n) = interval_normal(a,b,c) {
            let mag = n.map(Interval::magnitude);
            let axis = (0..3).max_by(|&i,&j|mag[i].0.total_cmp(&mag[j].0)).unwrap();
            if (0..3).all(|i| i==axis || mag[axis].0>mag[i].1)
                && let Some(sign) = n[axis].sign()
            {
                let sign = if sign>0 {Sign::Plus} else {Sign::Minus};
                return Some(Self {vertices,normal:OnceLock::new(),sign,axis});
            }
        }
        let normal = vector_cross(&b.delta(a),&c.delta(a));
        let axis = (0..3).max_by(|&a,&b| normal[a].magnitude().cmp(normal[b].magnitude())).unwrap();
        let sign = normal[axis].sign();
        (sign!=Sign::NoSign).then(|| Self {vertices,normal:OnceLock::from(Box::new(normal)),sign,axis})
    }

    fn normal(&self,points:&[Point])->&V {
        self.normal.get_or_init(|| {
            let [a,b,c] = self.vertices.map(|i| &points[i]);
            Box::new(vector_cross(&b.delta(a),&c.delta(a)))
        })
    }
    fn orientation(&self, p: &Point, points: &[Point]) -> Int {
        dot(self.normal(points), &p.delta(&points[self.vertices[0]]))
    }
    /// Sign of the height of `p` over this triangle.
    pub(crate) fn side_of(&self, p: &Point, points: &[Point]) -> i8 {
        orient_point(self.vertices.map(|v| &points[v]),p)
    }
    /// Where the line through `a` and `b` crosses this triangle's plane.
    pub(crate) fn crossing(&self, a: &Point, b: &Point, points: &[Point]) -> Point {
        Point::crossing(a,&self.orientation(a,points),b,&self.orientation(b,points))
    }
    /// Whether the normal's `axis` component is not negative.
    pub(crate) fn component_positive(&self, axis: usize, points: &[Point]) -> bool {
        if axis==self.axis { return self.sign==Sign::Plus; }
        self.normal(points)[axis].sign()!=Sign::Minus
    }
    /// The same value for both sides of the same plane.
    pub(crate) fn plane_key(&self, points: &[Point]) -> [Int;4] {
        let normal = self.normal(points);
        let origin = points[self.vertices[0]].homogeneous();
        let mut key: [Int;4] = [
            &normal[0]*&origin.w,&normal[1]*&origin.w,&normal[2]*&origin.w,dot(normal,&origin.xyz),
        ];
        let mut divisor = key.iter().fold(Int::default(),|g,v| g.gcd(v));
        if key.iter().find(|v| !v.is_zero()).is_some_and(|v| v.sign()==Sign::Minus) { divisor = -divisor; }
        for v in &mut key { *v /= &divisor; }
        key
    }
    pub(crate) fn same_side(&self, other: &Self, points:&[Point]) -> bool {
        dot(self.normal(points),other.normal(points)).sign() == Sign::Plus
    }
    pub(crate) fn radial_point(&self, edge: [&Point;2], point: &Point, points: &[Point]) -> [Int;2] {
        let e = edge[1].delta(edge[0]);
        let r = self.normal(points);
        let n = vector_cross(&e, &point.delta(edge[0]));
        [dot(&n,&r), dot(&e,&vector_cross(&r,&n))]
    }

    pub(crate) fn radial_coordinates(
        &self,
        edge: [&Point; 2],
        reference: &Self,
        reversed: bool,
        points:&[Point],
    ) -> [Int; 2] {
        let e = edge[1].delta(edge[0]);
        let (n,r) = (self.normal(points),reference.normal(points));
        let cosine = dot(n,r);
        let turn = dot(&e, &vector_cross(r,n));
        if reversed { [-cosine, -turn] } else { [cosine, turn] }
    }
    fn hit(&self, p: &Point, points: &[Point]) -> Hit {
        let mut boundary = false;
        let axes = [(self.axis+1)%3,(self.axis+2)%3];
        let sign = if self.sign == Sign::Plus {1} else {-1};
        for i in 0..3 {
            let d = orient2d([&points[self.vertices[i]],&points[self.vertices[(i+1)%3]],p],axes);
            if d == 0 { boundary = true; }
            else if d != sign { return Hit::Outside; }
        }
        if boundary { Hit::Edge } else { Hit::Inside }
    }
}

fn orientation_filter([a,b,c]: [DVec3; 3], p: DVec3) -> i32 {
    let (u,v,w) = (a-p,b-p,c-p);
    let x = v.y*w.z;
    let y = v.z*w.y;
    let z = v.z*w.x;
    let t = v.x*w.z;
    let r = v.x*w.y;
    let s = v.y*w.x;
    let det = u.x*(x-y)+u.y*(z-t)+u.z*(r-s);
    let bound = 7.771561172376103e-16
        * (u.x.abs()*(x.abs()+y.abs())+u.y.abs()*(z.abs()+t.abs())+u.z.abs()*(r.abs()+s.abs()));
    if det > bound {1} else if det < -bound {-1} else {0}
}

/// Orientation of binary64 inputs, including a ray origin rounded to binary32.
pub(crate) fn orient3d([a,b,c]: [DVec3;3], p: DVec3) -> i32 {
    let sign = orientation_filter([a,b,c],p);
    if sign != 0 { return sign; }
    let exponent = |v: f64| ((v.to_bits() >> 52) & 2047).max(1) as usize;
    let base = [a,b,c,p].into_iter().flat_map(|v| v.to_array())
        .filter(|&v| v != 0.0).map(exponent).min().unwrap_or(1);
    let lift = |v: f64| {
        if v == 0.0 { return Int::default(); }
        let bits = v.to_bits();
        let significand = (bits & ((1u64<<52)-1)) | if (bits>>52)&2047 == 0 {0} else {1<<52};
        let integer = Int::from(significand) << (exponent(v)-base);
        if bits>>63 == 0 { integer } else { -integer }
    };
    let p = p.to_array().map(lift);
    let [u,v,w] = [a,b,c].map(|v| {
        let v = v.to_array().map(lift);
        std::array::from_fn(|i| &v[i]-&p[i])
    });
    match dot(&u,&vector_cross(&v,&w)).sign() {
        Sign::Plus=>1, Sign::Minus=>-1, Sign::NoSign=>0,
    }
}

/// Sign of the turn `a`, `b`, `c` seen in the two `axes`.
pub(crate) fn orient2d([a,b,c]: [&Point;3], [x,y]: [usize;2]) -> i8 {
    if a.exact.is_some() || b.exact.is_some() || c.exact.is_some() {
        if let (Some(a),Some(b),Some(c)) = (a.interval(),b.interval(),c.interval()) {
            let cross = b[x].sub(a[x]).mul(c[y].sub(a[y])).sub(b[y].sub(a[y]).mul(c[x].sub(a[x])));
            if let Some(sign) = cross.sign() { return sign; }
        }
        return signum(&side_in(a,b,c,[x,y]));
    }
    let (p,q,r) = (a.co,b.co,c.co);
    let det = (p[x]-r[x])*(q[y]-r[y])-(p[y]-r[y])*(q[x]-r[x]);
    let bound = ((p[x].abs()+r[x].abs())*(q[y].abs()+r[y].abs())
        + (p[y].abs()+r[y].abs())*(q[x].abs()+r[x].abs())) * 6.0 * f64::EPSILON;
    if det.abs()>bound { return if det>0.0 {1} else {-1}; }
    signum(&side_in(a,b,c,[x,y]))
}

fn signum(value: &Int) -> i8 {
    match value.sign() {Sign::Minus=>-1,Sign::NoSign=>0,Sign::Plus=>1}
}

/// The numerator of the turn `a`, `b`, `p`, proportional to the weight of `p`.
fn side_in(a: &Point, b: &Point, p: &Point, [x,y]: [usize;2]) -> Int {
    let ab = b.delta(a);
    let ap = p.delta(a);
    &ab[x]*&ap[y]-&ab[y]*&ap[x]
}

/// Whether `d` is inside the circle through the counterclockwise `a`, `b`, `c`.
pub(crate) fn in_circle([a,b,c,d]: [&Point;4], [x,y]: [usize;2]) -> bool {
    let [p,q,r] = [a,b,c].map(|v| [v.co[x]-d.co[x],v.co[y]-d.co[y]]);
    let [sp,sq,sr] = [a,b,c].map(|v| [v.co[x].abs()+d.co[x].abs(),v.co[y].abs()+d.co[y].abs()]);
    let lift = |v: [f64;2]| v[0]*v[0]+v[1]*v[1];
    let det = lift(p)*(q[0]*r[1]-r[0]*q[1]) + lift(q)*(r[0]*p[1]-p[0]*r[1]) + lift(r)*(p[0]*q[1]-q[0]*p[1]);
    let bound = (lift(sp)*(sq[0]*sr[1]+sr[0]*sq[1]) + lift(sq)*(sr[0]*sp[1]+sp[0]*sr[1])
        + lift(sr)*(sp[0]*sq[1]+sq[0]*sp[1])) * 14.0 * f64::EPSILON;
    if det.abs()>bound { return det>0.0; }
    let [a,b,c] = [a,b,c].map(|p| {
        let delta = p.delta(d);
        let scale = &p.homogeneous().w*&d.homogeneous().w;
        let [x,y] = [&delta[x],&delta[y]];
        [x*&scale,y*&scale,x*x+y*y]
    });
    dot(&a,&vector_cross(&b,&c)).sign()==Sign::Plus
}

/// Whether the collinear `b` lies between `a` and `c`.
pub(crate) fn between_2d([a,b,c]: [&Point;3], [x,y]: [usize;2]) -> bool {
    let dot = |u: V, v: V| &u[x]*&v[x]+&u[y]*&v[y];
    dot(b.delta(a),c.delta(a)).sign()!=Sign::Minus && dot(c.delta(b),c.delta(a)).sign()!=Sign::Minus
}

/// Where the line of `c`-`d` crosses the segment `a`-`b`.
pub(crate) enum Crossing {
    Start,
    End,
    Parallel,
    Inside(Box<Point>),
}

pub(crate) fn line_crossing([a,b]: [&Point;2], [c,d]: [&Point;2], axes: [usize;2]) -> Crossing {
    let (da,db) = (side_in(c,d,a,axes),side_in(c,d,b,axes));
    let (left,right) = (&da*&b.homogeneous().w,&db*&a.homogeneous().w);
    if left==right { return Crossing::Parallel; }
    if da.is_zero() { return Crossing::Start; }
    if db.is_zero() { return Crossing::End; }
    if da.sign()==db.sign() {
        return if left.magnitude()<right.magnitude() {Crossing::Start} else {Crossing::End};
    }
    Crossing::Inside(Box::new(Point::crossing(a,&da,b,&db)))
}

#[cfg(test)]
mod interval_tests {
    use super::*;

    #[test]
    fn rational_plane_sign_survives_equal_rounded_coordinates() {
        // The plane sits a hair above 1, where conversion truncates every point to the same double.
        let one: Int = Int::from(1) << 149usize;
        let unit: Int = &one + 2;
        let at = |x:Int,y:u8,z:u8| Point::new([x,&one*y,&one*z],1.into());
        let (a,b,c) = (at(unit.clone(),0,0),at(unit.clone(),1,0),at(unit.clone(),0,1));
        let above = at(&unit+1,0,0);
        let below = at(&unit-1,0,0);
        assert_eq!(above.co,below.co);
        assert_eq!(above.co,a.co);
        assert_eq!(orient_point([&a,&b,&c],&above),1);
        assert_eq!(orient_point([&a,&b,&c],&below),-1);
        assert_eq!(orient2d([&a,&b,&above],[0,1]),-1);
        assert_eq!(orient2d([&a,&b,&below],[0,1]),1);
    }
}

/// Sign of the height of `p` over the plane of the counterclockwise `a`, `b`, `c`.
pub(crate) fn orient_point([a,b,c]: [&Point;3], p: &Point) -> i8 {
    if [a,b,c].iter().any(|&v| std::ptr::eq(v,p)) { return 0; }
    if [a,b,c,p].iter().all(|v| v.exact.is_none()) {
        return -orient3d([a.co,b.co,c.co],p.co) as i8;
    }
    if let (Some(n),Some(ia),Some(ip)) = (interval_normal(a,b,c),a.interval(),p.interval()) {
        let [x,y,z] = std::array::from_fn(|i| n[i].mul(ip[i].sub(ia[i])));
        if let Some(sign) = x.add(y).add(z).sign() { return sign; }
    }
    signum(&dot(&vector_cross(&b.delta(a),&c.delta(a)),&p.delta(a)))
}

pub(crate) struct Winding {
    pub(crate) positive: Vec<i32>,
    pub(crate) negative: Vec<i32>,
    pub(crate) covering: [Option<usize>;2],
    origins: rustc_hash::FxHashSet<usize>,
    candidates: Vec<usize>,
}

impl Winding {
    pub(crate) fn new(shapes: usize) -> Self {
        Self {
            positive: vec![0; shapes],
            negative: vec![0; shapes],
            covering: [None;2],
            origins: Default::default(),
            candidates: Vec::new(),
        }
    }

    /// Evaluate both sides of the fragment. A ray that crosses an edge or vertex
    /// is replaced with another rational ray instead of snapping the intersection.
    pub(crate) fn cast<'a>(
        &mut self,
        p: &Point,
        reference: &Triangle,
        points: &[Point],
        mut query: impl FnMut(Vec3, DVec3, &mut Vec<usize>),
        facet: impl Fn(usize) -> (&'a Triangle, usize, usize),
    ) {
        let rounded = p.to_vec();
        for v in 0i64.. {
            let direction: V = [1000.into(), Int::from(v)+50, Int::from(v)*v+10];
            let orient = dot(reference.normal(points), &direction).sign();
            if orient == Sign::NoSign { continue; }
            self.positive.fill(0);
            self.negative.fill(0);
            self.covering = [None;2];
            self.origins.clear();
            query(rounded, DVec3::from_array(direction.each_ref().map(|d| d.to_f64().unwrap())), &mut self.candidates);
            let mut ambiguous = false;
            for &i in &self.candidates {
                let (t, shape, face) = facet(i);
                let distance = t.orientation(p, points);
                let slope = dot(t.normal(points), &direction);
                if slope.is_zero() {
                    if distance.is_zero() { ambiguous = true; break; }
                    continue;
                }
                if distance.sign() == slope.sign() { continue; }
                let origin = &points[t.vertices[0]];
                let at = if distance.is_zero() {
                    if t.hit(p, points) == Hit::Outside { continue; }
                    if self.origins.insert(face) {
                        let covering = &mut self.covering[usize::from(!reference.same_side(t,points))];
                        *covering = Some(covering.map_or(face, |f| f.min(face)));
                        self.negative[shape] += if slope.sign() == Sign::Plus { 1 } else { -1 };
                    }
                    continue;
                } else {
                    let (p,origin) = (p.homogeneous(),origin.homogeneous());
                    let w = &p.w*&origin.w*&slope;
                    let xyz = std::array::from_fn(|i| &p.xyz[i]*&origin.w*&slope - &distance*&direction[i]);
                    Point::new(xyz,w)
                };
                match t.hit(&at, points) {
                    Hit::Outside => continue,
                    Hit::Edge => { ambiguous = true; break; }
                    Hit::Inside => (),
                }
                let sign = if slope.sign() == Sign::Plus { 1 } else { -1 };
                self.positive[shape] += sign;
                self.negative[shape] += sign;
            }
            if !ambiguous {
                if orient == Sign::Minus {
                    std::mem::swap(&mut self.positive, &mut self.negative);
                }
                return;
            }
        }
        unreachable!()
    }
}

/// Compare edge directions in the plane spanned by the ordinate and abscissa.
pub(crate) fn steepest_edge(
    point: &Point, toward: Option<&Point>, edges: impl Iterator<Item = usize>, points: &[Point],
) -> Option<usize> {
    let axes = toward.map(|toward| {
        let d = toward.delta(point);
        let i = d.iter().position(|v| !v.is_zero()).unwrap_or(0);
        let j = (i+1)%3;
        let mut ortho: V = Default::default();
        ortho[i] = d[j].clone();
        ortho[j] = -&d[i];
        (d, ortho)
    });
    let mut best: Option<(usize, Int, Int)> = None;
    for v in edges {
        let diff = points[v].delta(point);
        let (dx,dy) = if let Some((x,y)) = &axes {
            (dot(&diff,x), dot(&diff,y))
        } else {
            let [x,y,_] = diff;
            (x,y)
        };
        if dx.is_zero() { return Some(v); }
        if best.as_ref().is_none_or(|(_,x,y)| (&dy*x).magnitude() > (&dx*y).magnitude()) {
            best = Some((v,dx,dy));
        }
    }
    best.map(|(v,_,_)| v)
}

#[derive(Clone, Copy)]
pub(crate) enum NearestFeature { Vertex(usize), Edge(usize), Face }

pub(crate) fn nearest_triangle(p: &Point, triangle: [&Point; 3]) -> (NearestFeature, [Int;2]) {
    use NearestFeature::{Edge, Face, Vertex};
    let [p,a,b,c] = [p,triangle[0],triangle[1],triangle[2]].map(Point::homogeneous);
    let scale = &p.w * &a.w * &b.w * &c.w;
    let same_basis = |h: &Homogeneous| {
        let factor = &scale/&h.w;
        h.xyz.each_ref().map(|x| x*&factor)
    };
    let [p,a,b,c] = [&p,&a,&b,&c].map(|h| same_basis(h));
    let sub = |a: &V, b: &V| std::array::from_fn(|i| &a[i]-&b[i]);
    let (ab,ac,ap,bp,cp) = (sub(&b,&a),sub(&c,&a),sub(&p,&a),sub(&p,&b),sub(&p,&c));
    let vertex = |v, diff: &V| (Vertex(v), [dot(diff,diff), &scale*&scale]);
    let edge = |i, v: &V, diff: &V, num: &Int, den: &Int| {
        let delta = std::array::from_fn(|j| &diff[j]*den - &v[j]*num);
        let d = &scale*den;
        (Edge(i), [dot(&delta,&delta), &d*&d])
    };
    let (d1,d2) = (dot(&ab,&ap),dot(&ac,&ap));
    let positive = |n: &Int| n.sign()!=Sign::Minus;
    let negative = |n: &Int| n.sign()!=Sign::Plus;
    if negative(&d1) && negative(&d2) { return vertex(0,&ap); }
    let (d3,d4) = (dot(&ab,&bp),dot(&ac,&bp));
    if positive(&d3) && d4<=d3 { return vertex(1,&bp); }
    let vc = &d1*&d4 - &d3*&d2;
    if negative(&vc) && positive(&d1) && negative(&d3) { return edge(0,&ab,&ap,&d1,&(&d1-&d3)); }
    let (d5,d6) = (dot(&ab,&cp),dot(&ac,&cp));
    if positive(&d6) && d5<=d6 { return vertex(2,&cp); }
    let vb = &d5*&d2 - &d1*&d6;
    if negative(&vb) && positive(&d2) && negative(&d6) { return edge(2,&ac,&ap,&d2,&(&d2-&d6)); }
    let va = &d3*&d6 - &d5*&d4;
    let (bc0,bc1) = (&d4-&d3, &d5-&d6);
    if negative(&va) && positive(&bc0) && positive(&bc1) {
        return edge(1,&sub(&c,&b),&bp,&bc0,&(&bc0+&bc1));
    }
    let normal = vector_cross(&ab,&ac);
    let distance = dot(&normal,&ap);
    (Face, [&distance*&distance, dot(&normal,&normal)*&scale*&scale])
}

pub(crate) fn radial_compare(a: &[Int; 2], b: &[Int; 2]) -> std::cmp::Ordering {
    let half = |[x,y]: &[Int; 2]| y.sign()==Sign::Minus || y.is_zero() && x.sign()==Sign::Minus;
    half(a).cmp(&half(b)).then_with(|| {
        match (&a[0]*&b[1] - &a[1]*&b[0]).sign() {
            Sign::Plus => std::cmp::Ordering::Less,
            Sign::Minus => std::cmp::Ordering::Greater,
            Sign::NoSign => std::cmp::Ordering::Equal,
        }
    })
}
