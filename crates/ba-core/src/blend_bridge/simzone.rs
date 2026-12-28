//! CPU Geometry Nodes state evaluation. The interpreter runs independently at each
//! sampled time; only frozen socket values cross steps, never field graphs or frames.

use super::*;
use std::{
    borrow::Cow,
    collections::VecDeque,
    fs,
    hash::Hasher,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

#[path = "simzone_codec.rs"]
mod codec;
#[path = "simzone_drivers.rs"]
mod drivers;
#[path = "simzone_replay.rs"]
mod replay;
pub(crate) use codec::Files;
#[cfg(test)]
#[path = "simzone_tests.rs"]
mod tests;

pub type ExternalReadResolver = Arc<dyn Fn(&Path) -> io::Result<PathBuf> + Send + Sync>;

thread_local! {
    static DISK_ALLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static EXTERNAL_RESOLVER: RefCell<Option<ExternalReadResolver>> = const { RefCell::new(None) };
    static EXTERNAL_TOUCHES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static CAPTURE: RefCell<Option<FrameCapture>> = const { RefCell::new(None) };
}

/// Counts external input lookups so an evaluation can record whether its snapshot depended on them.
pub(crate) fn external_touches() -> u64 {
    EXTERNAL_TOUCHES.with(|count| count.get())
}

/// Temporarily permit external evaluation inputs only through `resolve`.
/// A file script's implicit disk ban can only be lifted inside such a scope.
pub fn with_external_read_resolver<T>(resolve: ExternalReadResolver, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<ExternalReadResolver>, bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            EXTERNAL_RESOLVER.replace(self.0.take());
            DISK_ALLOWED.set(self.1);
        }
    }
    let _restore = Restore(EXTERNAL_RESOLVER.replace(Some(resolve)), DISK_ALLOWED.replace(true));
    run()
}

pub(crate) fn external_reads_confined() -> bool {
    EXTERNAL_RESOLVER.with_borrow(Option::is_some)
}

/// Record a lookup that can fail before a file is opened: the file may appear later.
pub(crate) fn note_external_lookup() {
    EXTERNAL_TOUCHES.with(|count| count.set(count.get().wrapping_add(1)));
}

pub(crate) fn external_path(path: &Path) -> io::Result<Cow<'_, Path>> {
    note_external_lookup();
    EXTERNAL_RESOLVER.with_borrow(|resolver| match resolver {
        Some(resolve) => resolve(path).map(Cow::Owned),
        None => Ok(Cow::Borrowed(path)),
    })
}

pub(crate) fn external_open(path: impl AsRef<Path>) -> io::Result<fs::File> {
    let path = external_path(path.as_ref())?;
    if matches!(path, Cow::Owned(_)) && !fs::metadata(path.as_ref())?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular external input"));
    }
    fs::File::open(path.as_ref())
}

pub(crate) fn external_read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let path = external_path(path.as_ref())?;
    if matches!(path, Cow::Owned(_)) && !fs::metadata(path.as_ref())?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular external input"));
    }
    fs::read(path.as_ref())
}

pub(crate) fn external_metadata(path: impl AsRef<Path>) -> io::Result<fs::Metadata> {
    fs::metadata(external_path(path.as_ref())?.as_ref())
}

pub(crate) fn external_read_dir(path: impl AsRef<Path>) -> io::Result<fs::ReadDir> {
    fs::read_dir(external_path(path.as_ref())?.as_ref())
}

pub fn without_external_reads<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            DISK_ALLOWED.set(self.0);
        }
    }
    let _restore = Restore(DISK_ALLOWED.replace(false));
    run()
}

/// Whether an evaluation may read files outside the document. A refusal counts as a lookup:
/// the same document evaluates differently once reads are allowed again.
pub(in crate::blend_bridge) fn external_reads_allowed() -> bool {
    let allowed = DISK_ALLOWED.get();
    if !allowed {
        note_external_lookup();
    }
    allowed
}

/// [`external_reads_allowed`] for a caller that may not need a file at all.
pub(in crate::blend_bridge) fn disk_allowed() -> bool {
    DISK_ALLOWED.get()
}

pub(in crate::blend_bridge) fn volume_limit(remaining: usize) -> usize {
    remaining.saturating_mul(12).min(codec::MAX_BLOB_BYTES)
}

pub(super) type ZoneKey = Vec<i32>;
pub(super) type Values = HashMap<String, Value>;
pub(super) type States = HashMap<ZoneKey, Rc<Values>>;

struct FrameCapture {
    object: u64,
    modifier: u64,
    ids: HashSet<i32>,
    result: Option<Result<HashMap<i32, Files>>>,
}

pub(crate) fn capture_simzone_frame(
    object: u64,
    modifier: u64,
    ids: HashSet<i32>,
    run: impl FnOnce(),
) -> Result<HashMap<i32, Files>> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            CAPTURE.with_borrow_mut(|capture| *capture = None);
        }
    }
    CAPTURE.with_borrow_mut(|capture| {
        ensure!(capture.is_none(), "nested simulation bake request");
        *capture = Some(FrameCapture {
            object,
            modifier,
            ids,
            result: None,
        });
        Ok::<_, anyhow::Error>(())
    })?;
    let _reset = Reset;
    run();
    CAPTURE
        .with_borrow_mut(|capture| capture.as_mut().and_then(|c| c.result.take()))
        .context("modifier did not evaluate any simulation bake state")?
}

pub(crate) fn simzone_scene_range(file: &Blend<'_>) -> Result<(i32, i32)> {
    Ok(scene_range(scene_record(file)?))
}

fn capture_result(
    file: &Blend<'_>,
    object: u64,
    modifier: u64,
    group: u64,
    frame: f32,
    specs: &HashMap<ZoneKey, ZoneSpec>,
    states: &States,
) {
    CAPTURE.with_borrow_mut(|capture| {
        let Some(capture) = capture
            .as_mut()
            .filter(|c| c.object == object && c.modifier == modifier)
        else {
            return;
        };
        capture.result = Some((|| {
            let mut files = HashMap::new();
            for (key, values) in states {
                let Some(id) = specs
                    .get(key)
                    .and_then(|s| s.id)
                    .filter(|id| capture.ids.contains(id))
                else {
                    continue;
                };
                let mut current = group;
                let mut names = HashMap::new();
                for (i, &id) in key.iter().enumerate() {
                    let tree = file.get(current).context("missing bake node group")?;
                    let node = tree
                        .list("nodes")
                        .find(|n| n.int("identifier") == i64::from(id))
                        .context("missing bake node")?;
                    if i + 1 == key.len() {
                        names.extend(node.list("outputs").filter_map(|s| {
                            let id = s.string("identifier");
                            id.starts_with("Item_")
                                .then(|| (id.to_owned(), s.string("name").to_owned()))
                        }));
                    } else {
                        current = node.ptr("id");
                    }
                }
                codec::encode(file, values, &names, frame, files.entry(id).or_default())?;
            }
            Ok(files)
        })());
    });
}

#[derive(Debug)]
pub(super) struct NeedsState;
impl std::fmt::Display for NeedsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stateful Geometry Nodes evaluation needs a frame context")
    }
}
impl std::error::Error for NeedsState {}

pub(super) struct Step {
    pub(super) frame: f32,
    delta: f32,
    previous: States,
    current: States,
    initial: States,
    worlds: HashMap<u64, Mat4>,
    specs: Rc<HashMap<ZoneKey, ZoneSpec>>,
    modifier: u64,
}

#[derive(Clone, Copy)]
struct ZoneSpec {
    start: i32,
    end: i32,
    id: Option<i32>,
    simulation: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    content: u64,
    object: u64,
    modifier: u64,
    group: u64,
}

struct Checkpoint {
    key: CacheKey,
    frame: i32,
    states: States,
    output: Option<Rc<Geo>>,
}

const CACHE_CHECKPOINTS: usize = 16;
const MAX_REPLAY: i64 = 100_000;

thread_local! {
    static CACHE: RefCell<VecDeque<Checkpoint>> = const { RefCell::new(VecDeque::new()) };
    static CONTENT: RefCell<Option<ContentSnapshot>> = const { RefCell::new(None) };
}

pub(crate) fn forget_simzone(object: u64) {
    CACHE.with_borrow_mut(|cache| cache.retain(|entry| entry.key.object != object));
}

fn checkpoint(key: CacheKey, frame: i32, states: &States, output: Option<&Rc<Geo>>) {
    if states.is_empty() { return; }
    CACHE.with_borrow_mut(|cache| {
        cache.retain(|c| {
            if (c.key.object, c.key.modifier) != (key.object, key.modifier) { return true; }
            c.key == key && c.frame != frame
        });
        // One state advances the simulation. Also keep its predecessor for
        // repeated reads of the same frame (geometry and Viewer, for example).
        // These handles share their frozen columns with the evaluation result;
        // the voxel or vertex count must not decide whether a state can advance.
        let previous = cache.iter().rposition(|c| c.key == key);
        let mut i = 0;
        cache.retain(|c| {
            let keep = c.key != key || previous == Some(i);
            i += 1;
            keep
        });
        if cache.len() == CACHE_CHECKPOINTS { cache.pop_front(); }
        let output = output.filter(|geo| states.values().any(|items| items.values().any(|value|
            matches!(value, Value::Geo(Some(item)) if Rc::ptr_eq(item, geo))))).cloned();
        cache.push_back(Checkpoint { key, frame, states: states.clone(), output });
    });
}

struct ContentSnapshot {
    file: Blend<'static>,
    scene: u64,
    fields: [(usize, usize); 2],
    hash: u64,
}

impl ContentSnapshot {
    fn matches(&self, file: &Blend<'_>, scene: u64, fields: [(usize, usize); 2]) -> bool {
        if (self.scene, self.fields) != (scene, fields) {
            return false;
        }
        let Some((old, new)) = self.file.id_payload(scene).zip(file.id_payload(scene)) else {
            return false;
        };
        let [(a, b), (c, d)] = fields;
        if old.len() != new.len() || d > new.len()
            || old[..a] != new[..a] || old[b..c] != new[b..c] || old[d..] != new[d..]
        {
            return false;
        }
        if old[a..b] == new[a..b] && old[c..d] == new[c..d] {
            return file.same_bytes(&self.file);
        }
        // Rewrite just the two frame fields in a shallow snapshot. The codec
        // compares touched blocks via its edit journal or shared byte ranges;
        // other scene fields, DATA and input IDs must still match exactly.
        let mut scene_payload = new.to_vec();
        scene_payload[a..b].copy_from_slice(&old[a..b]);
        scene_payload[c..d].copy_from_slice(&old[c..d]);
        file.with_delta(ba_blend::BlockDelta {
            changed_ids: vec![(scene, scene_payload)],
            ..Default::default()
        }).is_ok_and(|normalized| normalized.same_bytes(&self.file))
    }
}

struct ContentHash {
    hasher: std::collections::hash_map::DefaultHasher,
    included: [(usize, usize); 3],
    offset: usize,
}

impl std::io::Write for ContentHash {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let next = self.offset + bytes.len();
        for (first, last) in self.included {
            let start = first.max(self.offset);
            let end = last.min(next);
            if start < end {
                self.hasher.write(&bytes[start - self.offset..end - self.offset]);
            }
        }
        self.offset = next;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn content_key(
    file: &Blend<'_>,
    scene: ba_blend::Value<'_>,
    object: u64,
    modifier: u64,
    group: u64,
) -> Result<CacheKey> {
    let time_field = |name| -> Result<(usize, usize)> {
        let field = scene.field(name).context("missing scene time property")?;
        let start = field.offset();
        Ok((start, start + field.bytes().len()))
    };
    let mut fields = [time_field("r.cfra")?, time_field("r.subframe")?];
    fields.sort_unstable();
    let hit = CONTENT.with_borrow(|cached| {
        cached.as_ref().filter(|cached| cached.matches(file, scene.old(), fields)).map(|cached| cached.hash)
    });
    let content = if let Some(hash) = hit {
        hash
    } else {
        let [(a, b), (c, d)] = fields;
        let start = scene.block_start();
        let mut writer = ContentHash {
            hasher: std::collections::hash_map::DefaultHasher::new(),
            included: [(0, start + a), (start + b, start + c), (start + d, usize::MAX)],
            offset: 0,
        };
        file.write(&mut writer, ba_blend::Compression::Raw)?;
        let hash = writer.hasher.finish();
        CONTENT.replace(Some(ContentSnapshot { file: file.clone_shared(), scene: scene.old(), fields, hash }));
        hash
    };
    Ok(CacheKey { content, object, modifier, group })
}

fn scene_range(scene: ba_blend::Value<'_>) -> (i32, i32) {
    let (start, end) = if scene.int("flag") & (1 << 6) != 0 {
        (
            scene.int("simulation_frame_start"),
            scene.int("simulation_frame_end"),
        )
    } else {
        (scene.int("r.sfra"), scene.int("r.efra"))
    };
    (start as i32, (end as i32).max(start as i32))
}

fn inventory(
    file: &Blend<'_>,
    synthetic: Option<&Synthetic>,
    group: u64,
    modifier: u64,
    range: (i32, i32),
) -> Result<HashMap<ZoneKey, ZoneSpec>> {
    let mut zones = HashMap::new();
    let mut pending = vec![(group, Vec::<i32>::new(), Vec::<u64>::new())];
    let modifier = file.get(modifier);
    let bakes: HashMap<_, _> = modifier
        .into_iter()
        .flat_map(|m| {
            m.array("bakes")
                .take(m.int("bakes_num").clamp(0, 100_000) as usize)
        })
        .map(|bake| (bake.int("id") as i32, bake))
        .collect();
    let mut work = 0;
    while let Some((group, path, mut ancestors)) = pending.pop() {
        ensure!(
            !ancestors.contains(&group) && ancestors.len() < 64,
            "recursive or deeply nested simulation node group"
        );
        ancestors.push(group);
        let record = file.get(group);
        let refs: HashMap<_, _> = record
            .into_iter()
            .flat_map(|tree| {
                tree.array("nested_node_refs")
                    .take(tree.int("nested_node_refs_num").clamp(0, 100_000) as usize)
            })
            .map(|row| {
                (
                    (
                        row.int("path.node_id") as i32,
                        row.int("path.id_in_node") as i32,
                    ),
                    row.int("id") as i32,
                )
            })
            .collect();
        let tree = synthetic
            .and_then(|s| s.trees.get(&group))
            .cloned()
            .or_else(|| record.map(NodeTree::from_value))
            .context("missing simulation node group")?;
        for node in tree.nodes {
            work += 1;
            ensure!(work <= 100_000, "simulation node inventory limit");
            let mut path = path.clone();
            path.push(node.identifier);
            match node.idname.as_str() {
                "GeometryNodeGroup" if node.id != 0 => {
                    pending.push((node.id, path, ancestors.clone()))
                }
                "GeometryNodeSimulationOutput" | "GeometryNodeBake" => {
                    let mut bake_id = refs.get(&(node.identifier, -1)).copied();
                    for (level, &ancestor) in
                        ancestors[..ancestors.len() - 1].iter().enumerate().rev()
                    {
                        bake_id = bake_id.and_then(|id| {
                            let tree = file.get(ancestor)?;
                            tree.array("nested_node_refs")
                                .take(tree.int("nested_node_refs_num").clamp(0, 100_000) as usize)
                                .find(|r| {
                                    r.int("path.node_id") as i32 == path[level]
                                        && r.int("path.id_in_node") as i32 == id
                                })
                                .map(|r| r.int("id") as i32)
                        });
                    }
                    let bake = bake_id.and_then(|id| bakes.get(&id)).copied();
                    let (start, end) = match bake {
                        Some(b) if b.int("flag") & 1 != 0 => {
                            (b.int("frame_start") as i32, b.int("frame_end") as i32)
                        }
                        _ => range,
                    };
                    zones.insert(
                        path,
                        ZoneSpec {
                            start,
                            end: end.max(start),
                            id: bake_id,
                            simulation: node.idname == "GeometryNodeSimulationOutput",
                        },
                    );
                }
                _ => {}
            }
        }
    }
    Ok(zones)
}

pub(super) enum StepOutput {
    Geometry(Option<Rc<Geo>>),
    Viewer(Option<gn_viewer::Capture>),
}

pub(super) fn evaluate_viewer<'f, 'c>(
    file: &'f Blend<'_>, group: u64, input: Geo, remaining: &mut usize, context: &NodesContext<'c>,
    object: u64, inputs: Option<ModifierInputs<'f>>, modifier: u64, viewer: &gn_viewer::Path,
) -> Result<gn_viewer::Capture> {
    let (output,_) = evaluate_steps(file,None,group,input,remaining,Some(context),object,inputs,modifier,Some(viewer))?;
    let StepOutput::Viewer(Some(capture)) = output else { unreachable!("final Viewer step returned no capture"); };
    Ok(capture)
}

pub(super) fn evaluate<'f, 'c>(
    file: &'f Blend<'_>,
    synthetic: Option<&'f Synthetic>,
    group: u64,
    input: Geo,
    remaining: &mut usize,
    context: Option<&'f NodesContext<'c>>,
    object: u64,
    inputs: Option<ModifierInputs<'f>>,
    modifier: u64,
) -> Result<(Geo, States)> {
    let (output,states) = evaluate_steps(file,synthetic,group,input,remaining,context,object,inputs,modifier,None)?;
    let StepOutput::Geometry(result) = output else { unreachable!("geometry step returned Viewer data"); };
    let mut geo = match result.map(Rc::try_unwrap) {
        Some(Ok(geo)) => geo,
        Some(Err(shared)) => {
            charge(remaining,shared.size())?;
            (*shared).clone()
        }
        None => Geo::default(),
    };
    geo.attrs.retain(|attr| !attr.name.starts_with(".anon."));
    Ok((geo,states))
}

fn evaluate_steps<'f, 'c>(
    file: &'f Blend<'_>, synthetic: Option<&'f Synthetic>, group: u64, input: Geo,
    remaining: &mut usize, context: Option<&NodesContext<'c>>, object: u64,
    inputs: Option<ModifierInputs<'f>>, modifier: u64, viewer: Option<&gn_viewer::Path>,
) -> Result<(StepOutput,States)> {
    let input = Rc::new(input);
    let run = |remaining: &mut usize, step, advancing| {
        run_step(file,synthetic,group,input.clone(),remaining,context,object,inputs,step,viewer,advancing)
    };
    let initial = *remaining;
    let first = if capture_requested(object, modifier) {
        Err(NeedsState.into())
    } else {
        run(remaining, None, false)
    };
    let (result, states) = match first {
        Ok((result, _)) => (result, States::new()),
        Err(error) if error.is::<NeedsState>() => {
            *remaining = initial;
            let scene = scene_record(file)?;
            let target = saved_frame(file)?;
            ensure!(target.is_finite(), "invalid simulation frame");
            let last = target.floor() as i32;
            let rate = scene.int("r.frs_sec") as f32;
            let delta = scene.float("r.frs_sec_base") / rate;
            ensure!(
                delta.is_finite() && delta > 0.0,
                "invalid simulation frame rate"
            );
            let specs = Rc::new(inventory(
                file,
                synthetic,
                group,
                modifier,
                scene_range(scene),
            )?);
            let directory = context.and_then(|ctx| ctx.simzone_dir);
            let live = |spec: &&ZoneSpec| {
                spec.simulation && bake_source(file, modifier, spec, directory).is_none()
            };
            let start = specs
                .values()
                .filter(live)
                .map(|spec| spec.start)
                .min()
                .unwrap_or(last);
            let end = specs
                .values()
                .filter(live)
                .map(|spec| spec.end)
                .max()
                .unwrap_or(last);
            let key = (synthetic.is_none() && viewer.is_none())
                .then(|| content_key(file, scene, object, modifier, group))
                .transpose()?;
            let mut previous = States::new();
            let mut next = start.min(last);
            let last_sim = end.min(last);
            if let Some(key) = key {
                if target == last as f32 && !capture_requested(object, modifier)
                    && let Some((output, states)) = CACHE.with_borrow(|cache| {
                        let hit = cache.iter().find(|c| c.key == key && c.frame == last)?;
                        Some((hit.output.clone()?, hit.states.clone()))
                    })
                {
                    return Ok((StepOutput::Geometry(Some(output)), states));
                }
                CACHE.with_borrow(|cache| {
                    if let Some(checkpoint) = cache
                        .iter()
                        .filter(|c| c.key == key && c.frame < last && c.frame <= last_sim)
                        .max_by_key(|c| c.frame)
                    {
                        previous.clone_from(&checkpoint.states);
                        next = checkpoint.frame.saturating_add(1);
                    }
                });
            }
            ensure!(
                i64::from(last_sim) - i64::from(next) < MAX_REPLAY,
                "simulation replay frame limit"
            );
            let replay = (next < last && synthetic.is_none() && context.is_some())
                .then(|| replay::plan(file, group, object, modifier))
                .transpose()?;
            let mut frame = next;
            let result = loop {
                let final_sample = frame == last || frame > last_sim;
                let time = if final_sample { target } else { frame as f32 };
                let step = Step {
                    frame: time,
                    delta,
                    previous,
                    current: States::new(),
                    initial: States::new(),
                    worlds: HashMap::new(),
                    specs: specs.clone(),
                    modifier,
                };
                let (geo, step) = if time != target
                    && let Some(plan) = replay.as_ref().filter(|p| p.root || p.dependencies)
                    && let Some(context) = context
                {
                    replay::evaluate(
                        plan,
                        file,
                        group,
                        object,
                        modifier,
                        &input,
                        context,
                        remaining,
                        step,
                        DISK_ALLOWED.get(),
                        viewer,
                    )?
                } else {
                    run(remaining, Some(step), !final_sample)?
                };
                let step = step.context("missing simulation step")?;
                previous = step.previous;
                previous.extend(step.current);
                if time == frame as f32 && frame >= start && frame <= last_sim
                    && frame >= last_sim.saturating_sub(1)
                {
                    if let Some(key) = key {
                        let output = match &geo {
                            StepOutput::Geometry(output) if final_sample => output.as_ref(),
                            _ => None,
                        };
                        checkpoint(key, frame, &previous, output);
                    }
                }
                if final_sample {
                    break geo;
                }
                frame = frame.checked_add(1).context("simulation frame overflow")?;
            };
            capture_result(file, object, modifier, group, target, &specs, &previous);
            (result, previous)
        }
        Err(error) => return Err(error),
    };
    Ok((result,states))
}

pub(super) fn run_step<'f>(
    file: &'f Blend<'_>, synthetic: Option<&'f Synthetic>, group: u64, input: Rc<Geo>,
    remaining: &mut usize, context: Option<&NodesContext<'_>>, object: u64, inputs: Option<ModifierInputs<'f>>,
    step: Option<Step>, viewer: Option<&gn_viewer::Path>, advancing: bool,
) -> Result<(StepOutput,Option<Step>)> {
    if let Some(viewer) = viewer {
        let mut interp = new_interpreter(file,synthetic,input,remaining,context,object,inputs,step)?;
        let root = interp.root_frame(group)?;
        let capture = gn_viewer::capture_frame(&mut interp,&root,viewer,advancing)?;
        Ok((StepOutput::Viewer(capture),interp.simulation.take()))
    } else {
        let (geo,step) = evaluate_group_step(file,synthetic,group,input,remaining,context,object,inputs,step)?;
        Ok((StepOutput::Geometry(geo),step))
    }
}

enum BakeSource<'a> {
    Packed(ba_blend::Value<'a>),
    Disk(std::path::PathBuf),
}

fn bake_source<'a>(
    file: &'a Blend<'_>,
    modifier: u64,
    spec: &ZoneSpec,
    dir: Option<&std::path::Path>,
) -> Option<(BakeSource<'a>, bool)> {
    let id = spec.id?;
    if CAPTURE.with_borrow(|capture| {
        capture
            .as_ref()
            .is_some_and(|c| c.modifier == modifier && c.ids.contains(&id))
    }) {
        return None;
    }
    let modifier = file.get(modifier)?;
    let row = modifier
        .array("bakes")
        .take(modifier.int("bakes_num").clamp(0, 100_000) as usize)
        .find(|r| r.int("id") == i64::from(id))?;
    let still = !spec.simulation && row.int("bake_mode") == 1;
    if let Some(packed) = row.follow("packed").filter(|p| p.int("meta_files_num") > 0) {
        return Some((BakeSource::Packed(packed), still));
    }
    let target = row.int("bake_target");
    let disk = target == 2 || (target == 0 && modifier.int("bake_target") == 2);
    if disk && external_reads_allowed() {
        let root = disk_dir(modifier, row, dir?)?;
        if external_metadata(root.join("meta")).is_ok_and(|meta| meta.is_dir()) {
            return Some((BakeSource::Disk(root), still));
        }
    }
    None
}

pub(crate) fn disk_dir(
    modifier: ba_blend::Value<'_>,
    bake: ba_blend::Value<'_>,
    dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let custom = bake.int("flag") & 2 != 0;
    let raw = if custom {
        bake.string("directory")
    } else {
        modifier.string("simulation_bake_directory")
    };
    if raw.is_empty() || raw.len() >= 4096 || raw.contains(['{', '}']) {
        return None;
    }
    let directory = raw
        .strip_prefix("//")
        .map_or_else(|| dir.join(raw), |suffix| dir.join(suffix));
    Some(if custom {
        directory
    } else {
        directory.join(bake.int("id").to_string())
    })
}

fn zone_key(frame: &Rc<Frame>, index: usize) -> ZoneKey {
    let mut key = vec![frame.tree.nodes[index].identifier];
    let mut parent = frame.parent.as_ref();
    while let Some((frame, group)) = parent {
        key.push(frame.tree.nodes[*group].identifier);
        parent = frame.parent.as_ref();
    }
    key.reverse();
    key
}

pub(super) fn capture_requested(object: u64, modifier: u64) -> bool {
    CAPTURE.with_borrow(|capture| {
        capture
            .as_ref()
            .is_some_and(|c| c.object == object && c.modifier == modifier)
    })
}

impl Interp<'_, '_> {
    pub(super) fn drive_bake_targets(&mut self, root: &Rc<Frame>) -> Result<()> {
        let Some(step) = self.simulation.as_ref() else {
            return Ok(());
        };
        if !capture_requested(self.self_object, step.modifier) {
            return Ok(());
        }
        let paths: Vec<_> = CAPTURE.with_borrow(|capture| {
            let capture = capture.as_ref().expect("active capture");
            step.specs
                .iter()
                .filter(|(key, spec)| {
                    spec.id.is_some_and(|id| capture.ids.contains(&id))
                        && !step.current.contains_key(*key)
                })
                .map(|(key, _)| key.clone())
                .collect()
        });
        for path in paths {
            let mut frame = root.clone();
            let (&leaf, groups) = path.split_last().context("empty bake node path")?;
            for &id in groups {
                let index = frame
                    .tree
                    .nodes
                    .iter()
                    .position(|node| node.identifier == id)
                    .context("missing bake group instance")?;
                frame = self.group_frame(&frame, index)?;
            }
            let index = frame
                .tree
                .nodes
                .iter()
                .position(|node| node.identifier == leaf)
                .context("missing bake node")?;
            if let Some(socket) = frame.tree.nodes[index]
                .outputs
                .iter()
                .find(|s| s.identifier.starts_with("Item_"))
            {
                let socket = socket.old;
                self.drive(|interp| interp.output(&frame, index, socket))?;
            }
        }
        Ok(())
    }

    pub(super) fn stateful_node(
        &mut self,
        frame: &Rc<Frame>,
        index: usize,
        out: &Socket,
    ) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let bake = node.idname == "GeometryNodeBake";
        let mut scope = Some(frame);
        while let Some(f) = scope {
            if f.repeat.is_some() {
                ensure!(
                    bake,
                    "Simulation must not be inside a Repeat or For Each zone"
                );
                return self
                    .freeze(frame, index, index, &zone_key(frame, index))?
                    .get(&out.identifier)
                    .cloned()
                    .map_or_else(|| default_value(out), Ok);
            }
            scope = f.parent.as_ref().map(|(parent, _)| parent);
        }
        if self.simulation.is_none() {
            return Err(NeedsState.into());
        }
        if node.idname == "GeometryNodeSimulationInput" {
            let target = self.storage_int(node, "NodeGeometrySimulationInput", "output_node_id")?;
            let Some(output) = frame.tree.nodes.iter().position(|n| {
                i64::from(n.identifier) == target && n.idname == "GeometryNodeSimulationOutput"
            }) else {
                return default_value(out);
            };
            let key = zone_key(frame, output);
            let step = self.simulation.as_ref().expect("simulation step");
            if let Some(values) = step.previous.get(&key) {
                if named(out, "Delta Time") {
                    return Ok(literal(Scalar::Float(step.delta)));
                }
                return values
                    .get(&out.identifier)
                    .cloned()
                    .context("simulation item missing from previous state");
            }
            if named(out, "Delta Time") {
                return Ok(literal(Scalar::Float(0.0)));
            }
            return self.initial_value(frame, index, output, &key, &out.identifier);
        }
        let key = zone_key(frame, index);
        let step = self.simulation.as_ref().expect("simulation step");
        let spec = step
            .specs
            .get(&key)
            .copied()
            .context("missing simulation zone registration")?;
        if let Some(values) = step.current.get(&key) {
            return values
                .get(&out.identifier)
                .cloned()
                .map_or_else(|| default_value(out), Ok);
        }
        let directory = self.context.and_then(|ctx| ctx.simzone_dir);
        if let Some((source, still)) = bake_source(self.file, step.modifier, &spec, directory) {
            let prefix = key.iter().map(i32::to_string).collect::<Vec<_>>().join(".");
            let values = match source {
                BakeSource::Packed(packed) => codec::packed_sample(
                    self.file,
                    packed,
                    step.frame,
                    still,
                    bake,
                    prefix,
                    self.remaining,
                )?,
                BakeSource::Disk(path) => codec::disk_sample(
                    self.file,
                    &path,
                    step.frame,
                    still,
                    bake,
                    prefix,
                    self.remaining,
                )?,
            };
            if let Some(values) = values {
                let value = values
                    .get(&out.identifier)
                    .cloned()
                    .map_or_else(|| default_value(out), Ok)?;
                self.simulation
                    .as_mut()
                    .expect("simulation step")
                    .current
                    .insert(key, values);
                return Ok(value);
            }
        }
        if !bake
            && step.frame > spec.end as f32
            && let Some(values) = step.previous.get(&key)
        {
            return values
                .get(&out.identifier)
                .cloned()
                .context("missing final simulation state item");
        }
        let input = if bake {
            None
        } else {
            Some(
                frame
                    .tree
                    .nodes
                    .iter()
                    .position(|n| {
                        n.idname == "GeometryNodeSimulationInput"
                            && self
                                .storage_int(n, "NodeGeometrySimulationInput", "output_node_id")
                                .ok()
                                == Some(i64::from(node.identifier))
                    })
                    .context("unpaired simulation output")?,
            )
        };
        let before = !bake && step.frame < spec.start as f32;
        if before {
            return self.initial_value(
                frame,
                input.expect("simulation input"),
                index,
                &key,
                &out.identifier,
            );
        }
        let skip = !bake && self.bool_input(frame, index, "Skip")?;
        let values = if skip {
            let step = self.simulation.as_ref().expect("simulation step");
            if let Some(previous) = step.previous.get(&key).cloned() {
                previous
            } else {
                self.initial_value(
                    frame,
                    input.expect("simulation input"),
                    index,
                    &key,
                    &out.identifier,
                )?;
                self.simulation.as_ref().expect("simulation step").initial[&key].clone()
            }
        } else {
            self.freeze(frame, index, index, &key)?
        };
        let value = values
            .get(&out.identifier)
            .cloned()
            .context("missing simulation output item")?;
        self.simulation
            .as_mut()
            .expect("simulation step")
            .current
            .insert(key, values);
        Ok(value)
    }

    fn initial_value(
        &mut self,
        frame: &Rc<Frame>,
        input: usize,
        output: usize,
        key: &ZoneKey,
        id: &str,
    ) -> Result<Value> {
        if !self
            .simulation
            .as_ref()
            .expect("simulation step")
            .initial
            .contains_key(key)
        {
            let values = self.freeze(frame, input, output, key)?;
            self.simulation
                .as_mut()
                .expect("simulation step")
                .initial
                .insert(key.clone(), values);
        }
        self.simulation.as_ref().expect("simulation step").initial[key]
            .get(id)
            .cloned()
            .context("missing simulation initial item")
    }

    fn freeze(
        &mut self,
        frame: &Rc<Frame>,
        index: usize,
        output: usize,
        key: &ZoneKey,
    ) -> Result<Rc<Values>> {
        let node = &frame.tree.nodes[index];
        let storage = self
            .file
            .get(frame.tree.nodes[output].old)
            .and_then(|n| n.follow("storage"));
        let domains: HashMap<_, _> = storage
            .into_iter()
            .flat_map(|s| {
                s.array("items")
                    .take(s.int("items_num").clamp(0, 100_000) as usize)
            })
            .map(|item| (item.int("identifier"), item.int("attribute_domain")))
            .collect();
        let socket_id = |s: &Socket| {
            s.identifier
                .strip_prefix("Item_")
                .and_then(|s| s.parse::<i64>().ok())
        };
        // Request all the inputs before copying or evaluating attributes: a missing
        // socket suspends the node and the interpreter then calls it again.
        let mut items = Vec::new();
        let asked = self.missing.len();
        for socket in &node.inputs {
            if let Some(id) = socket_id(socket) {
                match self.input(frame, index, socket) {
                    Ok(value) => items.push((socket, id, value)),
                    Err(_) if self.missing.len() != asked => {}
                    Err(error) => return Err(error),
                }
            }
        }
        ensure!(self.missing.len() == asked, "input not evaluated yet");
        let mut geometry: Option<usize> = None;
        let tag = key.iter().map(i32::to_string).collect::<Vec<_>>().join(".");
        for i in 0..items.len() {
            let (socket, id, value) = &items[i];
            match value {
                Value::Geo(_) => geometry = Some(i),
                Value::Field(field)
                    if socket.type_code == 2 && matches!(&**field, Field::Color(..)) =>
                {
                    let Field::Color(rgb, alpha) = &**field else {
                        unreachable!()
                    };
                    if self.is_const(rgb) && self.is_const(alpha) {
                        let (Scalar::Vector([r, g, b]), Scalar::Float(a)) =
                            (self.constant(rgb)?, self.constant(alpha)?)
                        else {
                            bail!("invalid constant color");
                        };
                        items[i].2 = Value::Color([r, g, b, a]);
                        continue;
                    }
                    let Some(g) = geometry else {
                        items[i].2 = simzone_values::color_default(socket, None);
                        continue;
                    };
                    let Value::Geo(Some(geo)) = &items[g].2 else {
                        items[i].2 = simzone_values::color_default(socket, None);
                        continue;
                    };
                    let domain = domains.get(id).copied().unwrap_or(0);
                    let name = format!(".anon.sim.{tag}.{id}");
                    let rgb_geo = self.capture_foreach_domain(
                        geo,
                        domain,
                        rgb,
                        &format!(".ba_col_rgb.{name}"),
                    )?;
                    let result = self.capture_foreach_domain(
                        &rgb_geo,
                        domain,
                        alpha,
                        &format!(".ba_col_a.{name}"),
                    )?;
                    items[g].2 = Value::Geo(Some(result));
                    items[i].2 = Value::Field(Rc::new(simzone_values::color_attribute(&name)));
                }
                Value::Field(field) if field.kind() == Kind::Matrix && self.is_const(field) => {
                    items[i].2 = Value::Matrix(self.constant_matrix(field)?);
                }
                Value::Field(field) if self.is_const(field) => {
                    let value = self.constant(field)?;
                    items[i].2 = if socket.type_code == 2
                        && let Scalar::Vector([r, g, b]) = value
                    {
                        Value::Color([r, g, b, 1.0])
                    } else {
                        literal(value)
                    };
                }
                Value::Field(field) => {
                    let Some(g) = geometry else {
                        items[i].2 = default_value(socket)?;
                        continue;
                    };
                    let Value::Geo(Some(geo)) = &items[g].2 else {
                        items[i].2 = default_value(socket)?;
                        continue;
                    };
                    let domain = domains.get(id).copied().unwrap_or(0);
                    let name = format!(".anon.sim.{tag}.{id}");
                    let kind = field.kind();
                    if socket.type_code == 2 {
                        let geo = self.capture_foreach_domain(
                            geo,
                            domain,
                            field,
                            &format!(".ba_col_rgb.{name}"),
                        )?;
                        let alpha = Rc::new(Field::Const(Scalar::Float(1.0)));
                        let geo = self.capture_foreach_domain(
                            &geo,
                            domain,
                            &alpha,
                            &format!(".ba_col_a.{name}"),
                        )?;
                        items[g].2 = Value::Geo(Some(geo));
                        items[i].2 = Value::Field(Rc::new(simzone_values::color_attribute(&name)));
                    } else {
                        let result = self.capture_foreach_domain(geo, domain, field, &name)?;
                        items[g].2 = Value::Geo(Some(result));
                        items[i].2 = Value::Field(Rc::new(Field::Attribute(name, kind)));
                    }
                }
                Value::Bundle(items_in) => {
                    items[i].2 = Value::Bundle(self.freeze_bundle(items_in, 0)?)
                }
                _ => {}
            }
        }
        Ok(Rc::new(
            items
                .into_iter()
                .map(|(socket, _, value)| (socket.identifier.clone(), value))
                .collect(),
        ))
    }

    pub(super) fn points_to_vertices(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(points) = self.geo(frame, index, &["Points"])? else {
            return Ok(Value::Geo(None));
        };
        let Some(points) = simzone_components::select_component(
            &points,
            simzone_components::Component::Points,
            self.remaining,
        )?
        else {
            return Ok(Value::Geo(None));
        };
        let selection = self.field(frame, index, &["Selection"])?;
        let selected = FieldEval::shared(&points, Domain::Point, self.remaining, &mut self.normals)
            .bools(&selection)?;
        let indices: Vec<_> = selected
            .iter()
            .enumerate()
            .filter_map(|(i, &keep)| keep.then_some(i))
            .collect();
        charge(self.remaining, indices.len())?;
        let mut mesh = Geo {
            positions: indices.iter().map(|&i| points.positions[i]).collect(),
            complete: points.complete,
            ..Geo::default()
        };
        for attr in &points.attrs {
            if attr.name == "radius" {
                continue;
            }
            let name = if attr.name == ".selection" {
                ".select_vert"
            } else {
                &attr.name
            };
            mesh.set_attr(
                name,
                Domain::Point,
                attr.data.gather(&indices),
                attr.storage,
            );
        }
        Ok(Value::Geo(Some(Rc::new(mesh))))
    }
}
