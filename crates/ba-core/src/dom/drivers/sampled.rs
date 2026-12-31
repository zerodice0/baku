//! What the animation makes of a property at the scene's frame.

use crate::dom::{Handle, NativeEngine, Result};
use ba_anim::{action::Values, driver::{DriverFaults, DriverSamples, Drivers, driver_signature}};
use ba_blend::{Blend, Value, codec::BlockDelta};
use std::{collections::HashMap, sync::{Arc, Mutex, OnceLock}};

/// Per authored snapshot: sharing it is safe because the document and frame
/// are fixed. A successive snapshot inherits values, but not stale warnings.
#[derive(Default)]
pub(in crate::dom) struct DriverState {
    previous: Arc<HashMap<u64, Arc<Values>>>,
    owners: Arc<OnceLock<DriverOwners>>,
    data: Mutex<FrameSamples>,
}

#[derive(Default)]
struct DriverOwners {
    has_driver_records: bool,
    /// Serialized owner order is also the driver's sampling order.
    ordered: Vec<(u64, bool)>,
    members: std::collections::HashSet<(u64, bool)>,
}

impl DriverOwners {
    fn owner_bits(file: &Blend<'_>, old: u64) -> [bool; 2] {
        if file.id_block_meta(old).is_none_or(|meta| meta.code[2] != 0 || meta.old == 0) {
            return [false; 2];
        }
        file.get(old).map_or([false; 2], Self::driver_bits)
    }

    fn driver_bits(id: Value<'_>) -> [bool; 2] {
        let has_drivers = |id: Value<'_>| id.follow("adt").is_some_and(|adt| adt.ptr("drivers.first") != 0);
        [has_drivers(id), id.follow("nodetree").filter(|tree| tree.ty() == "bNodeTree").is_some_and(has_drivers)]
    }

    fn discover(file: &Blend<'_>) -> Self {
        let Some(driver_dna) = file.dna().find("ChannelDriver") else { return Self::default(); };
        let has_driver_records = file.has_block_sdna(driver_dna);
        let mut ordered = Vec::new();
        if has_driver_records {
            file.visit_ids_with_any_pointer(["adt", "nodetree"], |id| {
                for (is_tree, has_drivers) in [false, true].into_iter().zip(Self::driver_bits(id)) {
                    if has_drivers {
                        ordered.push((id.old(), is_tree));
                    }
                }
            });
        }
        let members = ordered.iter().copied().collect();
        Self { has_driver_records, ordered, members }
    }
}

pub(in crate::dom) enum DriverOwnerChanges {
    Unchanged,
    Check(im::HashSet<u64>),
    Rediscover,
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
        self.advance(file, false, Arc::default())
    }

    /// A frame-only edit keeps the driver definitions and their owners unchanged.
    pub(in crate::dom) fn next_frame(&self, file: &Blend<'_>) -> Self {
        self.advance(file, true, Arc::clone(&self.owners))
    }

    pub(in crate::dom) fn index_file(&self, file: &Blend<'_>) {
        self.owners.get_or_init(|| DriverOwners::discover(file));
    }

    /// Only discovery is reused. Editing any value can affect a driver's
    /// variables, so samples and fault signatures still advance normally.
    pub(in crate::dom) fn owner_changes(&self, file: &Blend<'_>, delta: &BlockDelta) -> DriverOwnerChanges {
        use DriverOwnerChanges::*;

        let Some(index) = self.owners.get() else { return Rediscover };
        let driver_sdna = file.dna().find("ChannelDriver");
        if delta.added.iter().any(|row| {
            Some(row.sdna) == driver_sdna || row.owner.is_none() && row.code == *b"DNA1"
        }) || delta.shared_data_runs.iter().any(|run| Some(run.sdna) == driver_sdna) {
            return Rediscover;
        }
        if !index.has_driver_records {
            // Existing payload replacements and in-file copies cannot create
            // a typed ChannelDriver block where the file had none.
            return Unchanged;
        }
        if !delta.deleted_ids.is_empty() || !delta.mesh_copies.is_empty()
            || delta.deleted_data.iter().any(|&(owner, old)| {
                file.local_block_meta(owner, old).is_some_and(|meta| Some(meta.sdna) == driver_sdna)
            })
        {
            return Rediscover;
        }
        let mut owners = im::HashSet::new();
        for owner in delta.changed_ids.iter().map(|&(old, _)| old)
            .chain(delta.changed_data.iter().map(|&(owner, _, _)| owner))
            .chain(delta.shared_data.iter().map(|&(owner, _, _)| owner))
            .chain(delta.shared_data_runs.iter().map(|run| run.owner))
            .chain(delta.deleted_data.iter().map(|&(owner, _)| owner))
            .chain(delta.added.iter().filter_map(|row| row.owner))
        {
            owners.insert(owner);
        }
        for row in delta.added.iter().filter(|row| row.owner.is_none()) {
            if matches!(&row.code, b"NT\0\0" | b"LI\0\0")
                || file.dna().structure(row.sdna).is_some_and(|st| matches!(st.name.as_str(), "AnimData" | "bNodeTree"))
            {
                return Rediscover;
            }
            owners.insert(row.old);
        }
        if owners.iter().any(|&old| file.id_block_meta(old).is_some_and(|row| {
            matches!(&row.code, b"NT\0\0" | b"LI\0\0")
                || file.dna().structure(row.sdna).is_some_and(|st| matches!(st.name.as_str(), "AnimData" | "bNodeTree"))
        })) {
            // A globally referred-to node tree or animation record may be
            // visible through another ID's pointer without changing that ID.
            return Rediscover;
        }
        Check(owners)
    }

    pub(in crate::dom) fn next_edited(&self, file: &Blend<'_>, changes: DriverOwnerChanges) -> Self {
        use DriverOwnerChanges::*;

        let index = match changes {
            Unchanged => Arc::clone(&self.owners),
            Check(changed) if self.owners.get().is_some_and(|index| {
                changed.iter().all(|&old| {
                    let had = [false, true].map(|is_tree| index.members.contains(&(old, is_tree)));
                    had == DriverOwners::owner_bits(file, old)
                })
            }) => Arc::clone(&self.owners),
            Check(_) | Rediscover => Arc::default(),
        };
        self.advance(file, false, index)
    }

    fn advance(&self, file: &Blend<'_>, same_drivers: bool, owners: Arc<OnceLock<DriverOwners>>) -> Self {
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
            return Self { previous, owners, data };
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
        Self { previous, owners, data }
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

    #[cfg(test)]
    pub(in crate::dom) fn check_owner_index(&self, file: &Blend<'_>) {
        let indexed = self.owners.get_or_init(|| DriverOwners::discover(file));
        let driver_sdna = file.dna().find("ChannelDriver");
        let mut has_driver_records = false;
        file.visit_file_owners(|_, mut records| {
            has_driver_records |= !has_driver_records && (&mut records).any(|(row, _)| Some(row.sdna) == driver_sdna);
        });
        let mut ordered = Vec::new();
        if has_driver_records {
            file.visit_file_owners(|block, _| {
                if block.code[2] == 0 && block.old != 0 {
                    for (is_tree, has_drivers) in [false, true].into_iter().zip(DriverOwners::owner_bits(file, block.old)) {
                        if has_drivers {
                            ordered.push((block.old, is_tree));
                        }
                    }
                }
            });
        }
        assert_eq!(indexed.has_driver_records, has_driver_records);
        assert_eq!(indexed.ordered, ordered);
    }

    #[cfg(test)]
    pub(in crate::dom) fn check_frame_samples(&self, file: &Blend<'_>) {
        let faults = self.data.lock().unwrap().faults.clone();
        let probe = |owners| Self {
            previous: Arc::clone(&self.previous),
            owners,
            data: Mutex::new(FrameSamples { faults: faults.clone(), ..Default::default() }),
        };
        let indexed = probe(Arc::clone(&self.owners));
        let full = probe(Arc::default());
        indexed.sample_frame(file);
        full.sample_frame(file);
        let indexed = indexed.data.into_inner().unwrap().owners;
        let full = full.data.into_inner().unwrap().owners;
        assert_eq!(indexed.len(), full.len());
        for (owner, actual) in indexed {
            let expected = &full[&owner];
            assert_eq!(actual.values, expected.values);
            assert_eq!(actual.warnings, expected.warnings);
            assert_eq!(actual.failed_channels, expected.failed_channels);
        }
    }

    pub(in crate::dom) fn sample_frame(&self, file: &Blend<'_>) {
        let owners = self.owners.get_or_init(|| DriverOwners::discover(file));
        if owners.ordered.is_empty() { return; }
        let frame = super::super::scene(file).map_or(1.0, |s| s.int("r.cfra") as f32 + s.float("r.subframe"));
        let no_action = Values::new();
        for &(old, is_tree) in &owners.ordered {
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
        let channel = self.channel_at(target, h, path);
        let mut action_vals = Values::new();
        if let Some(data) = ba_anim::action::anim_data(id)
            && (data.action != 0 || !data.tracks.is_empty())
        {
            let addresses;
            let wanted = if data.tracks.is_empty() {
                std::slice::from_ref(&data.action)
            } else {
                addresses = {
                    let mut ids: Vec<_> = [data.action, data.temporary_action].into_iter()
                        .chain(data.strips().map(|strip| strip.action))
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
            if let Some(&v) = map.get(&(channel.full_path.clone(), index)).or_else(|| {
                (len == 1 && index == 0)
                    .then(|| map.get(&(channel.full_path.clone(), -1)))
                    .flatten()
            }) {
                return v.is_finite().then_some(v);
            }
            map.iter()
                .find(|((stored_path, stored_idx), _)| {
                    (*stored_idx == index || (len == 1 && index == 0 && *stored_idx == -1))
                        && self.names_channel(&channel, stored_path)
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
