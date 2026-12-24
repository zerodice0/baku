use super::particles::{Particle, cache_storage, from_cache_indexed, simulate_states};
use anyhow::{Context, Result};
use ba_blend::{Blend, hair::particle_birth::psys_frand};
use glam::Vec3;
use std::path::Path;

/// One visible emitter particle: stable ID, world position, world displacement
/// since the previous state, and Blender particle size (Alembic width).
pub type AlembicParticle = (u64, [f32; 3], [f32; 3], f32);

/// Evaluate visible emitter particles in particle-index order.
pub fn particle_export(
    file: &Blend<'_>,
    dir: &Path,
    object: u64,
    system: u64,
    frame: f32,
    render: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<AlembicParticle>> {
    let owner = file.object(object).context("missing particle emitter")?;
    let system = file.get(system).context("missing particle system")?;
    let part = system.follow("part").context("missing particle settings")?;
    let flags = part.int("flag");
    let draw_all = (render && !matches!(part.int("phystype"), 1 | 3 | 4))
        || (part.int("child_percent") != 0 && part.int("childtype") != 0);
    let display = part.int("disp") as f32 * 0.01;
    let seed = system.int("seed");
    let visible = |p: &Particle| {
        p.alive.visible(flags)
            && (frame < p.death || flags & (1 << 6) != 0)
            && (draw_all || display >= 1. || psys_frand(seed, p.index) <= display)
    };
    let row = |p: &Particle, previous: Vec3| {
        (
            u64::from(p.index),
            p.position.to_array(),
            (p.position - previous).to_array(),
            p.size,
        )
    };
    if let Some(cache) = cache_storage(system) {
        match from_cache_indexed(system, part, cache, frame, (&owner, dir)) {
            Ok(Some(current)) => {
                if current.is_empty() {
                    return Ok(Vec::new());
                }
                // Point-cache playback has no integration step. Its preceding
                // evaluated frame supplies the displacement instead.
                let previous = from_cache_indexed(system, part, cache, frame - 1., (&owner, dir))
                    .ok().flatten().unwrap_or_default();
                let mut previous = previous.into_iter().peekable();
                return Ok(current
                    .iter()
                    .filter_map(|(i, p)| {
                        if !visible(p) {
                            return None;
                        }
                        while previous.peek().is_some_and(|(index, _)| index < i) {
                            previous.next();
                        }
                        let position = previous
                            .peek()
                            .filter(|(index, _)| index == i)
                            .map_or(p.position, |(_, prev)| prev.position);
                        Some(row(p, position))
                    })
                    .collect());
            }
            Ok(None) => {}
            Err(error) => warnings.push(format!(
                "Object '{}': particle cache playback unavailable ({error:#}); evaluating live", owner.name
            )),
        }
    }
    let simulation = simulate_states(file, dir, &owner, system, frame, true, warnings)?;
    Ok(simulation
        .rows()
        .iter()
        .enumerate()
        .filter(|(_, p)| visible(p))
        .map(|(i, p)| row(p, simulation.previous_position(i)))
        .collect())
}
