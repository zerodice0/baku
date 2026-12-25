//! What the animation makes of a property at the scene's frame.

use crate::dom::{Handle, NativeEngine, Result};
use ba_anim::{action::Values, driver::{DriverFaults, DriverSamples, Drivers, driver_signature}};
use ba_blend::{Blend, Value};
use std::{collections::HashMap, sync::{Arc, Mutex, OnceLock}};

/// Per authored snapshot: sharing it is safe because the document and frame
/// are fixed. A successive snapshot inherits values, but not stale warnings.
#[derive(Default)]
pub(in crate::dom) struct DriverState {
    previous: Arc<HashMap<u64, Arc<Values>>>,
    owners: Arc<OnceLock<Vec<(u64, bool)>>>,
    data: Mutex<FrameSamples>,
}

#[derive(Default)]
struct FrameSamples {
    owners: HashMap<u64, OwnerSamples>,
    faults: DriverFaults,
}

struct OwnerSamples {
    values: Arc<Values>,
    warnings: Vec<String>,
    failed_channels: Vec<(String, i32)>,
}

impl DriverState {
    pub(in crate::dom) fn next(&self, file: &Blend<'_>) -> Self {
        self.advance(file, false)
    }

    /// A frame-only edit keeps the driver definitions and their owners unchanged.
    pub(in crate::dom) fn next_frame(&self, file: &Blend<'_>) -> Self {
        self.advance(file, true)
    }

    fn advance(&self, file: &Blend<'_>, same_drivers: bool) -> Self {
        let mut previous = Arc::clone(&self.previous);
        let data = self.data.lock().unwrap_or_else(|e| e.into_inner());
        for (&owner, sample) in &data.owners {
            let values = if sample.failed_channels.is_empty() {
                Arc::clone(&sample.values)
            } else {
                let mut values = (*sample.values).clone();
                for channel in &sample.failed_channels {
                    if let Some(&value) = previous.get(&owner).and_then(|samples| samples.get(channel)) {
                        values.insert(channel.clone(), value);
                    } else {
                        values.remove(channel);
                    }
                }
                Arc::new(values)
            };
            if values.is_empty() {
                if previous.contains_key(&owner) { Arc::make_mut(&mut previous).remove(&owner); }
            } else {
                Arc::make_mut(&mut previous).insert(owner, values);
            }
        }
        let faults = data.faults.iter().filter(|&(id, fault)| {
            same_drivers || file.get(*id).is_some_and(|d| d.ty() == "ChannelDriver" && driver_signature(d) == fault.signature)
        }).map(|(&id, fault)| (id, fault.clone())).collect();
        drop(data);
        let data = Mutex::new(FrameSamples { faults, ..Default::default() });
        if same_drivers {
            return Self { previous, owners: Arc::clone(&self.owners), data };
        }
        let mut changed = Vec::new();
        for (&owner, sampled) in previous.iter() {
            let Some(adt) = file.get(owner).and_then(|owner| owner.follow("adt")) else {
                changed.push((owner, None));
                continue;
            };
            let active: Vec<_> = adt.list("drivers").filter_map(|curve| {
                let path = curve.string("rna_path");
                (!path.is_empty()).then(|| (path, curve.int("array_index") as i32))
            }).collect();
            let live = |(path, index): &(String, i32)| active.contains(&(path.as_str(), *index));
            if !sampled.keys().all(live) {
                let kept: Values = sampled.iter().filter(|(key, _)| live(key))
                    .map(|(key, &value)| (key.clone(), value)).collect();
                changed.push((owner, (!kept.is_empty()).then(|| Arc::new(kept))));
            }
        }
        for (owner, values) in changed {
            let previous = Arc::make_mut(&mut previous);
            if let Some(values) = values { previous.insert(owner, values); } else { previous.remove(&owner); }
        }
        Self { previous, owners: Arc::default(), data }
    }

    pub(in crate::dom) fn sample(&self, owner: Value<'_>, frame: f32, action: &Values) -> Arc<Values> {
        let mut data = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let FrameSamples { owners, faults } = &mut *data;
        let samples = owners.entry(owner.old()).or_insert_with(|| {
            let sampled = match Drivers::read_at_with_previous(owner, frame, &self.previous, faults) {
                Ok(drivers) => drivers.evaluate_reported(frame, action, self.previous.get(&owner.old()).map(Arc::as_ref)),
                Err(error) => DriverSamples {
                    warnings: vec![format!("drivers on '{}': {error}", owner.id_name())],
                    ..DriverSamples::default()
                },
            };
            faults.extend(sampled.faults);
            OwnerSamples {
                values: Arc::new(sampled.values),
                warnings: sampled.warnings,
                failed_channels: sampled.failed_channels,
            }
        });
        Arc::clone(&samples.values)
    }

    fn warnings(&self, out: &mut Vec<String>) {
        let data = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<_> = data.owners.iter().filter(|(_, sample)| !sample.warnings.is_empty()).collect();
        entries.sort_unstable_by_key(|(id, _)| **id);
        for (_, sample) in entries {
            for warning in &sample.warnings {
                if out.len() >= 20 { return; }
                if !out.contains(warning) { out.push(warning.clone()); }
            }
        }
    }

    pub(super) fn is_faulted(&self, channel: u64) -> bool {
        self.data.lock().unwrap_or_else(|e| e.into_inner()).faults.contains_key(&channel)
    }

    pub(super) fn clear_fault(&self, owner: u64, channel: u64) {
        let mut data = self.data.lock().unwrap_or_else(|e| e.into_inner());
        if data.faults.remove(&channel).is_some() {
            data.owners.remove(&owner);
        }
    }

    pub(in crate::dom) fn sample_frame(&self, file: &Blend<'_>) {
        let owners = self.owners.get_or_init(|| {
            let Some(channel_dna) = file.dna().find("ChannelDriver") else { return Vec::new(); };
            if !file.blocks().iter().any(|b| b.sdna == channel_dna) { return Vec::new(); }
            let mut owners = Vec::new();
            let mut visit = |old, is_tree, id: Value<'_>| {
                if id.follow("adt").is_some_and(|adt| adt.ptr("drivers.first") != 0) {
                    owners.push((old, is_tree));
                }
            };
            for block in file.blocks() {
                if block.code[2] != 0 || block.old == 0 { continue; }
                let Some(id) = file.get(block.old) else { continue };
                visit(block.old, false, id);
                if let Some(tree) = id.follow("nodetree").filter(|tree| tree.ty() == "bNodeTree") {
                    visit(block.old, true, tree);
                }
            }
            owners
        });
        if owners.is_empty() { return; }
        let frame = super::super::scene(file).map_or(1.0, |s| s.int("r.cfra") as f32 + s.float("r.subframe"));
        let no_action = Values::new();
        for &(old, is_tree) in owners {
            if let Some(id) = file.get(old)
                .and_then(|id| if is_tree { id.follow("nodetree") } else { Some(id) })
            {
                self.sample(id, frame, &no_action);
            }
        }
    }
}

impl NativeEngine {
    /// Append warnings already produced by sampling this document's drivers.
    pub fn append_driver_warnings(&self, warnings: &mut Vec<String>) {
        self.doc.driver_state.warnings(warnings);
    }

    /// The values the animation gives the property `path` of `h` at the scene's current
    /// frame, one for each of its `len` elements, None for an element nothing animates; None
    /// when nothing animates the property at all. These are the F-curves of the active
    /// action and the NLA, then the drivers the engine evaluates, as the evaluated scene
    /// samples them: the authored value in the document is not changed by either.
    pub fn animated_values(
        &self,
        h: Handle,
        path: &str,
        len: usize,
    ) -> Result<Option<Vec<Option<f32>>>> {
        self.animated_values_with_actions(h, path, len, |_| None)
    }

    pub fn animated_values_with_actions<'a>(
        &self,
        h: Handle,
        path: &str,
        len: usize,
        pending: impl Fn(u64) -> Option<&'a Blend<'static>>,
    ) -> Result<Option<Vec<Option<f32>>>> {
        let scene = self.value(self.active_scene()?)?;
        let frame = scene.int("r.cfra") as f32 + scene.float("r.subframe");
        self.animated_values_at_with_actions(h, path, len, frame, pending)
    }

    pub(in crate::dom) fn animated_values_at(
        &self,
        h: Handle,
        path: &str,
        len: usize,
        frame: f32,
    ) -> Result<Option<Vec<Option<f32>>>> {
        self.animated_values_at_with_actions(h, path, len, frame, |_| None)
    }

    fn animated_values_at_with_actions<'a>(
        &self,
        h: Handle,
        path: &str,
        len: usize,
        frame: f32,
        pending: impl Fn(u64) -> Option<&'a Blend<'static>>,
    ) -> Result<Option<Vec<Option<f32>>>> {
        // A path that names no channel has no animation.
        let Ok(target) = self.driver_full_path(h, path) else {
            return Ok(None);
        };
        let file = self.document();
        let id = target.target_key.value(file)?;
        let Some(adt) = id.follow("adt") else {
            return Ok(None);
        };
        let h_base = self.driver_base(h, path);
        let (record, leaf) = self
            .resolve_record(h_base, path)
            .unwrap_or((h_base, path.to_owned()));
        let owner_handle = self.handle(target.target_key).ok();
        let matches_target = |stored: &str| -> bool {
            stored == target.full_path
                || owner_handle.is_some_and(|owner| {
                    self.resolve_record(owner, stored)
                        .is_ok_and(|(found, rest)| found.key == record.key && rest == leaf)
                })
        };
        let mut action_vals = Values::new();
        if let Some(data) = ba_anim::action::anim_data(id)
            && (data.action != 0 || !data.tracks.is_empty())
        {
            let addresses;
            let wanted = if data.tracks.is_empty() {
                std::slice::from_ref(&data.action)
            } else {
                addresses = {
                    let mut ids: Vec<_> = std::iter::once(data.action)
                        .chain(data.tracks.iter().flat_map(|track| track.strips.iter().map(|strip| strip.action)))
                        .collect();
                    ids.sort_unstable();
                    ids.dedup();
                    ids
                };
                &addresses
            };
            let actions: Vec<_> = wanted.iter().filter_map(|&old| {
                if let Some(previous) = pending(old) {
                    if file.id_block_meta(old)?.code != *b"AC\0\0" {
                        return None;
                    }
                    previous.get(old).and_then(ba_blend::rig::action)
                } else {
                    file.action(old)
                }
            }).collect();
            let stacks = ba_anim::fmodifier::stacks(file, &actions);
            if let Ok(sampled) =
                ba_anim::action::evaluate_with(&data, &actions, frame, &Values::new(), &stacks)
            {
                action_vals = sampled;
            }
        }
        let driver_only = (adt.ptr("drivers.first") != 0)
            .then(|| self.doc.driver_state.sample(id, frame, &action_vals));
        let lookup = |map: &Values, index: i32| -> Option<f32> {
            if let Some(&v) = map.get(&(target.full_path.clone(), index)).or_else(|| {
                (len == 1 && index == 0)
                    .then(|| map.get(&(target.full_path.clone(), -1)))
                    .flatten()
            }) {
                return v.is_finite().then_some(v);
            }
            map.iter()
                .find(|((stored_path, stored_idx), _)| {
                    (*stored_idx == index || (len == 1 && index == 0 && *stored_idx == -1))
                        && matches_target(stored_path)
                })
                .map(|(_, &v)| v)
                .filter(|v| v.is_finite())
        };
        let sampled: Vec<Option<f32>> = (0..len)
            .map(|index| {
                let index = i32::try_from(index).ok()?;
                driver_only.as_deref().and_then(|values| lookup(values, index))
                    .or_else(|| lookup(&action_vals, index))
            })
            .collect();
        Ok(sampled.iter().any(Option::is_some).then_some(sampled))
    }
}
