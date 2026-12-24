//! Frame barriers give mutually coupled systems a consistent previous state,
//! independent of which system is requested first by the caller.
use super::{Particle, Simulation, cache_storage, from_cache};
use anyhow::{Context, Result, ensure};
use ba_blend::{Blend, Value, scene::Object};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Snapshot<'a> {
    pub part: Value<'a>,
    pub rows: Vec<Particle>,
}
pub(super) type Snapshots<'a> = BTreeMap<u64, Snapshot<'a>>;
pub(super) struct Damage {
    pub id: u64,
    pub index: usize,
    pub amount: f32,
}

#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub owner: u64,
    pub system: Value<'a>,
    pub part: Value<'a>,
}
impl<'a> Target<'a> {
    pub fn new(owner: u64, system: Value<'a>) -> Option<Self> {
        let part = system.follow("part").filter(|p| p.int("type") == 0)?;
        Some(Self {
            owner,
            system,
            part,
        })
    }
    pub fn resolve(file: &'a Blend<'a>, owner: u64, target: Value<'a>) -> Option<Self> {
        let owner = match target.ptr("ob") {
            0 => owner,
            n => n,
        };
        let i = usize::try_from(target.int("psys")).ok()?.checked_sub(1)?;
        Self::new(owner, file.get(owner)?.list("particlesystem").nth(i)?)
    }
    pub fn cache(self) -> Option<Value<'a>> {
        cache_storage(self.system).filter(|cache| super::cache_read::cache_is_authoritative(*cache))
    }
}

enum Source<'a> {
    Live(Simulation<'a>),
    Cache(Target<'a>, Value<'a>, Object),
}
pub(super) struct Timeline<'a> {
    root: u64,
    at: f32,
    track_root: bool,
    peers: BTreeMap<u64, Source<'a>>,
    snapshots: Snapshots<'a>,
    damage: Vec<Damage>,
    frame_cost: usize,
}
impl<'a> Timeline<'a> {
    pub fn build(root: &mut Simulation<'a>, root_id: u64) -> Result<Option<Box<Self>>> {
        let mut pending = root.dependencies().collect::<Vec<_>>();
        let reverse = root.boids.as_ref().map(|_| incoming_fights(root.file));
        if let Some(list) = reverse.as_ref().and_then(|m| m.get(&root_id)) {
            pending.extend(list.iter().copied());
        }
        if pending.is_empty() {
            return Ok(None);
        }
        let mut seen = BTreeSet::from([root_id]);
        let mut peers = BTreeMap::new();
        let mut rows = root.rows().len();
        let mut frame_cost = root.step_cost();
        let mut at = root.current;
        let mut track_root = false;
        while let Some(target) = pending.pop() {
            let id = target.system.old();
            if id == root_id {
                track_root = true;
            }
            if !seen.insert(id) {
                continue;
            }
            ensure!(
                seen.len() <= 64,
                "coupled particle systems exceed evaluation limit"
            );
            let source = if let Some(cache) = target.cache() {
                let owner = root.file.object(target.owner).context("missing coupled emitter")?;
                rows = rows.saturating_add(
                    usize::try_from(target.system.int("totpart"))
                        .unwrap_or(0)
                        .max(
                            ba_blend::hair::particle_birth::distribution_count(target.part)
                                .unwrap_or(0),
                        ),
                );
                Source::Cache(target, cache, owner)
            } else {
                let file = root.file;
                let peer = file
                    .object(target.owner)
                    .ok_or_else(|| anyhow::anyhow!("missing coupled emitter"))
                    .and_then(|ob| {
                        let mesh = file.mesh(ob.data)?;
                        Simulation::new_inner(file, root.dir, &ob, target.system, &mesh)
                    });
                match peer {
                    Ok(mut sim) => {
                        root.notices.extend(sim.notices.drain(..).map(|w| {
                            format!("coupled system '{}': {w}", target.system.string("name"))
                        }));
                        at = at.min(sim.current);
                        pending.extend(sim.dependencies());
                        if let Some(list) = reverse.as_ref().and_then(|m| m.get(&id)) {
                            pending.extend(list.iter().copied());
                        }
                        rows = rows.saturating_add(sim.rows().len());
                        frame_cost = frame_cost.saturating_add(sim.step_cost());
                        Source::Live(sim)
                    }
                    Err(e) => {
                        root.notices.push(format!(
                            "coupled system '{}': {e}",
                            target.system.string("name")
                        ));
                        continue;
                    }
                }
            };
            ensure!(
                rows <= 200_000,
                "coupled particle rows exceed evaluation limit"
            );
            peers.insert(id, source);
        }
        Ok(Some(Box::new(Self {
            root: root_id,
            at,
            track_root,
            peers,
            snapshots: BTreeMap::new(),
            damage: Vec::new(),
            frame_cost: frame_cost.max(rows),
        })))
    }

    pub fn advance(&mut self, root: &mut Simulation<'a>, frame: f32) -> Result<()> {
        ensure!(
            frame.is_finite()
                && frame - self.at <= 100_000.
                && self
                    .frame_cost
                    .saturating_mul((frame - self.at).ceil() as usize)
                    <= 250_000_000,
            "invalid coupled particle evaluation frame"
        );
        while self.at < frame {
            let previous = self.at.floor();
            let next = (previous + 1.).min(frame);
            ensure!(
                next > self.at,
                "coupled particle subframe precision exceeded"
            );
            if self.snapshots.is_empty() || self.at == previous {
                if self.track_root {
                    snapshot(&mut self.snapshots, self.root, root.part, root.rows());
                }
                for (&key, source) in &self.peers {
                    match source {
                        Source::Live(sim) => {
                            snapshot(&mut self.snapshots, key, sim.part, sim.rows())
                        }
                        Source::Cache(target, cache, owner) => {
                            self.snapshots.insert(
                                key,
                                Snapshot {
                                    part: target.part,
                                    rows: from_cache(
                                        target.system, target.part, *cache, previous,
                                        (owner, root.dir),
                                    )?.context("missing authoritative coupled particle cache")?,
                                },
                            );
                        }
                    }
                }
            }
            for source in self.peers.values_mut() {
                if let Source::Live(sim) = source {
                    sim.advance_inner(next, Some(&self.snapshots))?;
                }
            }
            root.advance_inner(next, Some(&self.snapshots))?;
            self.damage.append(&mut root.damage);
            for source in self.peers.values_mut() {
                if let Source::Live(sim) = source {
                    self.damage.append(&mut sim.damage);
                }
            }
            for Damage { id, index, amount } in self.damage.drain(..) {
                let sim = if id == self.root {
                    &mut *root
                } else if let Some(Source::Live(sim)) = self.peers.get_mut(&id) {
                    sim
                } else {
                    continue;
                };
                if let Some(p) = sim.particles.get_mut(index) {
                    p.boid_health -= amount;
                }
            }
            self.at = next;
        }
        Ok(())
    }
}
fn incoming_fights<'a>(file: &'a Blend<'a>) -> BTreeMap<u64, Vec<Target<'a>>> {
    let mut reverse: BTreeMap<u64, Vec<Target<'_>>> = BTreeMap::new();
    let bases = super::scene(file)
        .and_then(|sc| sc.list("view_layers").next())
        .map(|l| {
            l.list("object_bases")
                .map(|b| b.ptr("object"))
                .collect::<BTreeSet<_>>()
        });
    for object in file.ids("OB").filter(|ob| {
        bases
            .as_ref()
            .is_none_or(|b| b.is_empty() || b.contains(&ob.old()))
    }) {
        for system in object.list("particlesystem").take(256) {
            let Some(attacker) = Target::new(object.old(), system) else {
                continue;
            };
            let has_fight = attacker.part.int("phystype") == 3
                && attacker
                    .part
                    .follow("boids")
                    .and_then(|v| v.list("states").next())
                    .is_some_and(|s| {
                        s.list("rules")
                            .any(|r| r.field("rule").unwrap_or(r).int("type") == 8)
                    });
            if !has_fight {
                continue;
            }
            for target in system
                .list("targets")
                .take(256)
                .filter(|v| v.int("mode") == 2)
                .filter_map(|v| Target::resolve(file, object.old(), v))
            {
                reverse
                    .entry(target.system.old())
                    .or_default()
                    .push(attacker);
            }
        }
    }
    reverse
}

fn snapshot<'a>(map: &mut Snapshots<'a>, id: u64, part: Value<'a>, rows: &[Particle]) {
    let entry = map.entry(id).or_insert_with(|| Snapshot {
        part,
        rows: Vec::new(),
    });
    entry.rows.clear();
    entry.rows.extend_from_slice(rows);
}
