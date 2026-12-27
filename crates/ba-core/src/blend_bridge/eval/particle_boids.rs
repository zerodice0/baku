use super::{
    Alive, Particle, Rng,
    collisions::Collider,
    coupling::{Damage, Snapshots, Target},
    fields::{Field, Sample},
    history, psys_frand, world,
};
use anyhow::{Context, Result};
use ba_blend::{Blend, Value};
use ba_blend::hair::{mat3_to_quat_legacy, mul_qt_v3};
use glam::{Quat, Vec3};

#[path = "particle_boid_surface.rs"]
mod surfaces;
use surfaces::{AIR, CLIMB, FALL, LAND, Surface};

struct Rule<'a> {
    spec: Value<'a>,
    kind: i64,
    flag: i64,
    object: Option<RuleTarget>,
}

#[derive(Clone, Copy)]
struct RuleTarget {
    id: u64,
    previous: Vec3,
    current: Vec3,
    moving: bool,
}
pub(super) struct Flock<'a> {
    settings: Value<'a>,
    state: Value<'a>,
    rules: Vec<Rule<'a>>,
    factions: Vec<(i64, Target<'a>)>,
    damping: f32,
    neighbors: Neighbors,
}

#[derive(Default)]
struct Neighbors(Vec<usize>);

impl Neighbors {
    fn rebuild(&mut self, rows: &[Particle]) {
        self.0.clear();
        self.0.extend(rows.iter().enumerate().filter_map(|(i, p)| (p.alive == Alive::Alive).then_some(i)));
        fn partition(ids: &mut [usize], rows: &[Particle], axis: usize) {
            if ids.len() < 2 { return; }
            let (lo, _, hi) = ids.select_nth_unstable_by(ids.len()/2, |&a, &b| {
                rows[a].position[axis].total_cmp(&rows[b].position[axis]).then(a.cmp(&b))
            });
            partition(lo, rows, (axis+1)%3);
            partition(hi, rows, (axis+1)%3);
        }
        partition(&mut self.0, rows, 0);
    }

    fn nearest<const N: usize>(&self, rows: &[Particle], position: Vec3, direction: Vec3, radius: f32)
        -> [(f32, usize); N]
    {
        fn search<const N: usize>(
            ids: &[usize], rows: &[Particle], axis: usize, position: Vec3, direction: Vec3,
            radius2: f32, best: &mut [(f32, usize); N],
        ) {
            let Some((&i, right)) = ids[ids.len()/2..].split_first() else { return; };
            let left = &ids[..ids.len()/2];
            let offset = rows[i].position-position;
            let d = offset.length_squared() * if offset.dot(direction) < 0. { 10. } else { 1. };
            if d <= radius2 {
                let value = (d, i);
                let at = best.partition_point(|row| *row <= value);
                if at < N {
                    best.copy_within(at..N-1, at+1);
                    best[at] = value;
                }
            }
            let split = offset[axis];
            let (near, far) = if split > 0. { (left,right) } else { (right,left) };
            let axis = (axis+1)%3;
            search(near, rows, axis, position, direction, radius2, best);
            if split*split <= best[N-1].0.min(radius2) {
                search(far, rows, axis, position, direction, radius2, best);
            }
        }
        let mut best = [(f32::INFINITY, usize::MAX); N];
        search(&self.0, rows, 0, position, direction, radius*radius, &mut best);
        best
    }

    fn within(&self, rows: &[Particle], center: Vec3, radius: f32, mut visit: impl FnMut(usize)) {
        fn search(
            ids: &[usize], rows: &[Particle], axis: usize, center: Vec3,
            radius2: f32, visit: &mut impl FnMut(usize),
        ) {
            let Some((&i, right)) = ids[ids.len()/2..].split_first() else { return; };
            let left = &ids[..ids.len()/2];
            let offset = rows[i].position-center;
            if offset.length_squared() <= radius2 { visit(i); }
            let split = offset[axis];
            let axis = (axis+1)%3;
            if split >= 0. || split*split <= radius2 {
                search(left, rows, axis, center, radius2, visit);
            }
            if split <= 0. || split*split <= radius2 {
                search(right, rows, axis, center, radius2, visit);
            }
        }
        search(&self.0, rows, 0, center, radius*radius, &mut visit);
    }
}

fn follow_leader(
    rule: &Rule<'_>, index: usize, position: Vec3, boids: &[Particle],
    personal: f32, max_speed: f32, timestep: f32,
) -> Option<(Vec3, f32)> {
    let size = rule.spec.int("queue_size").max(1) as usize;
    let size = if size <= 1 { boids.len() } else { size };
    let line = rule.spec.int("options") & 1 != 0;
    let radius_squared = personal*personal;
    let blocked = |at: Vec3, velocity: Vec3, max_time: f32| {
        let delta = position-at;
        let speed_squared = velocity.length_squared();
        if speed_squared < 0.01 {
            (delta.length_squared() < radius_squared).then_some((0.,delta))
        } else {
            let t = delta.dot(velocity)/speed_squared;
            let normal = delta-velocity*t;
            if t > 0. && t < max_time && normal.length_squared() < radius_squared { Some((t,normal)) } else { None }
        }
    };
    let (at,velocity) = if let Some(target) = rule.object {
        let velocity = (target.current-target.previous)/timestep;
        if let Some((t,normal)) = blocked(target.previous,velocity,3.) {
            return Some((normal,max_speed*((3.-t)/3.)));
        }
        if line && index != 0 {
            let leader = boids[index-1];
            (leader.position,leader.velocity)
        } else { (target.previous,velocity) }
    } else {
        if index%size == 0 { return None; }
        let mut stop = None;
        for leader in boids.iter().step_by(size) {
            let max_time = stop.map_or(3., |(t,_)| t);
            if let Some((t,_)) = blocked(leader.position,leader.velocity,max_time) {
                let delta = position-leader.position;
                if t == 0. { return Some((delta,max_speed)); }
                stop = Some((t,delta));
            }
        }
        if let Some((t,delta)) = stop { return Some((delta,max_speed*((3.-t)/3.))); }
        let leader = boids[if line { index-1 } else { index-index%size }];
        (leader.position,leader.velocity)
    };
    let steer = at - velocity*rule.spec.float("distance") - position;
    Some((steer,steer.length()))
}

impl<'a> Flock<'a> {
    pub(super) fn new(
        file: &'a Blend<'a>,
        system: Value<'a>,
        owner: u64,
        part: Value<'a>,
        _notices: &mut Vec<String>,
    ) -> Result<Self> {
        let settings = part.follow("boids").context("missing boid settings")?;
        let state = settings
            .list("states")
            .next()
            .context("missing boid state")?;
        let mut rules = Vec::new();
        let factions = system
            .list("targets")
            .filter_map(|link| {
                let target = Target::resolve(file, owner, link)?;
                (target.system.old() != system.old() && target.part.int("phystype") == 3)
                    .then_some((link.int("mode"), target))
            })
            .collect();
        for spec in state.list("rules") {
            let base = spec.field("rule").unwrap_or(spec);
            let kind = base.int("type");
            let object = spec.follow("ob").map(|o| {
                let id = o.old();
                let current = world(file, id).w_axis.truncate();
                let moving = file.object(id).is_some_and(|ob| history::moving(file, &ob));
                RuleTarget { id, previous: current, current, moving }
            });
            rules.push(Rule {
                spec,
                kind,
                flag: base.int("flag"),
                object,
            });
        }
        Ok(Self {
            settings,
            state,
            rules,
            factions,
            damping: part.float("dampfac"),
            neighbors: Neighbors::default(),
        })
    }

    pub(super) fn index_neighbors(&mut self, rows: &[Particle]) {
        if self.rules.iter().any(|rule| matches!(rule.kind, 3..=5 | 8)) {
            self.neighbors.rebuild(rows);
        }
    }

    pub(super) fn landing_collision(&self, p: &Particle) -> Option<bool> {
        (self.settings.int("options") & 2 != 0).then_some(p.boid_mode == LAND)
    }

    pub(super) fn animated_targets(&self) -> bool {
        self.rules.iter().any(|rule| rule.object.is_some_and(|object| object.moving))
    }

    pub(super) fn update_targets(&mut self, file: &Blend<'_>, before: &history::Frame, after: &history::Frame) {
        for rule in &mut self.rules {
            if let Some(target) = &mut rule.object && target.moving {
                target.previous = before.world(file, target.id).w_axis.truncate();
                target.current = after.world(file, target.id).w_axis.truncate();
            }
        }
    }

    pub(super) fn targets(&self) -> impl Iterator<Item = Target<'a>> + '_ {
        self.factions.iter().map(|&(_, target)| target)
    }

    fn fight(
        &self,
        rule: Value<'_>,
        p: Particle,
        own: &[Particle],
        peers: Option<&Snapshots<'_>>,
        damage: &mut Vec<Damage>,
        rng: &mut Rng,
        max_speed: f32,
        timestep: f32,
    ) -> Option<(Vec3, f32)> {
        let peers = peers?;
        let limit = rule.float("distance");
        let distance2 = |o: &Particle| o.position.distance_squared(p.position);
        let active = |o: &Particle| o.alive == Alive::Alive && distance2(o) <= limit*limit;
        let mut strength = 0.;
        self.neighbors.within(own, p.position, limit, |i| strength += own[i].boid_health);
        let (mut friend, mut enemy) = (strength * self.settings.float("strength"), 0.);
        let mut closest = None;
        for &(mode, target) in &self.factions {
            let id = target.system.old();
            let Some(rows) = peers.get(&id) else {
                continue;
            };
            let mut health = 0.;
            for (i, other) in rows.rows.iter().enumerate().filter(|(_, o)| active(o)) {
                health += other.boid_health;
                if mode == 2 {
                    let d = distance2(other);
                    if closest.as_ref().is_none_or(|&(best, _, _, _)| d < best) {
                        closest = Some((d, id, i, other));
                    }
                }
            }
            let strength = target
                .part
                .follow("boids")
                .map_or(0., |b| b.float("strength"))
                * health;
            if mode == 1 {
                friend += strength;
            } else if mode == 2 {
                enemy += strength;
            }
        }
        let (distance, id, index, other) = closest.filter(|_| enemy > 0.)?;
        let mut direction = other.position - p.position;
        let mut speed = max_speed;
        let distance = distance.sqrt();
        if distance <= self.settings.float("range") + p.size + other.size {
            let chance = rng.get_float();
            speed = 0.;
            if p.angular.dot(direction.normalize_or_zero()) > 0.5 {
                let accuracy = self.settings.float("accuracy");
                damage.push(Damage {
                    id,
                    index,
                    amount: self.settings.float("strength")
                        * timestep
                        * ((1. - accuracy) * chance + accuracy),
                });
            }
        }
        if p.boid_health / self.settings.float("health") * self.settings.float("aggression")
            < enemy / friend
        {
            if distance < limit * rule.float("flee_distance") {
                direction = -direction;
                speed = max_speed;
            } else {
                speed = 0.;
            }
        }
        Some((direction, speed))
    }

    pub(super) fn step(
        &self,
        i: usize,
        p: &mut Particle,
        previous: &[Particle],
        earlier: &[Particle],
        dt: f32,
        frame: f32,
        seed: i64,
        force: Vec3,
        fields: &[Field<'_>],
        sample: &Sample,
        mass: f32,
        gravity: f32,
        gravity_direction: Vec3,
        rng: &mut Rng,
        colliders: &[Collider<'_>],
        peers: Option<&Snapshots<'_>>,
        damage: &mut Vec<Damage>,
        timestep: f32,
        frame_time: f32,
    ) {
        let mut previous_p = previous[i];
        if p.boid_health <= 0. {
            p.alive = Alive::Dying;
            p.death = frame_time;
            return;
        }
        let previous_dir = previous_p.angular;
        let mut direction = previous_dir;
        let on_land = matches!(p.boid_mode, LAND | CLIMB);
        let full_health = self.settings.float("health");
        let health = p.boid_health / full_health;
        let stat = |ground, air| self.settings.float(if on_land { ground } else { air });
        let max_speed = stat("land_max_speed", "air_max_speed") * p.boid_health / full_health;
        let max_acc = stat("land_max_acc", "air_max_acc") * max_speed;
        let max_turn = stat("land_max_ave", "air_max_ave") * std::f32::consts::PI * p.boid_health / full_health;
        let personal = stat("land_personal_space", "air_personal_space") * p.size * 2.;
        let mut goal: Option<(f32, Surface)> = None;
        let old_speed = previous_p.velocity.length();
        let mut want = Vec3::ZERO;
        let mut speed = 0.;
        let mut accepted = 0usize;
        let ruleset = self.state.int("ruleset_type");
        let random = if ruleset == 1 && !self.rules.is_empty() {
            let r = (psys_frand(seed, (seed as u32).wrapping_add(i as u32)) * 1000.) as u32;
            Some(
                (psys_frand(seed, (frame as u32).wrapping_add(r)) * 1000.) as usize
                    % self.rules.len(),
            )
        } else {
            None
        };
        let mut wanted_sum = Vec3::ZERO;
        let mut speed_sum = 0.;
        for (j, rule) in self.rules.iter().enumerate() {
            let rule_mask = if on_land {
                8
            } else if p.boid_mode == AIR {
                4
            } else {
                0
            };
            if rule.flag & rule_mask == 0 || random.is_some_and(|r| r != j) {
                continue;
            }
            let other_flocks = || self.factions.iter().filter_map(|&(_, target)| {
                peers.and_then(|rows| rows.get(&target.system.old())).map(|snapshot| snapshot.rows.as_slice())
            });
            let out = match rule.kind {
                1 | 2 => {
                    let sign = if rule.kind == 1 { -1. } else { 1. };
                    let (at, priority, field) = if let Some(target) = rule.object {
                        let old = target.id;
                        fields
                            .iter()
                            .filter(|_| rule.kind != 1 || old != p.boid_ground)
                            .find_map(|f| {
                                f.signal(sample, Some(old), sign)
                                    .map(|(co, w)| (co, w, Some(f)))
                            })
                            .unwrap_or((target.current, 1., None))
                    } else {
                        fields
                            .iter()
                            .filter(|f| rule.kind != 1 || f.object() != p.boid_ground)
                            .filter_map(|f| {
                                f.signal(sample, None, sign).map(|(co, w)| (co, w, Some(f)))
                            })
                            .filter(|&(_, w, _)| w > 0.)
                            .max_by(|(a, x, _), (b, y, _)| {
                                x.total_cmp(y).then_with(|| {
                                    p.position
                                        .distance_squared(*b)
                                        .total_cmp(&p.position.distance_squared(*a))
                                })
                            })
                            .unwrap_or((p.position, 0., None))
                    };
                    let threshold = if rule.kind == 2 {
                        rule.spec.float("fear_factor")
                    } else {
                        0.
                    };
                    (priority > threshold).then(|| {
                        let mut d = p.position - at;
                        if rule.spec.int("options") & 1 != 0 && max_speed > 0. && timestep > 0. {
                            let motion = field.map_or(Vec3::ZERO, Field::surface_motion);
                            d -= motion*(d.length()/(max_speed*timestep));
                        }
                        let surface = field.and_then(|f| f.surface(p.position, None));
                        if rule.kind == 1
                            && self.settings.int("options") & 4 != 0
                            && let Some(surface) = surface
                            && goal.is_none_or(|(best, _)| priority > best)
                        {
                            goal = Some((priority, surface));
                        }
                        if rule.kind == 2 && p.boid_mode == CLIMB && priority > 2. * threshold {
                            d = -p.boid_down;
                        }
                        let smooth = self.settings.float("landing_smoothness");
                        let mut speed = max_speed * priority;
                        if rule.kind == 1 && smooth > 0. && old_speed > 0. {
                            let offset = if surface.is_some() {
                                p.size * self.settings.float("height")
                            } else {
                                0.
                            };
                            speed *= ((d.length() - offset) / (2. * old_speed))
                                .clamp(0., 1.)
                                .powf(smooth);
                        }
                        (d * sign, speed)
                    })
                }
                3 => {
                    let options = rule.spec.int("options");
                    let ahead = rule.spec.float("look_ahead");
                    let radius = personal*0.5;
                    let deflector = if options & 2 != 0 && old_speed > 0. && ahead > 0. {
                        let end = previous_p.position + previous_p.velocity*ahead;
                        colliders.iter().filter_map(|collider| collider.ray_surface(previous_p.position,end,radius))
                            .filter(|&(_,_,_,id)| id != p.boid_ground)
                            .min_by(|a,b| a.0.total_cmp(&b.0))
                    } else { None };
                    if let Some((t,normal,_,_)) = deflector {
                        let dir = if normal.dot(previous_dir) < -0.99 {
                            Vec3::new(rng.get_float(),rng.get_float(),rng.get_float())
                        } else { normal };
                        let minimum = if on_land { 0. } else {
                            self.settings.float("air_min_speed")*self.settings.float("air_max_speed")
                        };
                        Some((dir*((1.-t)*radius),(t.sqrt()*old_speed).max(minimum)))
                    } else {
                        let radius = ahead*old_speed;
                        let mut best = None;
                        let mut approach = |other: &Particle| {
                            let dx = previous_p.position-other.position;
                            let bias = if dx.dot(previous_dir) > 0. { 10. } else { 1. };
                            let distance = dx.length_squared()*bias;
                            if distance > radius*radius { return; }
                            let dv = previous_p.velocity-other.velocity;
                            let speed2 = dv.length_squared();
                            if speed2 == 0. { return; }
                            let t = -dx.dot(dv)/speed2;
                            if t > 0. && t < 2. && best.is_none_or(|(time, _)| t < time) {
                                let sep = -(dx+dv*t);
                                if sep.length_squared() < personal*personal { best = Some((t, sep)); }
                            }
                        };
                        if options & 1 != 0 {
                            let [(_, first)] = self.neighbors.nearest::<1>(previous, previous_p.position, previous_dir, radius);
                            self.neighbors.within(previous, previous_p.position, radius, |k| {
                                if k != first { approach(&previous[k]); }
                            });
                        }
                        for other in other_flocks().flatten().filter(|o| o.alive == Alive::Alive) { approach(other); }
                        best.map(|(t,d)| {
                            let v = previous_p.velocity-d.normalize_or_zero()*old_speed*((2.-t)*0.5);
                            (v,v.length())
                        })
                    }
                }
                4 => {
                    let [_, (mut d,j)] = self.neighbors.nearest::<2>(
                        previous, previous_p.position, Vec3::ZERO, personal,
                    );
                    let mut steer = Vec3::ZERO;
                    let mut found = d > 0. && d <= personal*personal;
                    if found {
                        let at = earlier.get(j).unwrap_or(&previous[j]).position;
                        steer = (previous_p.position-at)*((personal-d.sqrt())/d.sqrt());
                    } else { d = f32::INFINITY; }
                    for rows in other_flocks() {
                        let mut first = (f32::INFINITY, Vec3::ZERO);
                        let mut second = f32::INFINITY;
                        for other in rows.iter().filter(|o| o.alive == Alive::Alive) {
                            let delta = previous_p.position-other.position;
                            let distance = delta.length_squared();
                            if distance > personal*personal { continue; }
                            if distance < first.0 {
                                second = first.0;
                                first = (distance, delta);
                            } else if distance < second {
                                second = distance;
                            }
                        }
                        if first.0 < d {
                            let denominator = if second.is_finite() { second.sqrt() } else { first.0.sqrt() };
                            if denominator > 0. {
                                steer += first.1*((personal-first.0.sqrt())/denominator);
                                d = first.0;
                                found = true;
                            }
                        }
                    }
                    found.then_some((steer,max_speed))
                }
                5 => {
                    let closest = self.neighbors.nearest::<11>(previous, p.position, previous_dir, f32::INFINITY);
                    let mut loc = Vec3::ZERO;
                    let mut vel = Vec3::ZERO;
                    let mut total = 0;
                    for &(_, k) in closest[1..].iter().take_while(|(d, _)| d.is_finite()) {
                        loc += previous[k].position;
                        vel += previous[k].velocity;
                        total += 1;
                    }
                    if total == 0 {
                        None
                    } else {
                        let inv = 1. / total as f32;
                        let v = vel * inv - previous_p.velocity + loc * inv - previous_p.position;
                        Some((v, (want + v).length()))
                    }
                }
                6 => follow_leader(rule, i, previous_p.position, previous, personal, max_speed, timestep),
                7 => {
                    let wander = rule.spec.float("wander");
                    let mut random = || Vec3::new(rng.get_float(), rng.get_float(), rng.get_float()) * 2. - Vec3::ONE;
                    let mut d = if wander > 0. {
                        p.boid_wander = normalize(p.boid_wander + random()*wander);
                        let q = previous_p.rotation;
                        let offset = mul_qt_v3([q.w,q.x,q.y,q.z], p.boid_wander.to_array());
                        previous_dir * 1.1 + Vec3::from(offset)
                    } else if previous_dir.truncate() == glam::Vec2::ZERO {
                        -random()
                    } else {
                        previous_dir
                    };
                    let level = rule.spec.float("level");
                    if level > 0. {
                        d -= surfaces::project(d,gravity_direction)*level;
                    }
                    Some((d, max_speed * rule.spec.float("speed")))
                }
                8 => self.fight(
                    rule.spec, previous_p, previous, peers, damage, rng, max_speed, timestep,
                ),
                _ => None,
            };
            if let Some((desired, desired_speed)) = out {
                if matches!(rule.kind, 4 | 5) {
                    want += desired;
                } else {
                    want = desired;
                }
                speed = desired_speed;
                if ruleset == 2 {
                    wanted_sum += want;
                    speed_sum += speed;
                    accepted += 1;
                    want = Vec3::ZERO;
                    speed = 0.;
                } else if ruleset == 1
                    || want.distance(previous_p.velocity)
                        > self.state.float("rule_fuzziness") * old_speed
                {
                    break;
                }
            }
        }
        if accepted > 0 {
            want = wanted_sum / accepted as f32;
            speed = speed_sum / accepted as f32;
        }
        surfaces::jump(
            p,
            &mut previous_p,
            want,
            self.settings,
            self.state.float("rule_fuzziness"),
            health,
            gravity,
        );
        if p.alive == Alive::Dying { return; }
        let (falling, enforce_minimum) = surfaces::prepare(
            p,
            previous_p,
            &mut want,
            &mut speed,
            self.settings,
            mass,
            gravity,
            colliders,
        );
        let mut next_direction = previous_dir;
        let mut target = normalize(want);
        if target != Vec3::ZERO {
            let facing = normalize(previous_dir.truncate().extend(0.));
            if facing.dot(normalize(target.truncate().extend(0.))) < -0.99 {
                target = normalize(Vec3::new(
                    2. * (0.5 - rng.get_float()),
                    2. * (0.5 - rng.get_float()),
                    2. * (0.5 - rng.get_float()),
                ));
            }
            let angle=previous_dir.dot(target).clamp(-1.,1.).acos().min(max_turn);
            let axis=normalize(previous_dir.cross(target));
            next_direction=rotate_heading(previous_dir,axis,angle);
            direction=rotate_heading(previous_dir,axis,angle*dt);
        }
        let new_speed = if speed < old_speed { speed.max(old_speed - max_acc) }
            else { speed.min(old_speed + max_acc) };
        let mut vel = next_direction * new_speed;
        if enforce_minimum {
            let min_speed=if on_land {0.}else{
                self.settings.float("air_min_speed")*self.settings.float("air_max_speed")
            };
            let xy2=(vel.x*vel.x+vel.y*vel.y).max(min_speed*min_speed);
            let xy=normalize(vel.truncate().extend(0.)).truncate()*xy2.sqrt();
            let z=(new_speed*new_speed-xy2).max(0.).sqrt();
            vel=xy.extend(if vel.z<0. {-z}else{z});
        }
        let speed=vel.length();
        vel=normalize(vel)*speed.min(max_speed);
        let force = if matches!(p.boid_mode, LAND | CLIMB) {
            force.normalize_or_zero()
                * (force.length() - self.settings.float("land_stick_force")).max(0.)
        } else {
            force
        };
        let steered_force = if falling {
            Vec3::Z * gravity + force
        } else {
            vel - previous_p.velocity + force
        };
        p.boid_acceleration = (p.boid_acceleration + steered_force * dt) * (1. + dt).recip();
        let accel = steered_force * mass.recip();
        p.position = previous_p.position + (accel * (dt * dt * 0.5) + previous_p.velocity * dt);
        p.velocity = previous_p.velocity + accel * dt;
        surfaces::finish(
            p,
            goal.map(|(_, s)| s),
            want,
            self.settings,
            colliders,
            fields,
            if gravity < 0. { -Vec3::Z } else { Vec3::ZERO },
            dt,
        );
        if p.boid_mode != FALL && p.velocity.length() > 0.1 * p.size {
            let mut forward = p.velocity;
            forward.z *= self.settings.float("pitch");
            direction = normalize(forward);
        }
        p.angular = direction;
        if matches!(p.boid_mode, LAND | CLIMB) {
            p.velocity *= 1. - 0.2 * self.damping;
        }
        let down = p.boid_down;
        let (forward, up) = if p.boid_mode == AIR {
            (direction, -normalize(down - surfaces::project(down, direction)))
        } else {
            (normalize(direction - surfaces::project(direction, down)), -down)
        };
        let [w,x,y,z] = mat3_to_quat_legacy([
            forward.to_array(), up.cross(forward).to_array(), up.to_array(),
        ]);
        p.rotation = Quat::from_xyzw(x,y,z,w);
    }
}

fn normalize(v: Vec3) -> Vec3 {
    let d = v.x*v.x+v.y*v.y+v.z*v.z;
    if d > 1.0e-35 { v*d.sqrt().recip() } else { Vec3::ZERO }
}

fn rotate_heading(heading:Vec3,axis:Vec3,angle:f32)->Vec3 {
    if axis==Vec3::ZERO {return normalize(heading);}
    let (sin,w)=(0.5*angle).sin_cos();
    let [x,y,z]=(axis*sin).to_array();
    normalize(Vec3::from(mul_qt_v3([w,x,y,z], heading.to_array())))
}
