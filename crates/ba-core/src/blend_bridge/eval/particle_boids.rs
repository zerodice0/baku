use super::{
    Alive, Particle, Rng,
    collisions::Collider,
    coupling::{Damage, Snapshots, Target},
    fields::{Field, Sample},
    psys_frand, psys_frand_vec, world,
};
use anyhow::{Context, Result};
use ba_blend::{Blend, Value};
use glam::{Mat3, Quat, Vec3};

#[path = "particle_boid_surface.rs"]
mod surfaces;
use surfaces::{AIR, CLIMB, FALL, LAND, Surface};

struct Rule<'a> {
    spec: Value<'a>,
    kind: i64,
    flag: i64,
    object: Option<(u64, Vec3)>,
}
pub(super) struct Flock<'a> {
    settings: Value<'a>,
    state: Value<'a>,
    rules: Vec<Rule<'a>>,
    factions: Vec<(i64, Target<'a>)>,
    damping: f32,
}

impl<'a> Flock<'a> {
    pub(super) fn new(
        file: &'a Blend<'a>,
        system: Value<'a>,
        owner: u64,
        part: Value<'a>,
        notices: &mut Vec<String>,
    ) -> Result<Self> {
        let settings = part.follow("boids").context("missing boid settings")?;
        let state = settings
            .list("states")
            .next()
            .context("missing boid state")?;
        let mut rules = Vec::new();
        let factions = system
            .list("targets")
            .take(256)
            .filter_map(|link| {
                let target = Target::resolve(file, owner, link)?;
                (target.system.old() != system.old() && target.part.int("phystype") == 3)
                    .then_some((link.int("mode"), target))
            })
            .collect();
        for spec in state.list("rules").take(256) {
            let base = spec.field("rule").unwrap_or(spec);
            let kind = base.int("type");
            let object = spec
                .follow("ob")
                .map(|o| (o.old(), world(file, o.old()).w_axis.truncate()));
            if kind == 3 && spec.int("options") & 2 != 0 {
                notices.push("boid avoidance does not anticipate deflector surfaces".into());
            }
            if matches!(kind, 1 | 2) && spec.int("options") & 1 != 0 {
                notices.push(
                    "boid goal and avoidance prediction does not extrapolate target motion".into(),
                );
            }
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
        })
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
        let distance = |o: &Particle| o.position.distance(p.position);
        let active = |o: &Particle| o.alive == Alive::Alive && distance(o) <= limit;
        let (mut friend, mut enemy) = (
            own.iter()
                .filter(|o| active(o))
                .map(|o| o.boid_health)
                .sum::<f32>()
                * self.settings.float("strength"),
            0.,
        );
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
                    let d = distance(other);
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
        let health = p.boid_health / self.settings.float("health").max(f32::EPSILON);
        let stat = |ground, air| self.settings.float(if on_land { ground } else { air });
        let max_speed = stat("land_max_speed", "air_max_speed") * health;
        let max_acc = stat("land_max_acc", "air_max_acc") * max_speed;
        let max_turn = stat("land_max_ave", "air_max_ave") * std::f32::consts::PI * health;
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
            let neighbors = || {
                previous
                    .iter()
                    .enumerate()
                    .filter(|(j, o)| *j != i && o.alive == Alive::Alive)
            };
            let out = match rule.kind {
                1 | 2 => {
                    let sign = if rule.kind == 1 { -1. } else { 1. };
                    let (at, priority, field) = if let Some((old, at)) = rule.object {
                        fields
                            .iter()
                            .filter(|_| rule.kind != 1 || old != p.boid_ground)
                            .find_map(|f| {
                                f.signal(sample, Some(old), sign)
                                    .map(|(co, w)| (co, w, Some(f)))
                            })
                            .unwrap_or((at, 1., None))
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
                3 if rule.spec.int("options") & 1 != 0 => neighbors()
                    .filter_map(|(_, o)| {
                        let dx = previous_p.position - o.position;
                        let dv = previous_p.velocity - o.velocity;
                        let t = -dx.dot(dv) / dv.length_squared();
                        let sep = -(dx + dv * t);
                        if t > 0. && t < rule.spec.float("look_ahead") && sep.length() < personal {
                            Some((t, sep))
                        } else {
                            None
                        }
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(t, d)| {
                        let v = previous_p.velocity
                            - d.normalize_or_zero() * old_speed * ((2. - t) * 0.5);
                        (v, v.length())
                    }),
                4 => {
                    let mut first = (f32::INFINITY, 0);
                    let mut second = first;
                    for (j, other) in previous
                        .iter()
                        .enumerate()
                        .filter(|(_, o)| o.alive == Alive::Alive)
                    {
                        let d = previous_p.position.distance_squared(other.position);
                        if d < first.0 {
                            second = first;
                            first = (d, j);
                        } else if d < second.0 {
                            second = (d, j);
                        }
                    }
                    let (d, j) = second;
                    if d > 0. && d <= personal * personal {
                        let at = earlier.get(j).unwrap_or(&previous[j]).position;
                        let d = d.sqrt();
                        Some(((previous_p.position - at) * ((personal - d) / d), max_speed))
                    } else {
                        None
                    }
                }
                5 => {
                    let mut closest = [(f32::INFINITY, 0usize); 11];
                    // A newly born boid is not in the previous-step tree. Blender
                    // still skips the first hit, because normally it is the boid itself.
                    for (k, o) in previous
                        .iter()
                        .enumerate()
                        .filter(|(_, o)| o.alive == Alive::Alive)
                    {
                        let d = o.position - p.position;
                        let dist =
                            d.length_squared() * if d.dot(previous_dir) < 0. { 10. } else { 1. };
                        if dist < closest[10].0 {
                            let at = closest.partition_point(|(value, _)| *value <= dist);
                            closest.copy_within(at..10, at + 1);
                            closest[at] = (dist, k);
                        }
                    }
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
                6 => rule
                    .object
                    .map(|(_, co)| co)
                    .or_else(|| {
                        let n = rule.spec.int("queue_size").max(1) as usize;
                        let cluster = if n <= 1 { 0 } else { i / n * n };
                        (i > cluster).then(|| {
                            previous[if rule.spec.int("options") & 1 != 0 {
                                i - 1
                            } else {
                                cluster
                            }]
                            .position
                        })
                    })
                    .map(|at| {
                        let d = at - p.position;
                        let amount =
                            (d.length() - rule.spec.float("distance")).clamp(0., max_speed);
                        (d, amount)
                    }),
                7 => {
                    let mut d = previous_dir;
                    let random =
                        Vec3::from(psys_frand_vec(seed, (frame as u32).wrapping_add(i as u32)))
                            * 2.
                            - Vec3::ONE;
                    d += random * rule.spec.float("wander");
                    d.z *= 1. - rule.spec.float("level");
                    Some((d, max_speed * rule.spec.float("speed")))
                }
                8 => self.fight(
                    rule.spec, previous_p, previous, peers, damage, rng, max_speed, timestep,
                ),
                _ => None,
            };
            if let Some((desired, desired_speed)) = out {
                want += desired;
                speed = desired_speed;
                if ruleset == 2 {
                    wanted_sum += want;
                    speed_sum += speed;
                    accepted += 1;
                    want = Vec3::ZERO;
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
        let mut target = want.normalize_or_zero();
        if target != Vec3::ZERO {
            let facing = previous_dir.truncate().normalize_or_zero();
            if facing.dot(target.truncate().normalize_or_zero()) < -0.99 {
                target = Vec3::new(
                    0.5 - rng.get_float(),
                    0.5 - rng.get_float(),
                    0.5 - rng.get_float(),
                )
                .normalize_or_zero();
            }
            let angle = previous_dir.dot(target).clamp(-1., 1.).acos().min(max_turn);
            if let Some(axis) = previous_dir.cross(target).try_normalize() {
                next_direction =
                    (Quat::from_axis_angle(axis, angle) * previous_dir).normalize_or_zero();
                direction =
                    (Quat::from_axis_angle(axis, angle * dt) * previous_dir).normalize_or_zero();
            }
        }
        let new_speed = speed.clamp((old_speed - max_acc).max(0.), old_speed + max_acc);
        let mut vel = next_direction * new_speed;
        if enforce_minimum && !on_land {
            let min_speed =
                self.settings.float("air_min_speed") * self.settings.float("air_max_speed");
            let xy2 = vel.truncate().length_squared().max(min_speed * min_speed);
            let xy = vel.truncate().normalize_or_zero() * xy2.sqrt();
            vel = xy.extend((new_speed * new_speed - xy2).max(0.).sqrt().copysign(vel.z));
        }
        vel = vel.clamp_length_max(max_speed);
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
        p.boid_acceleration = (p.boid_acceleration + steered_force * dt) / (1. + dt);
        let accel = steered_force / mass;
        p.position = previous_p.position + previous_p.velocity * dt + accel * (dt * dt * 0.5);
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
            self.damping,
        );
        if p.boid_mode != FALL && p.velocity.length() > 0.1 * p.size {
            let mut forward = p.velocity;
            forward.z *= self.settings.float("pitch");
            direction = forward.normalize_or_zero();
        }
        p.angular = direction;
        let down = p.boid_down;
        let (forward, up) = if p.boid_mode == AIR {
            (
                direction,
                (direction * down.dot(direction) - down).normalize_or_zero(),
            )
        } else {
            (
                (direction - down * direction.dot(down)).normalize_or_zero(),
                -down,
            )
        };
        if up != Vec3::ZERO && forward != Vec3::ZERO {
            p.rotation =
                Quat::from_mat3(&Mat3::from_cols(forward, up.cross(forward), up)).normalize();
        }
    }
}
