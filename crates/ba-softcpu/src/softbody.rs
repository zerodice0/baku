use crate::contact::{Collider, ray_triangle};
use glam::Vec3;

#[derive(Clone, Copy)]
pub struct Settings {
    pub gravity: Vec3,
    pub mass: f32,
    pub speed: f32,
    pub damping: f32,
    pub goal: bool,
    pub goal_stiffness: f32,
    pub goal_damping: f32,
    pub edges: bool,
    pub quads: bool,
    pub pull: f32,
    pub push: f32,
    pub friction: f32,
    pub shear: f32,
    pub bending: f32,
    pub preload: f32,
    pub plastic: f32,
    pub self_collision: bool,
    pub edge_collision: bool,
    pub face_collision: bool,
    pub aero: f32,
    pub aero_angle: bool,
    pub ball_mode: i64,
    pub ball_size: f32,
    pub ball_stiffness: f32,
    pub ball_damping: f32,
    pub choke: f32,
    pub error: f32,
    pub fuzziness: f32,
    pub min_steps: u32,
    pub max_steps: u32,
    pub old_error: bool,
    pub preserve_velocity: bool,
}

#[derive(Clone, Copy)]
pub struct Vertex {
    pub mass: f32,
    pub spring: f32,
    pub goal: f32,
}

struct Spring { i: usize, j: usize, rest: f32, weight: f32 }

pub struct SoftBody {
    pub positions: Vec<Vec3>,
    pub velocities: Vec<Vec3>,
    vertices: Vec<Vertex>,
    springs: Vec<Spring>,
    edge_count: usize,
    external: Vec<(Vec3, bool)>,
    links: Vec<usize>,
    link_offsets: Vec<usize>,
    candidates: Vec<usize>,
    faces: Vec<[u32; 3]>,
    adjacency: Vec<usize>,
    offsets: Vec<usize>,
    ball: Vec<f32>,
    sweep: Vec<usize>,
    max_ball: f32,
    previous_targets: Vec<Vec3>,
    old_x: Vec<Vec3>,
    old_v: Vec<Vec3>,
    dv: Vec<Vec3>,
    dx: Vec<Vec3>,
    force: Vec<Vec3>,
    choke: Vec<f32>,
    face_choke: Vec<bool>,
    inside: Vec<bool>,
    pub settings: Settings,
}

impl SoftBody {
    pub fn new(positions: &[[f32;3]], rest: &[[f32;3]], edges: &[[u32;2]], corners: &[i32], offsets: &[i32],
        faces: Vec<[u32; 3]>, vertices: Vec<Vertex>, s: Settings) -> Self {
        let x: Vec<_> = positions.iter().copied().map(Vec3::from).collect();
        let n = x.len();
        let mut springs = Vec::with_capacity(edges.len());
        if s.edges {
            let mut add = |i: usize, j: usize, k: f32| {
                let rest = Vec3::from(rest[i]).distance(rest[j].into()) * s.preload;
                let w = (vertices[i].spring + vertices[j].spring) * 0.5;
                let w = w * w;
                springs.push(Spring { i, j, rest, weight: k * (w * w) });
            };
            for &[i,j] in edges { add(i as usize, j as usize, 1.); }
            if s.quads {
                for f in offsets.windows(2).filter(|f| f[1]-f[0] == 4) {
                    let q = &corners[f[0] as usize..f[1] as usize];
                    add(q[0] as usize, q[2] as usize, s.shear * s.shear);
                    add(q[1] as usize, q[3] as usize, s.shear * s.shear);
                }
            }
            if s.bending > 1.0e-7 {
                let mut neighbors = vec![Vec::new(); n];
                // Endpoints of each two-edge path get a spring, including multiple paths.
                for k in 0..springs.len() {
                    let spring = &springs[k];
                    neighbors[spring.i].push(spring.j);
                    neighbors[spring.j].push(spring.i);
                }
                for i in 0..n {
                    for &j in neighbors[i].iter().rev() {
                        for &k in neighbors[j].iter().rev() {
                            if k > i {
                                let len = Vec3::from(rest[i]).distance(rest[k].into()) * s.preload;
                                let w = (vertices[i].spring + vertices[k].spring) * 0.5;
                                springs.push(Spring { i, j: k, rest: len, weight: s.bending * (w*w) * (w*w) });
                            }
                        }
                    }
                }
            }
        }
        let mut ball = vec![0.; n];
        let mut adjacency = Vec::new();
        let mut offsets = vec![0; n+1];
        if s.self_collision && s.edges {
            let mut sums = vec![(0., f32::INFINITY, 0_f32, 0); n];
            for spring in springs[..edges.len()].iter().rev() {
                for i in [spring.i,spring.j] {
                    let (sum,min,max,count) = &mut sums[i];
                    *sum += spring.rest;
                    *min = min.min(spring.rest);
                    *max = max.max(spring.rest);
                    *count += 1;
                }
            }
            for (i,(sum,min,max,n)) in sums.into_iter().enumerate() {
                if n > 0 {
                    ball[i] = s.ball_size * match s.ball_mode { 0 => 1., 2 => min, 3 => max, 4 => (min+max)*0.5, _ => sum/n as f32 };
                }
            }
            let mut links: Vec<_> = springs.iter().flat_map(|s| [(s.i,s.j),(s.j,s.i)]).collect();
            links.sort_unstable();
            links.dedup();
            for (i,j) in links { offsets[i+1] += 1; adjacency.push(j); }
            for i in 0..n { offsets[i+1] += offsets[i]; }
        }
        let max_ball = ball.iter().copied().fold(0., f32::max);
        let mut link_offsets = vec![0; n+1];
        for spring in &springs {
            link_offsets[spring.i+1] += 1;
            link_offsets[spring.j+1] += 1;
        }
        for i in 0..n { link_offsets[i+1] += link_offsets[i]; }
        let mut next = link_offsets[..n].to_vec();
        let mut links = vec![0; link_offsets[n]];
        for (id, spring) in springs.iter().enumerate().rev() {
            for v in [spring.i, spring.j] {
                links[next[v]] = id;
                next[v] += 1;
            }
        }
        let external = if s.aero != 0. || s.edge_collision { vec![(Vec3::ZERO, false); edges.len()] } else { Vec::new() };
        Self { previous_targets: x.clone(), positions: x, velocities: vec![Vec3::ZERO; n], vertices, springs, adjacency, offsets,
            ball, sweep: (0..n).collect(), max_ball, old_x: vec![Vec3::ZERO; n], old_v: vec![Vec3::ZERO; n],
            dv: vec![Vec3::ZERO; n], dx: vec![Vec3::ZERO; n], force: vec![Vec3::ZERO; n], choke: vec![0.; n],
            edge_count: if s.edges { edges.len() } else { 0 }, external, links, link_offsets, candidates: Vec::new(),
            faces, face_choke: vec![false; n], inside: vec![false; n], settings: s }
    }

    pub fn step(&mut self, targets: &[[f32; 3]], has_fields: bool, fields: &mut impl FnMut(usize, Vec3, Vec3) -> (Vec3, Vec3), colliders: &[Collider<'_>]) {
        let s = self.settings;
        if s.speed <= 0. { return; }
        let mut done = 0.;
        let max = if s.min_steps > 0 { (s.min_steps as f32).recip() } else { 1. };
        let min = if s.max_steps > 0 { (s.max_steps as f32).recip() } else { 0.01 };
        let mut dt = max;
        for _ in 0..2000 {
            if done >= 1. || dt <= 0. { break; }
            let t = (200. * done) as i32 as f32 / 200.;
            let h = dt * s.speed;
            for (i, &target) in targets.iter().enumerate() {
                if self.vertices[i].goal >= 0.999 {
                    self.velocities[i] = Vec3::from(target) - self.previous_targets[i];
                }
            }
            self.old_x.copy_from_slice(&self.positions);
            self.old_v.copy_from_slice(&self.velocities);
            self.evaluate(targets, t, done, has_fields, fields, colliders);
            let predictor_contact=self.inside.iter().any(|&inside|inside);
            for i in 0..self.positions.len() {
                if self.vertices[i].goal >= 0.999 { continue; }
                let mass = (self.vertices[i].mass * s.mass).max(0.009999);
                self.dv[i] = self.force[i] * (h/mass);
                self.velocities[i] += self.dv[i];
                self.dx[i] = if s.preserve_velocity { self.old_v[i] } else { self.velocities[i] } * h;
                self.positions[i] += self.dx[i];
            }
            self.evaluate(targets, t, done, has_fields, fields, colliders);
            let mut err: f32 = 0.;
            let mut fuzzy = false;
            for i in 0..self.positions.len() {
                if self.vertices[i].goal >= 0.999 {
                    self.positions[i] = self.previous_targets[i].lerp(targets[i].into(), t);
                    continue;
                }
                let mass = (self.vertices[i].mass * s.mass).max(0.009999);
                let dv = self.force[i] * (h/mass);
                self.velocities[i] = self.old_v[i] + (self.dv[i] + dv)*0.5;
                let dx = if s.preserve_velocity { self.old_v[i] + self.dv[i] } else { self.velocities[i] }*h;
                self.positions[i] = self.old_x[i] + (self.dx[i] + dx)*0.5;
                err = err.max((dx-self.dx[i]).abs().max_element());
                if s.old_error { err = err.max((dv-self.dv[i]).abs().max_element()); }
                if self.face_choke[i] { self.velocities[i] = Vec3::ZERO; }
                if self.choke[i] > 0. { self.velocities[i] *= 1.-self.choke[i]; }
                fuzzy |= self.inside[i];
            }
            if fuzzy { err /= s.fuzziness; }
            if err > s.error {
                if dt > min {
                    dt = (dt*0.5).max(min);
                    self.positions.copy_from_slice(&self.old_x);
                    self.velocities.copy_from_slice(&self.old_v);
                } else { done += dt; }
            } else {
                done += dt;
                let next = if predictor_contact || fuzzy || err > s.error*0.5 { dt } else { dt*1.1 };
                dt = (1.-done).min(next.max(min).min(max));
            }
        }
        for (i,&target) in targets.iter().enumerate() {
            let target = Vec3::from(target);
            if self.vertices[i].goal >= 0.999 {
                self.positions[i] = target;
                self.velocities[i] = target - self.previous_targets[i];
            }
            self.previous_targets[i] = target;
        }
        if s.plastic != 0. {
            for spring in &mut self.springs {
                let len = self.positions[spring.i].distance(self.positions[spring.j]);
                if !(0.95..=1.05).contains(&(spring.rest/len)) {
                    spring.rest = ((100.-s.plastic)*spring.rest+s.plastic*len)/100.;
                }
            }
        }
    }

    fn evaluate(&mut self, targets: &[[f32;3]], goal_t: f32, collision_t: f32, has_fields: bool, fields: &mut impl FnMut(usize, Vec3, Vec3) -> (Vec3, Vec3), colliders: &[Collider<'_>]) {
        let s = self.settings;
        self.force.fill(Vec3::ZERO);
        self.choke.fill(0.);
        self.face_choke.fill(false);
        self.inside.fill(false);
        let p = &self.positions;
        let v = &self.velocities;
        if !self.external.is_empty() {
            for (index, spring) in self.springs[..self.edge_count].iter().enumerate() {
                let Spring {i, j, ..} = *spring;
                let dir = p[i]-p[j];
                let (mut extra, intersects) = if s.edge_collision && !colliders.is_empty() {
                    edge_contact(p[i], p[j], dir.length(), collision_t, colliders, &mut self.candidates)
                } else { (Vec3::ZERO, false) };
                if s.aero != 0. {
                    let velocity = v[i]+v[j];
                    let velocity = if has_fields {
                        let velocity = velocity*0.5;
                        let (_, wind) = fields(usize::MAX, (p[i]+p[j])*0.5, velocity);
                        velocity + wind*0.25
                    } else { velocity };
                    let (velocity, speed) = normalize(velocity);
                    let f = -0.0001 * speed * speed * s.aero;
                    let d = dir.length_squared();
                    let projection = if d != 0. { dir * (velocity.dot(dir)/d) } else { Vec3::ZERO };
                    let (projected, _) = normalize(velocity - projection);
                    let angle = if s.aero_angle { 1.-projected.dot(normalize(dir).0).abs() } else { 1. };
                    extra += projected * (f * angle);
                }
                self.external[index] = (extra, intersects);
            }
        }
        if self.max_ball > 0. {
            self.sweep.sort_unstable_by(|&i,&j| p[i].x.total_cmp(&p[j].x));
        }
        let pull = 1./(1.-s.pull)-1.;
        let push = 1./(1.-s.push)-1.;
        let media = s.damping*0.01;
        let drag = s.friction*0.01;
        for (i,&target) in targets.iter().enumerate() {
            let Vertex { mass,goal,.. } = self.vertices[i];
            let x = p[i];
            let v_i = v[i];
            let mass = mass*s.mass;
            let mut force = Vec3::ZERO;
            if self.max_ball > 0. {
                let r = self.ball[i]+self.max_ball;
                let start = self.sweep.partition_point(|&j| x.x-p[j].x > r);
                self.candidates.clear();
                self.candidates.extend(self.sweep[start..].iter()
                    .copied().take_while(|&j| p[j].x-x.x <= r)
                    .filter(|&j| (x-p[j]).abs().max_element() <= self.ball[i]+self.ball[j]
                        && self.adjacency[self.offsets[i]..self.offsets[i+1]].binary_search(&j).is_err()));
                self.candidates.sort_unstable();
                for &j in &self.candidates {
                    let r = self.ball[i]+self.ball[j];
                    let (dir, d) = normalize(x-p[j]);
                    if d == 0. || d >= r { continue; }
                    let f = s.ball_stiffness/d+s.ball_stiffness/(r*r)*d-2.*s.ball_stiffness/r;
                    let damp = ((v_i+v[j])*0.5-v_i)*mass;
                    force += dir*(f*(1.-s.ball_damping));
                    force += damp*s.ball_damping;
                }
            }
            if goal >= 0.999 { continue; }
            if s.goal {
                let goal_stiffness = 1./(1.-goal*s.goal_stiffness)-1.;
                let target = Vec3::from(target);
                force += (x-self.previous_targets[i].lerp(target,goal_t))*(-goal_stiffness);
                force -= (self.previous_targets[i]-target+v_i)*(s.goal_damping*0.01);
            }
            force += s.gravity*(0.001*mass);
            if has_fields {
                let (applied,wind) = fields(i,x,v_i);
                force += applied*(-0.01);
                force -= (v_i+wind*0.25/0.01)*media;
            } else {
                force -= v_i*media;
            }
            if !colliders.is_empty() {
                let (repulsion, friction, inside) = deflect(x, v_i, collision_t, colliders, &mut self.candidates);
                force += friction;
                force += repulsion;
                if inside {
                    self.choke[i] = s.choke*0.01;
                    self.inside[i] = true;
                }
            }
            for &index in &self.links[self.link_offsets[i]..self.link_offsets[i+1]] {
                let Spring {i: a,j: b,rest,weight} = self.springs[index];
                let j = if i == a { b } else { a };
                if let Some(&(external, intersects)) = self.external.get(index) {
                    force += external;
                    if intersects { self.choke[i] = s.choke*0.01; }
                }
                let (dir, len) = normalize(x-p[j]);
                let k = if rest < len { pull } else { push };
                let k = (if rest > 0. { k/rest } else { k })*weight;
                force += dir*((rest-len)*k);
                let (relative, speed) = normalize(v_i-v[j]);
                let kd = drag*(speed*dir.dot(relative));
                force += dir*(-kd);
            }
            self.force[i] = force;
        }
        if !colliders.is_empty() && !self.faces.is_empty() {
            let mut tune = 5.;
            for &face in &self.faces {
                let ids = face.map(|i| i as usize);
                let points = ids.map(|i| self.positions[i]);
                let (mut feedback, mut hit) = face_contact(points, collision_t, colliders, &mut self.candidates);
                if hit {
                    feedback *= tune;
                } else {
                    tune = 0.5;
                    (feedback, hit) = face_near_points(points, collision_t, colliders);
                }
                if hit {
                    for i in ids {
                        self.force[i] += feedback;
                        self.face_choke[i] = true;
                    }
                }
            }
        }
    }
}

fn interpolate(prev:Vec3,curr:Vec3,t:f32)->Vec3 {
    curr*t+prev*(1.-t)
}

fn triangle(body: &Collider<'_>, face: usize, t: f32) -> [Vec3; 3] {
    body.faces[face].map(|i| interpolate(body.previous[i as usize],body.current[i as usize],t))
}

fn normalize(v: Vec3) -> (Vec3, f32) {
    let len = v.length_squared();
    if len > 1.0e-35 {
        let len = len.sqrt();
        (v * len.recip(), len)
    } else { (Vec3::ZERO, 0.) }
}

fn triangle_normal([a,b,c]:[Vec3;3])->Vec3 {
    normalize((c-b).cross(a-b)).0
}

fn in_triangle_prism(p:Vec3,face:[Vec3;3])->bool {
    (0..3).all(|i| {
        let [v,l1,l2]=[face[i],face[(i+1)%3],face[(i+2)%3]];
        let line=l2-l1;
        let length_squared=line.length_squared();
        if length_squared==0. {return false;}
        let projection=l1+line*((v-l1).dot(line)/length_squared);
        let delta=projection-v;
        (0. ..=1.).contains(&(delta.dot(p-v)/delta.length_squared()))
    })
}

fn segment_hit(from: Vec3, to: Vec3, tri: [Vec3; 3]) -> bool {
    ray_triangle(from, to-from, tri).is_some_and(|time| time <= 1.)
}

fn candidates(body: &Collider<'_>, min: Vec3, max: Vec3, faces: &mut Vec<usize>) {
    let hull = Vec3::splat(body.margin.max(body.inner_margin));
    faces.clear();
    body.tree.overlap_box(min-hull, max+hull, |index| faces.push(index));
    faces.sort_unstable();
}

fn edge_contact(a: Vec3, b: Vec3, length: f32, time: f32, colliders: &[Collider<'_>], faces: &mut Vec<usize>) -> (Vec3, bool) {
    let (mut force, mut hit) = (Vec3::ZERO, false);
    for body in colliders {
        candidates(body, a.min(b), a.max(b), faces);
        for &face in faces.iter() {
            let tri = triangle(body, face, time);
            if segment_hit(a, b, tri) {
                let normal=triangle_normal(tri);
                let depth=-(a-tri[1]).dot(normal).min((b-tri[1]).dot(normal))/length;
                force += normal*depth;
                hit = true;
            }
        }
    }
    (force, hit)
}

fn face_contact(face: [Vec3; 3], time: f32, colliders: &[Collider<'_>], faces: &mut Vec<usize>) -> (Vec3, bool) {
    let [a,b,c] = face;
    let (mut force, mut hit) = (Vec3::ZERO, false);
    for body in colliders {
        candidates(body, a.min(b).min(c), a.max(b).max(c), faces);
        for &index in faces.iter() {
            let [p,q,r] = triangle(body, index, time);
            if segment_hit(p,q,face) || segment_hit(q,r,face) || segment_hit(r,p,face) {
                force += triangle_normal([p,q,r]);
                hit = true;
            }
        }
    }
    (force, hit)
}

fn face_near_points(face: [Vec3; 3], time: f32, colliders: &[Collider<'_>]) -> (Vec3, bool) {
    let [a,b,c] = face;
    let normal=triangle_normal(face);
    let (mut force, mut hit) = (Vec3::ZERO, false);
    if normal == Vec3::ZERO { return (force, hit); }
    for body in colliders {
        let hull=body.margin.max(body.inner_margin);
        if !body.tree.intersects_box(a.min(b).min(c),a.max(b).max(c),hull) {continue;}
        for (&prev, &curr) in body.previous.iter().zip(body.current).rev() {
            // The legacy face-side test receives coordinates relative to the second corner.
            let p=interpolate(prev,curr,time)-b;
            let distance=p.dot(normal).abs();
            if distance<body.margin && in_triangle_prism(p,face) {
                let df=(body.margin-distance)/body.margin;
                force+=normal*(0.01*(-100.*df).exp());
                hit = true;
            }
        }
    }
    (force, hit)
}

fn deflect(p: Vec3, v: Vec3, t: f32, colliders: &[Collider<'_>], faces: &mut Vec<usize>) -> (Vec3,Vec3,bool) {
    let mut outer = Vec3::ZERO;
    let mut inner = Vec3::ZERO;
    let mut outside = false;
    let mut intrusion = 0.;
    let mut damp = 0.;
    let mut velocity = Vec3::ZERO;
    let mut nv = 0;
    for body in colliders {
        let hull=body.margin.max(body.inner_margin);
        if !body.tree.intersects_box(p,p,hull) {continue;}
        velocity=Vec3::ZERO;
        candidates(body, p, p, faces);
        for &face in faces.iter() {
            let ids=body.faces[face].map(|i|i as usize);
            let tri=ids.map(|i|interpolate(body.previous[i],body.current[i],t));
            let n=triangle_normal(tri);
            let d=(p-tri[1]).dot(n);
            if d<=-body.inner_margin || d>=body.margin || !in_triangle_prism(p,tri) {continue;}
            let mut f=f64::from(-5.*d).exp() as f32;
            let threshold=body.margin*0.1;
            if d>threshold {
                let k=(threshold-body.margin).powi(2).recip();
                f=f*k*(d-body.margin)*(d-body.margin);
            }
            let mut face_damp=body.damping;
            if d>0. {
                outside=true;
                face_damp*=1.-d/body.margin;
                outer+=n*f;
            }else{inner+=n*f;}
            damp=face_damp;
            if face_damp>0. {
                let mut winner=0;
                for j in 1..3 {
                    if p.dot(tri[j]).abs()>p.dot(tri[winner]).abs() {winner=j;}
                }
                let i=ids[winner];
                velocity+=body.current[i]-body.previous[i];
                nv+=1;
            }
            intrusion+=d;
        }
    }
    if nv > 0 { velocity *= (nv as f32).recip(); }
    (if outside { outer } else { inner }, (v-velocity)*(-damp*50.), intrusion < 0.)
}
