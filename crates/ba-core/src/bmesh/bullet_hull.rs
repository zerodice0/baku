//! `btConvexHullComputer` (Preparata-Hong, Ole Kniemeyer) without shrinking,
//! which Blender's Convex Hull operator uses. Exact integer predicates on the
//! quantised input; vertex, face and loop order are Bullet's.

use glam::Vec3;

const NIL: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
struct P {
    x: i64,
    y: i64,
    z: i64,
}
impl std::ops::Sub for P {
    type Output = P;
    fn sub(self, b: P) -> P {
        P { x: self.x - b.x, y: self.y - b.y, z: self.z - b.z }
    }
}
impl P {
    fn dot(self, b: P) -> i64 {
        self.x * b.x + self.y * b.y + self.z * b.z
    }
    fn cross(self, b: P) -> P {
        P {
            x: self.y * b.z - self.z * b.y,
            y: self.z * b.x - self.x * b.z,
            z: self.x * b.y - self.y * b.x,
        }
    }
    fn is_zero(self) -> bool {
        self.x == 0 && self.y == 0 && self.z == 0
    }
}

#[derive(Clone, Copy)]
struct Rational {
    num: u64,
    den: u64,
    sign: i32,
}
impl Rational {
    fn new(n: i64, d: i64) -> Self {
        let mut sign = n.signum() as i32;
        if d < 0 {
            sign = -sign;
        }
        Self { num: n.unsigned_abs(), den: d.unsigned_abs(), sign }
    }
    fn is_nan(self) -> bool {
        self.sign == 0 && self.den == 0
    }
    fn is_negative_infinity(self) -> bool {
        self.sign < 0 && self.den == 0
    }
    fn compare(self, b: Self) -> i32 {
        if self.sign != b.sign {
            return self.sign - b.sign;
        }
        if self.sign == 0 {
            return 0;
        }
        let a = u128::from(self.num) * u128::from(b.den);
        let c = u128::from(self.den) * u128::from(b.num);
        self.sign * a.cmp(&c) as i32
    }
}

struct Vertex {
    next: u32,
    prev: u32,
    edges: u32,
    point: P,
    index: usize,
}
#[derive(Clone, Copy)]
struct Edge {
    next: u32,
    prev: u32,
    reverse: u32,
    target: u32,
    copy: i32,
}

#[derive(Clone, Copy)]
struct Hull {
    min_xy: u32,
    max_xy: u32,
    min_yx: u32,
    max_yx: u32,
}
impl Hull {
    fn single(v: u32) -> Self {
        Self { min_xy: v, max_xy: v, min_yx: v, max_yx: v }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Orientation {
    None,
    Clockwise,
    CounterClockwise,
}

struct Internal {
    v: Vec<Vertex>,
    e: Vec<Edge>,
    free: Vec<u32>,
    stamp: i32,
}

impl Internal {
    fn point(&self, v: u32) -> P {
        self.v[v as usize].point
    }
    fn next(&self, e: u32) -> u32 {
        self.e[e as usize].next
    }
    fn prev(&self, e: u32) -> u32 {
        self.e[e as usize].prev
    }
    fn rev(&self, e: u32) -> u32 {
        self.e[e as usize].reverse
    }
    fn target(&self, e: u32) -> u32 {
        self.e[e as usize].target
    }
    fn tp(&self, e: u32) -> P {
        self.point(self.target(e))
    }
    fn link(&mut self, e: u32, n: u32) {
        self.e[e as usize].next = n;
        self.e[n as usize].prev = e;
    }

    fn new_edge_pair(&mut self, from: u32, to: u32) -> u32 {
        let take = |s: &mut Self| {
            s.free.pop().unwrap_or_else(|| {
                s.e.push(Edge { next: NIL, prev: NIL, reverse: NIL, target: NIL, copy: 0 });
                s.e.len() as u32 - 1
            })
        };
        let a = take(self);
        let b = take(self);
        let copy = self.stamp;
        self.e[a as usize] = Edge { next: NIL, prev: NIL, reverse: b, target: to, copy };
        self.e[b as usize] = Edge { next: NIL, prev: NIL, reverse: a, target: from, copy };
        a
    }

    fn remove_edge_pair(&mut self, edge: u32) {
        let r = self.rev(edge);
        let n = self.next(edge);
        let from = self.target(r);
        if n != edge {
            let p = self.prev(edge);
            self.e[n as usize].prev = p;
            self.e[p as usize].next = n;
            self.v[from as usize].edges = n;
        } else {
            self.v[from as usize].edges = NIL;
        }
        let n = self.next(r);
        let to = self.target(edge);
        if n != r {
            let p = self.prev(r);
            self.e[n as usize].prev = p;
            self.e[p as usize].next = n;
            self.v[to as usize].edges = n;
        } else {
            self.v[to as usize].edges = NIL;
        }
        // The pool hands back the last freed object first.
        self.free.push(edge);
        self.free.push(r);
    }

    fn merge_projection(&mut self, h0: &mut Hull, h1: &mut Hull) -> (bool, u32, u32) {
        let v0 = h0.max_yx;
        let mut v1 = h1.min_yx;
        if self.point(v0).x == self.point(v1).x && self.point(v0).y == self.point(v1).y {
            let v1p = self.v[v1 as usize].prev;
            if v1p == v1 {
                let c0 = v0;
                if self.v[v1 as usize].edges != NIL {
                    v1 = self.target(self.v[v1 as usize].edges);
                }
                return (false, c0, v1);
            }
            let v1n = self.v[v1 as usize].next;
            self.v[v1p as usize].next = v1n;
            self.v[v1n as usize].prev = v1p;
            let (n, p) = (self.point(v1n), self.point(v1p));
            if v1 == h1.min_xy {
                h1.min_xy = if n.x < p.x || n.x == p.x && n.y < p.y { v1n } else { v1p };
            }
            if v1 == h1.max_xy {
                h1.max_xy = if n.x > p.x || n.x == p.x && n.y > p.y { v1n } else { v1p };
            }
        }

        let mut v0 = h0.max_xy;
        let mut v1 = h1.max_xy;
        let (mut v00, mut v10) = (NIL, NIL);
        let mut sign = 1;
        let next = |s: &Self, v: u32| s.v[v as usize].next;
        let prev = |s: &Self, v: u32| s.v[v as usize].prev;
        for side in 0..2 {
            let mut dx = (self.point(v1).x - self.point(v0).x) * sign;
            if dx > 0 {
                loop {
                    let dy = self.point(v1).y - self.point(v0).y;
                    let w0 = if side == 1 { next(self, v0) } else { prev(self, v0) };
                    if w0 != v0 {
                        let dx0 = (self.point(w0).x - self.point(v0).x) * sign;
                        let dy0 = self.point(w0).y - self.point(v0).y;
                        if dy0 <= 0 && (dx0 == 0 || dx0 < 0 && dy0 * dx <= dy * dx0) {
                            v0 = w0;
                            dx = (self.point(v1).x - self.point(v0).x) * sign;
                            continue;
                        }
                    }
                    let w1 = if side == 1 { next(self, v1) } else { prev(self, v1) };
                    if w1 != v1 {
                        let dx1 = (self.point(w1).x - self.point(v1).x) * sign;
                        let dy1 = self.point(w1).y - self.point(v1).y;
                        let dxn = (self.point(w1).x - self.point(v0).x) * sign;
                        if dxn > 0 && dy1 < 0 && (dx1 == 0 || dx1 < 0 && dy1 * dx < dy * dx1) {
                            v1 = w1;
                            dx = dxn;
                            continue;
                        }
                    }
                    break;
                }
            } else if dx < 0 {
                loop {
                    let dy = self.point(v1).y - self.point(v0).y;
                    let w1 = if side == 1 { prev(self, v1) } else { next(self, v1) };
                    if w1 != v1 {
                        let dx1 = (self.point(w1).x - self.point(v1).x) * sign;
                        let dy1 = self.point(w1).y - self.point(v1).y;
                        if dy1 >= 0 && (dx1 == 0 || dx1 < 0 && dy1 * dx <= dy * dx1) {
                            v1 = w1;
                            dx = (self.point(v1).x - self.point(v0).x) * sign;
                            continue;
                        }
                    }
                    let w0 = if side == 1 { prev(self, v0) } else { next(self, v0) };
                    if w0 != v0 {
                        let dx0 = (self.point(w0).x - self.point(v0).x) * sign;
                        let dy0 = self.point(w0).y - self.point(v0).y;
                        let dxn = (self.point(v1).x - self.point(w0).x) * sign;
                        if dxn < 0 && dy0 > 0 && (dx0 == 0 || dx0 < 0 && dy0 * dx < dy * dx0) {
                            v0 = w0;
                            dx = dxn;
                            continue;
                        }
                    }
                    break;
                }
            } else {
                let x = self.point(v0).x;
                let mut y0 = self.point(v0).y;
                let mut w0 = v0;
                loop {
                    let t = if side == 1 { next(self, w0) } else { prev(self, w0) };
                    if t == v0 || self.point(t).x != x || self.point(t).y > y0 {
                        break;
                    }
                    w0 = t;
                    y0 = self.point(t).y;
                }
                v0 = w0;
                let mut y1 = self.point(v1).y;
                let mut w1 = v1;
                loop {
                    let t = if side == 1 { prev(self, w1) } else { next(self, w1) };
                    if t == v1 || self.point(t).x != x || self.point(t).y < y1 {
                        break;
                    }
                    w1 = t;
                    y1 = self.point(t).y;
                }
                v1 = w1;
            }
            if side == 0 {
                v00 = v0;
                v10 = v1;
                v0 = h0.min_xy;
                v1 = h1.min_xy;
                sign = -1;
            }
        }

        self.v[v0 as usize].prev = v1;
        self.v[v1 as usize].next = v0;
        self.v[v00 as usize].next = v10;
        self.v[v10 as usize].prev = v00;
        if self.point(h1.min_xy).x < self.point(h0.min_xy).x {
            h0.min_xy = h1.min_xy;
        }
        if self.point(h1.max_xy).x >= self.point(h0.max_xy).x {
            h0.max_xy = h1.max_xy;
        }
        h0.max_yx = h1.max_yx;
        (true, v00, v10)
    }

    fn orientation(&self, prev: u32, next: u32, s: P, t: P) -> Orientation {
        if self.next(prev) == next {
            if self.prev(prev) == next {
                let n = t.cross(s);
                let origin = self.point(self.target(self.rev(next)));
                let m = (self.tp(prev) - origin).cross(self.tp(next) - origin);
                return if n.dot(m) > 0 { Orientation::CounterClockwise } else { Orientation::Clockwise };
            }
            Orientation::CounterClockwise
        } else if self.prev(prev) == next {
            Orientation::Clockwise
        } else {
            Orientation::None
        }
    }

    fn find_max_angle(&self, ccw: bool, start: u32, s: P, rxs: P, sxrxs: P) -> (u32, Rational) {
        let mut min_cot = Rational::new(0, 0);
        let mut min_edge = NIL;
        let first = self.v[start as usize].edges;
        if first != NIL {
            let mut e = first;
            loop {
                if self.e[e as usize].copy > self.stamp {
                    let t = self.tp(e) - self.point(start);
                    let cot = Rational::new(t.dot(sxrxs), t.dot(rxs));
                    if !cot.is_nan() {
                        if min_edge == NIL {
                            min_cot = cot;
                            min_edge = e;
                        } else {
                            let cmp = cot.compare(min_cot);
                            if cmp < 0 {
                                min_cot = cot;
                                min_edge = e;
                            } else if cmp == 0
                                && ccw == (self.orientation(min_edge, e, s, t) == Orientation::CounterClockwise)
                            {
                                min_edge = e;
                            }
                        }
                    }
                }
                e = self.next(e);
                if e == first {
                    break;
                }
            }
        }
        (min_edge, min_cot)
    }

    fn find_edge_for_coplanar_faces(&self, c0: u32, c1: u32, e0: &mut u32, e1: &mut u32) {
        let (start0, start1) = (*e0, *e1);
        let (p0, p1) = (self.point(c0), self.point(c1));
        let mut et0 = if start0 != NIL { self.tp(start0) } else { p0 };
        let mut et1 = if start1 != NIL { self.tp(start1) } else { p1 };
        let s = p1 - p0;
        let normal = (self.tp(if start0 != NIL { start0 } else { start1 }) - p0).cross(s);
        let dist = p0.dot(normal);
        let perp = s.cross(normal);

        let mut max_dot0 = et0.dot(perp);
        if *e0 != NIL {
            loop {
                let e = self.prev(self.rev(*e0));
                if self.tp(e).dot(normal) < dist || self.e[e as usize].copy == self.stamp {
                    break;
                }
                let dot = self.tp(e).dot(perp);
                if dot <= max_dot0 {
                    break;
                }
                max_dot0 = dot;
                *e0 = e;
                et0 = self.tp(e);
            }
        }
        let mut max_dot1 = et1.dot(perp);
        if *e1 != NIL {
            loop {
                let e = self.next(self.rev(*e1));
                if self.tp(e).dot(normal) < dist || self.e[e as usize].copy == self.stamp {
                    break;
                }
                let dot = self.tp(e).dot(perp);
                if dot <= max_dot1 {
                    break;
                }
                max_dot1 = dot;
                *e1 = e;
                et1 = self.tp(e);
            }
        }

        let mut dx = max_dot1 - max_dot0;
        if dx > 0 {
            loop {
                let dy = (et1 - et0).dot(s);
                if *e0 != NIL {
                    let f0 = self.rev(self.next(*e0));
                    if self.e[f0 as usize].copy > self.stamp {
                        let dx0 = (self.tp(f0) - et0).dot(perp);
                        let dy0 = (self.tp(f0) - et0).dot(s);
                        let turn = if dx0 == 0 {
                            dy0 < 0
                        } else {
                            dx0 < 0 && Rational::new(dy0, dx0).compare(Rational::new(dy, dx)) >= 0
                        };
                        if turn {
                            et0 = self.tp(f0);
                            dx = (et1 - et0).dot(perp);
                            *e0 = if *e0 == start0 { NIL } else { f0 };
                            continue;
                        }
                    }
                }
                if *e1 != NIL {
                    let f1 = self.next(self.rev(*e1));
                    if self.e[f1 as usize].copy > self.stamp {
                        let d1 = self.tp(f1) - et1;
                        if d1.dot(normal) == 0 {
                            let dx1 = d1.dot(perp);
                            let dy1 = d1.dot(s);
                            let dxn = (self.tp(f1) - et0).dot(perp);
                            if dxn > 0
                                && (if dx1 == 0 {
                                    dy1 < 0
                                } else {
                                    dx1 < 0 && Rational::new(dy1, dx1).compare(Rational::new(dy, dx)) > 0
                                })
                            {
                                *e1 = f1;
                                et1 = self.tp(*e1);
                                dx = dxn;
                                continue;
                            }
                        }
                    }
                }
                break;
            }
        } else if dx < 0 {
            loop {
                let dy = (et1 - et0).dot(s);
                if *e1 != NIL {
                    let f1 = self.rev(self.prev(*e1));
                    if self.e[f1 as usize].copy > self.stamp {
                        let dx1 = (self.tp(f1) - et1).dot(perp);
                        let dy1 = (self.tp(f1) - et1).dot(s);
                        let turn = if dx1 == 0 {
                            dy1 > 0
                        } else {
                            dx1 < 0 && Rational::new(dy1, dx1).compare(Rational::new(dy, dx)) <= 0
                        };
                        if turn {
                            et1 = self.tp(f1);
                            dx = (et1 - et0).dot(perp);
                            *e1 = if *e1 == start1 { NIL } else { f1 };
                            continue;
                        }
                    }
                }
                if *e0 != NIL {
                    let f0 = self.prev(self.rev(*e0));
                    if self.e[f0 as usize].copy > self.stamp {
                        let d0 = self.tp(f0) - et0;
                        if d0.dot(normal) == 0 {
                            let dx0 = d0.dot(perp);
                            let dy0 = d0.dot(s);
                            let dxn = (et1 - self.tp(f0)).dot(perp);
                            if dxn < 0
                                && (if dx0 == 0 {
                                    dy0 > 0
                                } else {
                                    dx0 < 0 && Rational::new(dy0, dx0).compare(Rational::new(dy, dx)) < 0
                                })
                            {
                                *e0 = f0;
                                et0 = self.tp(*e0);
                                dx = dxn;
                                continue;
                            }
                        }
                    }
                }
                break;
            }
        }
    }

    /// The edge of `c` lying in the plane of the supporting direction, most turned.
    fn coplanar_start(&self, c: u32, s: P, normal: P, t: P, wanted: Orientation) -> u32 {
        let first = self.v[c as usize].edges;
        let mut start = NIL;
        if first != NIL {
            let mut e = first;
            loop {
                let d = self.tp(e) - self.point(c);
                if d.dot(normal) == 0
                    && d.dot(t) > 0
                    && (start == NIL || self.orientation(start, e, s, P { x: 0, y: 0, z: -1 }) == wanted)
                {
                    start = e;
                }
                e = self.next(e);
                if e == first {
                    break;
                }
            }
        }
        start
    }

    fn merge(&mut self, h0: &mut Hull, h1: &mut Hull) {
        if h1.max_xy == NIL {
            return;
        }
        if h0.max_xy == NIL {
            *h0 = *h1;
            return;
        }
        self.stamp -= 1;

        let (mut to_prev0, mut first_new0, mut head0, mut tail0) = (NIL, NIL, NIL, NIL);
        let (mut to_prev1, mut first_new1, mut head1, mut tail1) = (NIL, NIL, NIL, NIL);
        let (projected, mut c0, mut c1) = self.merge_projection(h0, h1);
        let mut prev_point;
        if projected {
            let s = self.point(c1) - self.point(c0);
            let down = P { x: 0, y: 0, z: -1 };
            let normal = down.cross(s);
            let t = s.cross(normal);
            debug_assert!(!t.is_zero());
            let mut start0 = self.coplanar_start(c0, s, normal, t, Orientation::Clockwise);
            let mut start1 = self.coplanar_start(c1, s, normal, t, Orientation::CounterClockwise);
            if start0 != NIL || start1 != NIL {
                self.find_edge_for_coplanar_faces(c0, c1, &mut start0, &mut start1);
                if start0 != NIL {
                    c0 = self.target(start0);
                }
                if start1 != NIL {
                    c1 = self.target(start1);
                }
            }
            prev_point = self.point(c1);
            prev_point.z += 1;
        } else {
            prev_point = self.point(c1);
            prev_point.x += 1;
        }

        let (first0, first1) = (c0, c1);
        let mut first_run = true;
        loop {
            let s = self.point(c1) - self.point(c0);
            let r = prev_point - self.point(c0);
            let rxs = r.cross(s);
            let sxrxs = s.cross(rxs);
            let (min0, cot0) = self.find_max_angle(false, c0, s, rxs, sxrxs);
            let (min1, cot1) = self.find_max_angle(true, c1, s, rxs, sxrxs);
            if min0 == NIL && min1 == NIL {
                let e = self.new_edge_pair(c0, c1);
                self.link(e, e);
                self.v[c0 as usize].edges = e;
                let e = self.rev(e);
                self.link(e, e);
                self.v[c1 as usize].edges = e;
                return;
            }
            let cmp = if min0 == NIL {
                1
            } else if min1 == NIL {
                -1
            } else {
                cot0.compare(cot1)
            };
            if first_run
                || if cmp >= 0 { !cot1.is_negative_infinity() } else { !cot0.is_negative_infinity() }
            {
                let e = self.new_edge_pair(c0, c1);
                if tail0 != NIL {
                    self.e[tail0 as usize].prev = e;
                } else {
                    head0 = e;
                }
                self.e[e as usize].next = tail0;
                tail0 = e;
                let e = self.rev(e);
                if tail1 != NIL {
                    self.e[tail1 as usize].next = e;
                } else {
                    head1 = e;
                }
                self.e[e as usize].prev = tail1;
                tail1 = e;
            }

            let (mut e0, mut e1) = (min0, min1);
            if cmp == 0 {
                self.find_edge_for_coplanar_faces(c0, c1, &mut e0, &mut e1);
            }

            if cmp >= 0 && e1 != NIL {
                if to_prev1 != NIL {
                    let mut e = self.next(to_prev1);
                    while e != min1 {
                        let n = self.next(e);
                        self.remove_edge_pair(e);
                        e = n;
                    }
                }
                if tail1 != NIL {
                    if to_prev1 != NIL {
                        self.link(to_prev1, head1);
                    } else {
                        let p = self.prev(min1);
                        self.link(p, head1);
                        first_new1 = head1;
                    }
                    self.link(tail1, min1);
                    head1 = NIL;
                    tail1 = NIL;
                } else if to_prev1 == NIL {
                    first_new1 = min1;
                }
                prev_point = self.point(c1);
                c1 = self.target(e1);
                to_prev1 = self.rev(e1);
            }

            if cmp <= 0 && e0 != NIL {
                if to_prev0 != NIL {
                    let mut e = self.prev(to_prev0);
                    while e != min0 {
                        let n = self.prev(e);
                        self.remove_edge_pair(e);
                        e = n;
                    }
                }
                if tail0 != NIL {
                    if to_prev0 != NIL {
                        self.link(head0, to_prev0);
                    } else {
                        let n = self.next(min0);
                        self.link(head0, n);
                        first_new0 = head0;
                    }
                    self.link(min0, tail0);
                    head0 = NIL;
                    tail0 = NIL;
                } else if to_prev0 == NIL {
                    first_new0 = min0;
                }
                prev_point = self.point(c0);
                c0 = self.target(e0);
                to_prev0 = self.rev(e0);
            }

            if c0 == first0 && c1 == first1 {
                if to_prev0 == NIL {
                    self.link(head0, tail0);
                    self.v[c0 as usize].edges = tail0;
                } else {
                    let mut e = self.prev(to_prev0);
                    while e != first_new0 {
                        let n = self.prev(e);
                        self.remove_edge_pair(e);
                        e = n;
                    }
                    if tail0 != NIL {
                        self.link(head0, to_prev0);
                        self.link(first_new0, tail0);
                    }
                }
                if to_prev1 == NIL {
                    self.link(tail1, head1);
                    self.v[c1 as usize].edges = tail1;
                } else {
                    let mut e = self.next(to_prev1);
                    while e != first_new1 {
                        let n = self.next(e);
                        self.remove_edge_pair(e);
                        e = n;
                    }
                    if tail1 != NIL {
                        self.link(to_prev1, head1);
                        self.link(tail1, first_new1);
                    }
                }
                return;
            }
            first_run = false;
        }
    }

    fn compute(&mut self, start: usize, end: usize) -> Hull {
        let n = end - start;
        match n {
            0 => return Hull::single(NIL),
            1 | 2 => {
                let mut v = start as u32;
                if n == 2 && self.point(v) != self.point(v + 1) {
                    let mut w = v + 1;
                    let dx = self.point(v).x - self.point(w).x;
                    let dy = self.point(v).y - self.point(w).y;
                    let result;
                    if dx == 0 && dy == 0 {
                        if self.point(v).z > self.point(w).z {
                            std::mem::swap(&mut v, &mut w);
                        }
                        self.v[v as usize].next = v;
                        self.v[v as usize].prev = v;
                        result = Hull::single(v);
                    } else {
                        self.v[v as usize].next = w;
                        self.v[v as usize].prev = w;
                        self.v[w as usize].next = v;
                        self.v[w as usize].prev = v;
                        let (min_xy, max_xy) = if dx < 0 || dx == 0 && dy < 0 { (v, w) } else { (w, v) };
                        let (min_yx, max_yx) = if dy < 0 || dy == 0 && dx < 0 { (v, w) } else { (w, v) };
                        result = Hull { min_xy, max_xy, min_yx, max_yx };
                    }
                    let e = self.new_edge_pair(v, w);
                    self.link(e, e);
                    self.v[v as usize].edges = e;
                    let e = self.rev(e);
                    self.link(e, e);
                    self.v[w as usize].edges = e;
                    return result;
                }
                let vertex = &mut self.v[v as usize];
                vertex.edges = NIL;
                vertex.next = v;
                vertex.prev = v;
                return Hull::single(v);
            }
            _ => {}
        }
        let split0 = start + n / 2;
        let p = self.v[split0 - 1].point;
        let mut split1 = split0;
        while split1 < end && self.v[split1].point == p {
            split1 += 1;
        }
        let mut result = self.compute(start, split0);
        let mut other = self.compute(split1, end);
        self.merge(&mut result, &mut other);
        result
    }
}

/// `btAlignedObjectArray::quickSort`: unstable, so coincident points keep Bullet's order.
fn quick_sort(a: &mut [(P, usize)], lo: usize, hi: usize) {
    let less = |p: P, q: P| p.y < q.y || p.y == q.y && (p.x < q.x || p.x == q.x && p.z < q.z);
    let (mut i, mut j) = (lo as isize, hi as isize);
    let x = a[(lo + hi) / 2].0;
    loop {
        while less(a[i as usize].0, x) {
            i += 1;
        }
        while less(x, a[j as usize].0) {
            j -= 1;
        }
        if i <= j {
            a.swap(i as usize, j as usize);
            i += 1;
            j -= 1;
        }
        if i > j {
            break;
        }
    }
    if (lo as isize) < j {
        quick_sort(a, lo, j as usize);
    }
    if i < hi as isize {
        quick_sort(a, i as usize, hi);
    }
}

/// Faces of the hull as indices into `points`, in Bullet's face and loop order.
pub(crate) fn hull_faces(points: &[Vec3]) -> Vec<Vec<usize>> {
    if points.is_empty() {
        return Vec::new();
    }
    let (mut min, mut max) = (Vec3::splat(1e30), Vec3::splat(-1e30));
    for &p in points {
        min = min.min(p);
        max = max.max(p);
    }
    let mut s = max - min;
    let max_axis = if s.x < s.y {
        if s.y < s.z { 2 } else { 1 }
    } else if s.x < s.z {
        2
    } else {
        0
    };
    let mut min_axis = if s.x < s.y {
        if s.x < s.z { 0 } else { 2 }
    } else if s.y < s.z {
        1
    } else {
        2
    };
    if min_axis == max_axis {
        min_axis = (max_axis + 1) % 3;
    }
    let med_axis = 3 - max_axis - min_axis;
    s *= 1.0f32 / 10216.0;
    if (med_axis + 1) % 3 != max_axis {
        s *= -1.0;
    }
    for i in 0..3 {
        if s[i] != 0.0 {
            s[i] = 1.0 / s[i];
        }
    }
    let center = (min + max) * 0.5;
    let mut sorted: Vec<_> = points
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let p = (p - center) * s;
            (P { x: p[med_axis] as i64, y: p[max_axis] as i64, z: p[min_axis] as i64 }, i)
        })
        .collect();
    if sorted.len() > 1 {
        let last = sorted.len() - 1;
        quick_sort(&mut sorted, 0, last);
    }
    let count = sorted.len();
    let mut hull = Internal {
        v: sorted
            .into_iter()
            .map(|(point, index)| Vertex { next: NIL, prev: NIL, edges: NIL, point, index })
            .collect(),
        e: Vec::with_capacity(6 * count),
        free: Vec::new(),
        stamp: -3,
    };
    let start = hull.compute(0, count).min_xy;

    // Breadth first from the start vertex, as `btConvexHullComputer::compute` copies.
    let mut order = vec![start];
    let mut seen = vec![false; count];
    seen[start as usize] = true;
    let mut copied = 0;
    while copied < order.len() {
        let first = hull.v[order[copied] as usize].edges;
        copied += 1;
        if first == NIL {
            continue;
        }
        let mut e = first;
        loop {
            if hull.e[e as usize].copy < 0 {
                let r = hull.rev(e);
                hull.e[e as usize].copy = 0;
                hull.e[r as usize].copy = 0;
                let t = hull.target(e);
                if !seen[t as usize] {
                    seen[t as usize] = true;
                    order.push(t);
                }
            }
            e = hull.next(e);
            if e == first {
                break;
            }
        }
    }
    let mut faces = Vec::new();
    for &v in &order {
        let first = hull.v[v as usize].edges;
        if first == NIL {
            continue;
        }
        let mut e = first;
        loop {
            if hull.e[e as usize].copy >= 0 {
                let mut face = Vec::new();
                let mut f = e;
                loop {
                    hull.e[f as usize].copy = -1;
                    face.push(hull.v[hull.target(f) as usize].index);
                    f = hull.prev(hull.rev(f));
                    if f == e {
                        break;
                    }
                }
                faces.push(face);
            }
            e = hull.next(e);
            if e == first {
                break;
            }
        }
    }
    faces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_grid_has_one_outline_per_side() {
        let points: Vec<_> = (0..9).map(|i| Vec3::new((i % 3) as f32, (i / 3) as f32, 0.0)).collect();
        let faces = hull_faces(&points);
        assert_eq!(faces.len(), 2);
        for mut face in faces {
            face.sort_unstable();
            assert_eq!(face, [0, 2, 6, 8]);
        }
    }

    #[test]
    fn a_cube_with_an_inner_point_has_six_quads() {
        let mut points: Vec<_> = (0..8)
            .map(|i| Vec3::new((i & 1) as f32, (i >> 1 & 1) as f32, (i >> 2 & 1) as f32))
            .collect();
        points.push(Vec3::splat(0.5));
        let faces = hull_faces(&points);
        assert_eq!(faces.len(), 6);
        assert!(faces.iter().all(|f| f.len() == 4 && !f.contains(&8)));
    }
}
