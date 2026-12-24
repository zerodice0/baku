//! Boid state transitions and projection onto deflectors and goal surfaces.
use super::super::{Particle, collisions::Collider, fields::Field};
use ba_blend::Value;
use glam::Vec3;

pub(super) const AIR: i16 = 0;
pub(super) const LAND: i16 = 1;
pub(super) const CLIMB: i16 = 2;
pub(super) const FALL: i16 = 3;
const LIFTOFF: i16 = 4;

pub(super) type Surface = (u64, Vec3, Vec3);

pub(super) fn ground(p: Vec3, colliders: &[Collider<'_>]) -> Surface {
    let z = Vec3::Z * 2000.;
    let ray = |a: Vec3, b: Vec3| {
        colliders
            .iter()
            .filter_map(|c| c.ray_surface(a, b, 0.))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(t, n, _, id)| (id, a.lerp(b, t), n))
    };
    ray(p, p - z)
        .or_else(|| ray(p + z, p - z * 2.))
        .unwrap_or((0, p.with_z(0.), Vec3::Z))
}

pub(super) fn jump(
    p: &mut Particle,
    before: &mut Particle,
    want: Vec3,
    b: Value<'_>,
    fuzzy: f32,
    health: f32,
    g: f32,
) {
    if p.boid_mode != LAND || want.z <= 0. {
        return;
    }
    let heading = before.angular.truncate().normalize_or_zero();
    let target = want.truncate().normalize_or_zero();
    let facing = heading.dot(target) > 0.95 / (1. + fuzzy);
    if b.int("options") & 1 != 0 {
        if facing {
            p.boid_mode = LIFTOFF;
        }
    } else {
        let jump = b.float("land_jump_speed") * health;
        let speed = before.velocity.truncate().length();
        if jump > 0. && (facing || speed <= fuzzy) {
            let vz = (-2. * g * want.z).max(0.).sqrt();
            let vx = want.truncate().length() * (-0.5 * g / want.z).max(0.).sqrt();
            let len = (vx - speed).hypot(vz);
            if len < jump * (1. + fuzzy) {
                let v = heading.extend(vz) * vx;
                before.velocity =
                    v.normalize_or_zero() * len.min(jump) + before.velocity.with_z(0.);
                p.boid_mode = FALL;
            }
        }
    }
}

pub(super) fn prepare(
    p: &mut Particle,
    before: Particle,
    want: &mut Vec3,
    speed: &mut f32,
    b: Value<'_>,
    mass: f32,
    gravity: f32,
    colliders: &[Collider<'_>],
) -> (bool, bool) {
    if b.int("options") & 1 == 0 && !matches!(p.boid_mode, LAND | CLIMB) && gravity != 0. {
        p.boid_mode = FALL;
    }
    if p.boid_mode == FALL {
        return (true, false);
    }
    let mut enforce_minimum = true;
    if p.boid_mode == LIFTOFF {
        p.boid_mode = AIR;
    } else if p.boid_mode == AIR && b.int("options") & 2 != 0 {
        let (_, co, _) = ground(before.position, colliders);
        let level = (before.position.z - co.z) / (2. * p.size.max(f32::EPSILON)) - 0.5;
        let landing = -b.float("landing_smoothness") * before.velocity.z * mass;
        enforce_minimum = level >= landing;
        if before.velocity.z < 0. {
            if level < 1. {
                *want = Vec3::ZERO;
                *speed = 0.;
                p.boid_mode = FALL;
            } else if level < landing {
                let factor = (level - 1.) / landing;
                *speed *= factor;
                want.z *= factor;
            }
        }
    }
    (false, enforce_minimum)
}

fn project(v: Vec3, axis: Vec3) -> Vec3 {
    axis.try_normalize().map_or(Vec3::ZERO, |n| n * v.dot(n))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish(
    p: &mut Particle,
    goal: Option<Surface>,
    want: Vec3,
    b: Value<'_>,
    colliders: &[Collider<'_>],
    fields: &[Field<'_>],
    down: Vec3,
    dt: f32,
    damping: f32,
) {
    let options = b.int("options");
    let height = p.size * b.float("height");
    let was = p.boid_mode;
    let climbing = if was == CLIMB {
        fields
            .iter()
            .find_map(|f| f.surface(p.position, Some(p.boid_ground)))
    } else if was != FALL || options & 2 != 0 {
        goal.filter(|&(_, co, n)| (p.position - co).dot(n) <= height)
            .map(|surface| {
                fields
                    .iter()
                    .find_map(|f| f.surface(p.position, Some(surface.0)))
                    .unwrap_or(surface)
            })
    } else {
        None
    };
    if let Some((id, co, n)) = climbing {
        p.boid_mode = CLIMB;
        p.boid_ground = id;
        p.boid_down = (p.boid_down - n).normalize_or_zero();
        p.position = co + n * height;
        p.velocity -= project(p.velocity, n);
    } else {
        let (id, co, n) = ground(p.position, colliders);
        p.boid_ground = id;
        match was {
            AIR => {
                let acc = p.boid_acceleration;
                let lateral = if acc.dot(p.velocity) > 0. {
                    acc - project(acc, p.velocity)
                } else {
                    acc
                };
                p.boid_down = (down - lateral * b.float("banking")).normalize_or_zero();
                if p.position.z <= co.z + height && (options & 2 != 0 || id != 0) {
                    p.position.z = co.z + height;
                    p.velocity.z = 0.;
                    if options & 2 != 0 {
                        p.boid_mode = LAND;
                    }
                }
            }
            FALL => {
                p.boid_down = (p.boid_down + down * dt).normalize_or_zero();
                if options & 2 == 0 {
                    p.boid_mode = AIR;
                } else if p.position.z <= co.z + 1.01 * height {
                    p.position.z = co.z + height;
                    p.velocity.z = 0.;
                    p.boid_mode = LAND;
                } else if options & 1 != 0 && want.z > 0. {
                    p.boid_mode = AIR;
                }
            }
            LAND => {
                if p.position.z - co.z > 1.1 * height {
                    p.boid_mode = FALL;
                } else {
                    p.position.z = co.z + height;
                    p.velocity.z = 0.;
                }
                let bank = b.float("banking");
                let acc = p.boid_acceleration;
                p.boid_down = if bank > 0. {
                    -n - (acc - project(acc, p.velocity)) * bank
                } else {
                    p.boid_down - n
                }
                .normalize_or_zero();
            }
            CLIMB => p.boid_mode = FALL,
            _ => {}
        }
    }
    if matches!(p.boid_mode, LAND | CLIMB) {
        p.velocity *= 1. - 0.2 * damping;
    }
}
