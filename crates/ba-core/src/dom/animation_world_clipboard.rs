use super::*;

pub(in crate::dom) struct WorldClipboard {
    start: i32,
    samples: Vec<(String, Vec<Mat4>)>,
}

struct WorldSubject {
    handle: Handle,
    bone: Option<usize>,
    name: String,
}

struct WorldObject {
    object: Handle,
    rig: Option<Rig>,
    subjects: Vec<WorldSubject>,
}

impl NativeEngine {
    fn world_subjects(&self, objects: &[Handle], pose: bool) -> Result<Vec<WorldObject>> {
        let mut result = Vec::new();
        for &object in objects {
            let raw = self.value(object)?;
            let rig;
            let subjects;
            if pose {
                let Some(pose) = self.ptr(object, "pose")? else { continue };
                let r = Rig::read(self.document(), raw.id_name(), &[])
                    .map_err(|e| ShimError::unsupported(e.to_string()))?;
                let mut bones = Vec::new();
                for handle in self.collection_items(pose, "bones")? {
                    let raw = self.value(handle)?;
                    if raw.int("flag") & (1 << 6) == 0 { continue; }
                    let name = raw.string("name");
                    let bone = r.pose().names().get(name).copied().ok_or_else(|| ShimError::missing("pose clipboard bone"))?;
                    bones.push(WorldSubject { handle, bone: Some(bone), name: name.to_owned() });
                }
                bones.sort_by_key(|s| s.bone);
                subjects = bones;
                rig = Some(r);
            } else {
                subjects = vec![WorldSubject { handle: object, bone: None, name: raw.id_name().to_owned() }];
                rig = None;
            }
            result.push(WorldObject { object, rig, subjects });
        }
        Ok(result)
    }

    pub fn editor_copy_world_space(&mut self, objects: &[Handle], pose: bool, start: i32, end: i32) -> Result<()> {
        let count = i64::from(end) - i64::from(start) + 1;
        if !(1..=100_001).contains(&count) { return Err(ShimError::range(format!("start={start}, end={end}: invalid world-space clipboard frame range"))); }
        let targets = self.world_subjects(objects, pose)?;
        let mut samples: Vec<_> = targets.iter().flat_map(|o| &o.subjects)
            .map(|s| (s.name.clone(), Vec::with_capacity(count as usize))).collect();
        if samples.is_empty() { return Err(ShimError::value("Nothing selected to copy")); }
        let original = (self.frame(), self.subframe());
        let sampled: Result<()> = (|| {
            for frame in start..=end {
                self.frame_set(frame)?;
                self.flush_deferred_eval()?;
                let mut i = 0;
                for o in &targets {
                    let object = from_json(self.get_json(o.object, "matrix_world")?)?;
                    let evaluated = o.rig.as_ref().map(|_| self.evaluated_bone_matrices(o.object)).transpose()?;
                    for subject in &o.subjects {
                        let world = subject.bone.map_or(object, |bone| object * evaluated.as_ref().unwrap().bones[bone].matrix);
                        if !world.is_finite() { return Err(ShimError::value("non-finite evaluated world matrix")); }
                        samples[i].1.push(world);
                        i += 1;
                    }
                }
            }
            Ok(())
        })();
        let restore = self.frame_set_subframe(original.0, original.1);
        sampled?;
        restore?;
        self.editor_clipboard.world = Some(std::sync::Arc::new(WorldClipboard { start, samples }));
        Ok(())
    }

    pub fn editor_paste_world_space(&mut self, objects: &[Handle], pose: bool, start_at_current: bool) -> Result<()> {
        let clip = self.editor_clipboard.world.clone().ok_or_else(|| ShimError::value("No clipboard to read from"))?;
        let original = (self.frame(), self.subframe());
        let start = if start_at_current { original.0 } else { clip.start };
        let count = clip.samples[0].1.len() as i32;
        let end = start.checked_add(count - 1).ok_or_else(|| ShimError::range("world-space paste frame range overflow"))?;
        let targets = self.world_subjects(objects, pose)?;
        let mut ordered = Vec::with_capacity(targets.len());
        for target in targets {
            let mut parent = self.ptr(target.object, "parent")?;
            let mut seen = HashSet::new();
            while let Some(p) = parent {
                if !seen.insert(p) { return Err(ShimError::value("world-space paste dependency cycle")); }
                parent = self.ptr(p, "parent")?;
            }
            ordered.push((seen.len(), target));
        }
        ordered.sort_by_key(|(depth, _)| *depth);
        let mut matched = false;
        let sampled: Result<()> = (|| {
            for (_, target) in ordered {
                let object = target.object;
                let parent = self.ptr(object, "parent")?;
                let raw = self.value(object)?;
                let parent_inv = raw.floats::<16>("parentinv");
                let parent_inv = if parent_inv == [0.; 16] { Mat4::IDENTITY } else { Mat4::from_cols_array(&parent_inv) };
                if !pose && parent.is_some() && raw.int("partype") & 15 != 0 {
                    return Err(ShimError::unsupported("world-space paste with bone or vertex parent attachment"));
                }
                for subject in target.subjects {
                    let matrices = if clip.samples.len() == 1 { &clip.samples[0].1 } else {
                        let Some((_, frames)) = clip.samples.iter().find(|(name, _)| *name == subject.name) else { continue };
                        frames
                    };
                    matched = true;
                    let mode = self.value(subject.handle)?.int("rotmode") as i32;
                    let mut channels: [Vec<Vec<f32>>; 3] = std::array::from_fn(|_| Vec::with_capacity(count as usize));
                    let paths = ["location", rotation_path(mode), "scale"];
                    let mut previous = self.property_values(subject.handle, paths[1])?;
                    for (frame, &world) in (start..=end).zip(matrices) {
                        self.frame_set(frame)?;
                        self.flush_deferred_eval()?;
                        let local = if let Some(index) = subject.bone {
                            let object_matrix = from_json(self.get_json(object, "matrix_world")?)?;
                            let bones: Vec<_> = self.evaluated_bone_matrices(object)?.bones.into_iter().map(|b| b.matrix).collect();
                            target.rig.as_ref().unwrap().pose().bone_local(index, &bones, inverse(object_matrix)? * world)
                                .map_err(|e| ShimError::value(e.to_string()))?
                        } else if let Some(parent) = parent {
                            let parent_world = from_json(self.get_json(parent, "matrix_world")?)?;
                            inverse(parent_world * parent_inv)? * world
                        } else { world };
                        for (index, (path, mut values)) in visual_channels(local, mode)?.into_iter().enumerate() {
                            if index == 1 {
                                adjust_rotation(path, &previous, &mut values);
                                previous.copy_from_slice(&values);
                            }
                            channels[index].push(values);
                        }
                    }
                    self.store_world_channels(subject.handle, start, end, paths, channels)?;
                }
            }
            Ok(())
        })();
        let restore = self.frame_set_subframe(original.0, original.1);
        sampled?;
        restore?;
        if !matched { return Err(ShimError::value("Cannot match selection to clipboard data")); }
        Ok(())
    }

    fn store_world_channels(&mut self, subject: Handle, start: i32, end: i32, paths: [&str; 3], channels: [Vec<Vec<f32>>; 3]) -> Result<()> {
        self.writable(subject)?;
        for path in paths { self.check_driven(subject, path)?; }
        let owner = self.animation_owner(subject, paths[0])?;
        let rna = paths.map(|p| self.animation_owner(subject, p).map(|o| o.action_path));
        let [a,b,c] = rna;
        let rna = [a?,b?,c?];
        let mut set = channels.each_ref().map(|v| v[0].clone());
        let write = self.edit(|e| {
            let mut container = prepared_container(e, &owner)?;
            let mut write = [0u8; 3];
            for (i, values) in channels.iter().enumerate() {
                for component in 0..values[0].len() {
                    let index = component as i32;
                    let existing = container.curves.iter_mut().find(|f| f.path == rna[i] && curve_matches(f.array_index, index));
                    if existing.is_none() && values.iter().all(|v| (v[component] - set[i][component]).abs() <= 1e-6) {
                        write[i] |= 1 << component;
                        continue;
                    }
                    if let Some(f) = existing {
                        f.keys.retain(|k| k.frame < start as f32 || k.frame > end as f32);
                    }
                    let keys = (start..=end).zip(values).map(|(f,v)| KeyData::new(f as f32, v[component])).collect();
                    insert_curve_keys(e, &mut container, &rna[i], index, keys, false)?;
                }
            }
            finalize_container(e, &container)?;
            Ok(write)
        })?;
        for (i, path) in paths.into_iter().enumerate() {
            if write[i] != 0 {
                let existing = self.property_values(subject, path)?;
                for (component, value) in set[i].iter_mut().enumerate() {
                    if write[i] & (1 << component) == 0 { *value = existing[component]; }
                }
                self.set_json(subject, path, serde_json::json!(set[i]))?;
            }
        }
        Ok(())
    }
}
