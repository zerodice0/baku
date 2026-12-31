use super::{Blend, CacheInputCapture, ExternalCacheInputs, Mesh, Object, Path, Value};
use crate::{
    blend_bridge::PhysicsHistory,
    dom::deformable::{self, CollisionMesh, Deformable, Effectors, paint},
};
use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(in crate::blend_bridge) struct LivePhysics {
    revision: Option<(u64, ba_blend::scene::InstanceMode)>,
    soft: HashMap<u64, Motion>,
    paint: HashMap<u64, PaintMotion>,
    pub(in crate::blend_bridge) hair: HashMap<u64, crate::blend_bridge::particles::hair_dynamics::HairPlayback>,
}

#[derive(Default)]
struct PaintMotion {
    state: Option<paint::State>,
    frames: Vec<paint::VertexFrame>,
    inputs: ExternalCacheInputs,
}

struct Motion {
    start: i32,
    frames: Vec<Vec<[Vec3; 2]>>,
    state: Deformable,
    targets: Vec<[f32;3]>,
    local_targets: Option<Vec<[f32;3]>>,
    bodies: Vec<(u64,u64,CollisionMesh)>,
    inputs: ExternalCacheInputs,
}

impl LivePhysics {
    pub(in crate::blend_bridge) fn revise(&mut self, revision: u64, mode: ba_blend::scene::InstanceMode) {
        if self.revision != Some((revision, mode)) {
            *self = Self { revision: Some((revision, mode)), ..Self::default() };
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn deform(
        &mut self, file: &Blend<'_>, dir: &Path, scene: Value<'_>, members: Option<&HashSet<u64>>,
        object: &Object, modifier: Value<'_>, cache: Option<Value<'_>>, time: f64, world: Mat4,
        warnings: &mut Vec<String>,
    ) -> Result<Option<Vec<[f32;3]>>> {
        let start = cache.map_or_else(|| scene.int("r.sfra"), |v| v.int("startframe")) as i32;
        let end = cache.map_or_else(|| scene.int("r.efra"), |v| v.int("endframe")) as i32;
        if time < f64::from(start) || end < start {
            return Ok(None);
        }
        thread_local! {
            static DEFORM_STACK: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        struct Visit;
        impl Drop for Visit {
            fn drop(&mut self) { DEFORM_STACK.with_borrow_mut(|stack| { stack.pop(); }); }
        }
        ensure!(DEFORM_STACK.with_borrow_mut(|stack| {
            if stack.contains(&modifier.old()) { return false; }
            stack.push(modifier.old());
            true
        }), "cyclic deformable collider dependency");
        let _visit = Visit;
        let sample = time.min(end as f64);
        let lower = sample.floor() as i32;
        let upper = sample.ceil() as i32;
        let motion = self.advance::<true>(file, dir, scene, members, object, modifier, start, upper, warnings, &mut || false, |_,_,_,_| {})?;
        let a = &motion.frames[(i64::from(lower)-i64::from(start)) as usize];
        let b = &motion.frames[(i64::from(upper)-i64::from(start)) as usize];
        let t = (sample-f64::from(lower)) as f32;
        let inverse = world.inverse();
        ensure!(inverse.is_finite(), "non-invertible deformable object transform");
        let t2 = t*t;
        let t3 = t2*t;
        let local = a.iter().zip(b).map(|(&[a,v],&[b,w])| {
            let p = if t == 0. { a } else {
                a*(2.*t3-3.*t2+1.) + b*(-2.*t3+3.*t2) + v*(t3-2.*t2+t) + w*(t3-t2)
            };
            inverse.transform_point3(p).to_array()
        }).collect();
        Ok(Some(local))
    }

    #[allow(clippy::too_many_arguments)]
    fn advance<const KEEP_FRAMES: bool>(
        &mut self, file: &Blend<'_>, dir: &Path, scene: Value<'_>, members: Option<&HashSet<u64>>,
        object: &Object, modifier: Value<'_>, start: i32, upper: i32, warnings: &mut Vec<String>,
        cancelled: &mut impl FnMut() -> bool, mut written: impl FnMut(i32, &[Vec3], &[Vec3], &[[f32;3]]),
    ) -> Result<&Motion> {
        let mut history = None;
        let owner = file.get(object.old).context("missing deformable object")?;
        if self.soft.get(&modifier.old()).is_some_and(|m| !m.inputs.replay_if_current()) {
            self.soft.remove(&modifier.old());
        }
        let capture = CacheInputCapture::begin(true);
        let motion = match self.soft.entry(modifier.old()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let history = history.insert(PhysicsHistory::new(file, dir));
                let initial = history.sample(start as f32)?;
                let mesh = initial.cage(file, object.old, modifier.old())?;
                let world = initial.world(file, object.old);
                let targets: Vec<_> = mesh.positions.iter().map(|p| world.transform_point3((*p).into()).to_array()).collect();
                let rest = initial.cloth_rest(file, object.old, modifier)?;
                let state = Deformable::new(scene, owner, modifier, &mesh, &targets, rest, world)
                    .context("invalid deformable modifier settings")?;
                let group = deformable::collision_group(owner, modifier).map(deformable::collection_objects);
                let mut bodies = Vec::new();
                for collider in initial.objects() {
                    if collider.old == object.old || members.is_some_and(|set| !set.contains(&collider.old))
                        || group.as_ref().is_some_and(|set| !set.contains(&collider.old)) { continue; }
                    let Some(m) = collider.modifiers.iter().find(|m| m.kind == "COLLISION" && super::super::modifier_visible(file, m)) else { continue; };
                    if !file.get(collider.old).and_then(|v| v.follow("pd")).is_some_and(|pd| pd.int("deflect") != 0) { continue; }
                    let mesh = initial.cage(file, collider.old, m.old)?;
                    if let Some(body) = CollisionMesh::new(&mesh, initial.world(file, collider.old)) {
                        bodies.push((collider.old, m.old, body));
                    }
                }
                written(start, state.positions(), state.velocities(), &targets);
                let frames = if KEEP_FRAMES {
                    vec![state.positions().iter().map(|&p| [p,Vec3::ZERO]).collect()]
                } else { Vec::new() };
                let local_targets = (object.modifiers.first().is_some_and(|m| m.old == modifier.old())
                    && file.get(object.data).is_some_and(|data| data.ptr("key") == 0))
                    .then(|| mesh.positions.into_vec());
                entry.insert(Motion { start, frames, state, targets, local_targets, bodies, inputs: ExternalCacheInputs::default() })
            }
        };
        let next = i64::from(motion.start) + if KEEP_FRAMES {motion.frames.len() as i64} else {1};
        if next <= i64::from(upper) {
            let history = history.get_or_insert_with(|| PhysicsHistory::new(file, dir));
            let fields = file.objects().filter(|o| members.is_none_or(|set| set.contains(&o.old)));
            let mut effectors = Effectors::new(file, owner, modifier, fields, dir, warnings);
            for number in next..=i64::from(upper) {
                if cancelled() { break; }
                let pose = history.sample(number as f32)?;
                let cage;
                let positions: &[[f32; 3]] = if let Some(positions) = &motion.local_targets {
                    positions
                } else {
                    cage = pose.cage(file, object.old, modifier.old())?;
                    &cage.positions
                };
                ensure!(positions.len() == motion.targets.len(), "deformable mesh topology changed");
                let world = pose.world(file, object.old);
                for (dst, &src) in motion.targets.iter_mut().zip(positions) {
                    *dst = world.transform_point3(src.into()).to_array();
                }
                effectors.prepare_at(file, &pose, number as f32)?;
                for (old, modifier, collider) in &mut motion.bodies {
                    let mesh = pose.cage(file, *old, *modifier)?;
                    ensure!(collider.update(&mesh.positions, pose.world(file, *old)), "collider mesh topology changed");
                }
                let colliders: Vec<_> = motion.bodies.iter().filter_map(|(old, _, body)| {
                    file.get(*old)?.follow("pd").map(|pd| body.collider(pd))
                }).collect();
                motion.state.step(&motion.targets, &mut effectors, &colliders);
                written(number as i32, motion.state.positions(), motion.state.velocities(), &motion.targets);
                if KEEP_FRAMES {
                    motion.frames.push(motion.state.positions().iter().zip(motion.state.velocities())
                        .map(|(&p,&v)| [p,v]).collect());
                }
            }
        }
        motion.inputs.extend(capture.finish());
        Ok(motion)
    }

    pub(super) fn bake(
        file: &Blend<'_>, dir: &Path, scene: Value<'_>, object: &Object, modifier: Value<'_>,
        [start,end,step]: [i32;3], mut cancelled: impl FnMut() -> bool,
        mut write: impl FnMut(i32, &[Vec3], &[Vec3], &[[f32;3]]),
    ) -> Result<()> {
        ensure!(start<=end && step>0, "invalid deformable point-cache range");
        if !cancelled() {
            Self::default().advance::<false>(file, dir, scene, crate::blend_bridge::members(scene).as_ref(),
                object, modifier, start, end, &mut Vec::new(), &mut cancelled, |frame,positions,velocities,targets| {
                    if frame==end || (i64::from(frame)-i64::from(start)) % i64::from(step) == 0 {
                        write(frame, positions, velocities, targets);
                    }
                })?;
        }
        Ok(())
    }

    pub(in crate::blend_bridge) fn paint(
        &mut self, file: &Blend<'_>, dir: &Path, stem: Option<&std::ffi::OsStr>, scene: Value<'_>, object: &Object,
        modifier: Value<'_>, mesh: &mut Mesh, time: f64,
    ) -> Result<()> {
        if modifier.int("type") != 1 { return Ok(()); }
        let Some(canvas) = modifier.follow("canvas") else { return Ok(()); };
        for surface in canvas.list("surfaces") {
            if surface.int("format") != 1 || surface.int("flags") & 1 == 0 { continue; }
            let options = paint::Options::new(surface);
            if time < options.start as f64 || options.end < options.start { continue; }
            let frame = (time.floor() as i32).min(options.end);
            if let Some(cache) = surface.follow("pointcache") {
                let flags = cache.int("flag");
                if flags & (super::PTCACHE_DISK | super::PTCACHE_EXTERNAL) != 0
                    && (flags & super::PTCACHE_BAKED != 0 || flags & (1 << 1) == 0)
                    && super::super::external_reads_allowed()
                {
                    let read = |frame| super::candidate_point_cache_paths(cache, object, dir, stem, frame)
                        .into_iter().find_map(|path| super::read_external_cache(&path));
                    let data = read(frame).or_else(|| {
                        if flags & (super::PTCACHE_BAKED | super::PTCACHE_EXTERNAL) == 0 {
                            return None;
                        }
                        // Blender's paint stream overwrites the earlier sample when both are present.
                        (frame.saturating_add(1)..=options.end).find_map(read)
                            .or_else(|| (options.start..frame).rev().find_map(read))
                    });
                    if let Some(data) = data {
                        let world = Mat4::from_cols_array_2d(&object.matrix_world);
                        let mut canvas = paint::Canvas::new(mesh, surface, world, object.scale.into(), dir).context("invalid cached paint surface")?;
                        ensure!(canvas.load_disk_points(&data), "incompatible Dynamic Paint cache at frame {frame}");
                        ensure!(canvas.vertex_frame().apply(mesh, surface), "incompatible Dynamic Paint mesh at frame {frame}");
                        continue;
                    }
                }
                ensure!(flags & (super::PTCACHE_BAKED | super::PTCACHE_EXTERNAL) == 0, "missing Dynamic Paint cache at frame {frame}");
            }
            let index = (i64::from(frame) - i64::from(options.start)) as usize;
            let motion = self.paint.entry(surface.old()).or_default();
            if !motion.inputs.replay_if_current() {
                *motion = PaintMotion::default();
            }
            if index >= motion.frames.len() {
                let capture = CacheInputCapture::begin(true);
                let mut simulation = if let Some(state) = motion.state.take() {
                    paint::Session::resume(file, dir, scene, object.old, modifier.old(), surface, state)
                } else {
                    motion.frames.clear();
                    paint::Session::new(file, dir, scene, object.old, modifier.old(), surface)?
                };
                let next = i64::from(options.start) + motion.frames.len() as i64;
                for step in next..=i64::from(frame) {
                    simulation.step(step as i32)?;
                    motion.frames.push(simulation.canvas().vertex_frame());
                }
                motion.state = Some(simulation.state);
                motion.inputs.extend(capture.finish());
            }
            ensure!(motion.state.as_ref().is_some_and(|state| state.matches_topology(mesh))
                && motion.frames[index].apply(mesh, surface), "incompatible Dynamic Paint mesh at frame {frame}");
        }
        Ok(())
    }
}

