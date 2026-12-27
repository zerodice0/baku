use super::*;

const RECT: [&str; 4] = ["xmin", "xmax", "ymin", "ymax"];

/// A deferred UI action tied to the authored editor or property that requested it.
#[derive(Clone, Debug)]
pub enum AnimationEditorRequest {
    FocusChannelFilter { area: Handle, region: Handle },
    EditDriver { pointer: Handle, property: std::sync::Arc<str>, index: i32 },
    BakeSound { area: Handle, region: Handle, properties: serde_json::Map<String, serde_json::Value> },
}

fn write_samples(e: &mut Edit<'_>, curve: Key, count: usize, samples: impl Iterator<Item = [f32; 2]>) -> Result<()> {
    let points = e.add(curve.owner, "FPoint", count)?;
    let header = e.file.header();
    let sdna = e.file.dna().find("FPoint").ok_or_else(|| ShimError::invalid("missing FPoint SDNA"))?;
    let size = e.file.dna().structure(sdna).ok_or_else(|| ShimError::invalid("missing FPoint layout"))?.size;
    let off = e.file.dna().field(sdna, "vec").ok_or_else(|| ShimError::invalid("missing sample coordinate"))?.offset;
    let payload = e.bytes_mut(points)?;
    for (index, [x, y]) in samples.enumerate() {
        put_f32(payload, index * size + off, x, header.endian)?;
        put_f32(payload, index * size + off + 4, y, header.endian)?;
    }
    e.ptr(curve, "fpt", points.old)?;
    e.int(curve, "totvert", count as i64)
}

pub(super) fn region_rect(raw: Value<'_>) -> [f32; 4] {
    RECT.map(|axis| raw.float(&format!("v2d.cur.{axis}")))
}

fn rearrange<T: Copy + PartialEq>(rows: &mut Vec<T>, direction: &str, selected: impl Fn(T) -> bool) {
    match direction {
        "TOP" | "BOTTOM" => rows.sort_by_key(|&item| selected(item) == (direction == "BOTTOM")),
        "UP" => {
            let mut i = 1;
            while i < rows.len() {
                if selected(rows[i]) && !selected(rows[i - 1]) {
                    let end = i + rows[i..].iter().take_while(|&&row| selected(row)).count();
                    rows[i - 1..end].rotate_left(1);
                    i = end;
                } else { i += 1; }
            }
        }
        _ => {
            let mut i = rows.len().saturating_sub(1);
            while i != 0 {
                if selected(rows[i - 1]) && !selected(rows[i]) {
                    let start = i - rows[..i].iter().rev().take_while(|&&row| selected(row)).count();
                    rows[start..=i].rotate_right(1);
                    i = start;
                } else { i -= 1; }
            }
        }
    }
}

impl NativeEngine {
    pub fn editor_dopesheet_rename_channel(&mut self, space: Handle, index: usize) -> Result<()> {
        let raw = self.value(space)?;
        if let Some(ads) = raw.follow("ads") {
            let key = Key::data(space.owner(), ads.old());
            self.writable(space)?;
            self.edit(|e| e.int(key, "renameIndex", (index + 1) as i64))
        } else {
            self.writable(space)?;
            self.edit(|e| e.int(space.key, "ads.renameIndex", (index + 1) as i64))
        }
    }

    pub fn editor_group_channels(&mut self, action: Handle, picked: &HashSet<u64>, name: &str) -> Result<()> {
        for bag in self.collection_items(action, "channelbags")? {
            let raw = self.value(bag)?;
            let curves = value_addr_array(raw.file(), raw, "fcurve_array", "fcurve_array_num");
            if !curves.iter().any(|c| picked.contains(c)) { continue; }
            let groups = value_addr_array(raw.file(), raw, "group_array", "group_array_num");
            let group_name = available_name(name, groups.iter().filter_map(|&g| raw.get(g)).map(|g| g.string("name")));
            let field = if has_field(raw.file(), "bActionGroup", "channelbag") { "channelbag" } else { "channel_bag" };
            let mut chosen = Vec::new();
            let mut order = Vec::with_capacity(curves.len());
            let mut group_order = Vec::new();
            let mut at = 0usize;
            self.writable(bag)?;
            self.edit(|e| {
                for group in groups {
                    let g = Key::data(action.owner(), group);
                    let len = e.value(g)?.int("fcurve_range_length").max(0) as usize;
                    let end = at.checked_add(len).filter(|&i| i <= curves.len()).ok_or_else(|| ShimError::invalid("invalid channel group range"))?;
                    let first = order.len();
                    for &curve in &curves[at..end] {
                        if picked.contains(&curve) { chosen.push(curve); } else { order.push(curve); }
                    }
                    if first == order.len() { e.delete(g)?; } else {
                        group_order.push(group);
                        e.int(g, "fcurve_range_start", first as i64)?;
                        e.int(g, "fcurve_range_length", (order.len() - first) as i64)?;
                    }
                    at = end;
                }
                chosen.extend(curves[at..].iter().filter(|c| picked.contains(c)).copied());
                let group = e.add(action.owner(), "bActionGroup", 1)?;
                e.ptr(group, field, bag.old())?;
                e.string(group, "name", &group_name)?;
                e.int(group, "flag", (1 << 3) | (1 << 6))?;
                e.int(group, "fcurve_range_start", order.len() as i64)?;
                e.int(group, "fcurve_range_length", chosen.len() as i64)?;
                for &curve in &chosen { e.ptr(Key::data(action.owner(), curve), "grp", group.old)?; }
                group_order.push(group.old);
                order.extend(chosen);
                order.extend(curves[at..].iter().filter(|c| !picked.contains(c)).copied());
                write_ptr_array(e, action.owner(), bag.key, "group_array", "group_array_num", &group_order)?;
                write_ptr_array(e, action.owner(), bag.key, "fcurve_array", "fcurve_array_num", &order)
            })?;
        }
        Ok(())
    }

    pub fn editor_move_channels(&mut self, action: Handle, picked: &HashSet<u64>, direction: &str) -> Result<()> {
        let (field, slot_count) = ("slot_array", "slot_array_num");
        let a = self.value(action)?;
        let mut slots = value_addr_array(a.file(), a, field, slot_count);
        if slots.iter().any(|s| picked.contains(s)) {
            rearrange(&mut slots, direction, |old| picked.contains(&old));
            let header = a.header();
            let unchanged = a.data(field).unwrap_or_default().chunks_exact(header.pointer_size)
                .take(slots.len()).filter_map(|bytes| decode_ptr(bytes, header.endian, header.pointer_size))
                .eq(slots.iter().copied());
            if !unchanged {
                self.writable(action)?;
                self.edit(|e| write_ptr_array(e, action.owner(), action.key, field, slot_count, &slots))?;
            }
        }
        for bag in self.collection_items(action, "channelbags")? {
            let raw = self.value(bag)?;
            let groups = value_addr_array(raw.file(), raw, "group_array", "group_array_num");
            let mut curves = value_addr_array(raw.file(), raw, "fcurve_array", "fcurve_array_num");
            let mut runs = Vec::new();
            let mut at = 0usize;
            for &old in &groups {
                let group = raw.get(old).ok_or_else(|| ShimError::missing("action group"))?;
                let len = group.int("fcurve_range_length").max(0) as usize;
                let end = at.checked_add(len).filter(|&i| i <= curves.len()).ok_or_else(|| ShimError::invalid("invalid channel group range"))?;
                runs.push((old, at, end));
                at = end;
            }
            if runs.iter().any(|r| picked.contains(&r.0)) {
                rearrange(&mut runs, direction, |(old, _, _)| picked.contains(&old));
            }
            if !curves.iter().any(|c| picked.contains(c)) && runs.iter().map(|r| r.0).eq(groups.iter().copied()) { continue; }
            let mut reordered = Vec::with_capacity(curves.len());
            let mut order = Vec::with_capacity(groups.len());
            self.writable(bag)?;
            self.edit(|e| {
                for (old, first, end) in runs {
                    let mut members = curves[first..end].to_vec();
                    rearrange(&mut members, direction, |old| picked.contains(&old));
                    e.int(Key::data(action.owner(), old), "fcurve_range_start", reordered.len() as i64)?;
                    order.push(old);
                    reordered.extend(members);
                }
                let mut ungrouped = curves.split_off(at);
                rearrange(&mut ungrouped, direction, |old| picked.contains(&old));
                reordered.extend(ungrouped);
                if order != groups { write_ptr_array(e, action.owner(), bag.key, "group_array", "group_array_num", &order)?; }
                write_ptr_array(e, action.owner(), bag.key, "fcurve_array", "fcurve_array_num", &reordered)
            })?;
        }
        Ok(())
    }

    pub fn editor_move_animation_list(&mut self, parent: Handle, list: &str, picked: &HashSet<u64>, direction: &str) -> Result<()> {
        let old: Vec<_> = self.value(parent)?.list(list).map(|v| v.old()).collect();
        let mut order = old.clone();
        rearrange(&mut order, direction, |old| picked.contains(&old));
        if order == old { return Ok(()); }
        self.writable(parent)?;
        self.edit(|e| write_list(e, parent.key, list, &order))
    }

    pub fn editor_normalize_curve(&self, curve: Handle, scene: Handle) -> Result<(f32, f32)> {
        let raw = self.value(curve)?;
        let mut data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        data.modifiers.clear();
        data.cycles = None;
        let scene = self.value(scene)?;
        let range = (scene.int("r.flag") & 1 != 0).then(|| (scene.int("r.psfra") as f32, scene.int("r.pefra") as f32 + 1.));
        let mut min = f32::MAX;
        let mut max = -f32::MAX;
        let mut add = |value: f32| { min = min.min(value); max = max.max(value); };
        let in_range = |frame: f32| range.is_none_or(|(a, b)| (a..b).contains(&frame));
        for (i, key) in data.keyframes.iter().enumerate() {
            if !in_range(key.frame) { continue; }
            if raw.ptr("fpt") != 0 || i == 0 {
                add(key.value);
                continue;
            }
            let prev = &data.keyframes[i - 1];
            if !matches!(prev.interpolation, 2 | 3 | 7) {
                add(prev.value);
                add(key.value);
                continue;
            }
            let width = key.frame - prev.frame;
            let resolution = if raw.ptr("driver") != 0 { 32 } else { ((5. * width.hypot(key.value - prev.value)) as i32).min(32) };
            if resolution < 2 { add(prev.value); continue; }
            if prev.interpolation == 2 {
                let a = prev.value;
                let d = key.value;
                let limit = |value: f32, handle: [f32; 2], x: f32| value + (handle[1] - value) * (width / (handle[0] - x).abs()).min(1.);
                let b = limit(a, prev.handle_right, prev.frame);
                let c = limit(d, key.handle_left, key.frame);
                for j in 0..=resolution {
                    let t = j as f32 / resolution as f32;
                    let u = 1. - t;
                    add(u * u * u * a + 3. * u * u * t * b + 3. * u * t * t * c + t * t * t * d);
                }
            } else {
                for j in 0..=resolution {
                    let sample = ba_anim::fcurve::evaluate(&data, prev.frame + (width / resolution as f32) * j as f32)
                        .map_err(|e| ShimError::value(e.to_string()))?;
                    add(sample);
                }
            }
        }
        let ulps = min.to_bits().abs_diff(max.to_bits());
        if min < max && (min.is_sign_negative() != max.is_sign_negative() || ulps > 256) {
            let range = max - min;
            Ok((2. / range, -min - range / 2.))
        } else { Ok((1., if min == f32::MAX { 0. } else { -min })) }
    }
}

impl NativeEngine {
    pub fn editor_animation_set_bits(&mut self, record: Handle, field: &str, mask: i64, enabled: bool) -> Result<()> {
        let flags = self.value(record)?.int(field);
        let new = if enabled { flags | mask } else { flags & !mask };
        if flags != new {
            self.writable(record)?;
            self.edit(|e| e.int(record.key, field, new))?;
        }
        Ok(())
    }

    pub fn editor_scene_frame(&mut self, scene: Handle, frame: i32, subframe: f32) -> Result<()> {
        require(self.value(scene)?, "Scene")?;
        if self.active_scene()? == scene {
            return self.evaluate_frame(frame, subframe, true);
        }
        self.writable(scene)?;
        self.edit(|e| {
            e.int(scene.key, "r.cfra", frame.into())?;
            e.floats(scene.key, "r.subframe", &[subframe])
        })
    }

    pub fn editor_animation_region_rect(&mut self, region: Handle, bounds: [f32; 4]) -> Result<()> {
        require(self.value(region)?, "ARegion")?;
        self.writable(region)?;
        self.edit(|e| {
            for (axis, value) in RECT.into_iter().zip(bounds) { e.floats(region.key, &format!("v2d.cur.{axis}"), &[value])?; }
            Ok(())
        })
    }

    pub fn editor_find_graph_area(&self, screen: Option<Handle>) -> Result<Option<Handle>> {
        for wm in self.document().ids("WM") {
            for win in wm.list("windows") {
                let screen = win.follow("workspace_hook").and_then(|hook| hook.follow("act_layout")).and_then(|layout| layout.follow("screen"))
                    .or_else(|| win.follow("screen"));
                if let Some(screen) = screen {
                    if let Some(area) = screen.list("areabase").find(|a| a.int("spacetype") == 2 && a.list("regionbase").any(|r| r.int("regiontype") == 0)) {
                        return self.handle(Key::data(screen.old(), area.old())).map(Some);
                    }
                }
            }
        }
        if let Some(screen) = screen {
            let raw = self.value(screen)?;
            if let Some(area) = raw.list("areabase").find(|a| a.int("spacetype") == 2 && a.list("regionbase").any(|r| r.int("regiontype") == 0)) {
                return self.handle(Key::data(screen.old(), area.old())).map(Some);
            }
        }
        Ok(None)
    }

    /// The areas of every window's active screen.
    pub fn editor_window_areas(&self) -> Result<Vec<Handle>> {
        let mut areas = Vec::new();
        for wm in self.document().ids("WM") {
            for win in wm.list("windows") {
                let screen = win.follow("workspace_hook").and_then(|hook| hook.follow("act_layout")).and_then(|layout| layout.follow("screen"))
                    .or_else(|| win.follow("screen"));
                if let Some(screen) = screen {
                    for area in screen.list("areabase") {
                        areas.push(self.handle(Key::data(screen.old(), area.old()))?);
                    }
                }
            }
        }
        Ok(areas)
    }

    pub fn editor_animation_window(&self, area: Handle) -> Result<Option<Handle>> {
        let raw = self.value(area)?;
        Ok(raw.list("regionbase").find(|r| r.int("regiontype") == 0)
            .map(|r| self.handle(Key::data(area.owner(), r.old()))).transpose()?)
    }

    pub fn editor_animation_region(&self, area: Handle, kind: i64) -> Result<Option<Handle>> {
        let raw = self.value(area)?;
        raw.list("regionbase").find(|r| r.int("regiontype") == kind)
            .map(|r| self.handle(Key::data(area.owner(), r.old()))).transpose()
    }

    pub fn editor_focus_channel_filter(&mut self, area: Handle, region: Handle) -> Result<()> {
        self.editor_animation_set_bits(region, "flag", 1, false)?;
        self.editor_clipboard.animation_request = Some(AnimationEditorRequest::FocusChannelFilter { area, region });
        Ok(())
    }

    pub fn editor_show_driver_panel(&mut self, pointer: Handle, property: &str, index: i32) {
        self.editor_clipboard.animation_request = Some(AnimationEditorRequest::EditDriver {
            pointer, property: property.into(), index,
        });
    }

    pub fn editor_bake_sound_picker(&mut self, area: Handle, region: Handle, properties: serde_json::Map<String, serde_json::Value>) {
        self.editor_clipboard.animation_request = Some(AnimationEditorRequest::BakeSound { area, region, properties });
    }

    pub fn editor_animation_path(&self, owner: Handle, path: &str) -> Option<(Handle, String)> {
        let (record, property) = self.resolve_record(owner, path).ok()?;
        let values = self.property_values(owner, path).ok()?;
        (!values.is_empty() && !property.is_empty()).then_some((record, property))
    }

    pub fn editor_pose_channel_visible(&self, object: Handle, pose_channel: ba_blend::Value<'_>) -> Result<bool> {
        let Some(armature) = self.ptr(object, "data")? else { return Ok(true); };
        let arm = self.value(armature)?;
        if arm.ty() != "bArmature" { return Ok(true); }
        let bone = match pose_channel.follow("bone") {
           Some(bone) => self.handle(Key::data(armature.old(), bone.old()))?,
           None => match self.find_bone(armature, pose_channel.string("name")) {
               Ok(bone) => bone,
               Err(_) => return Ok(true),
           },
       };
        Ok(pose_channel.int("drawflag") & 2 == 0
            && self.bone_visible_in_collections(bone)?)
    }

    pub fn take_animation_editor_request(&mut self) -> Option<AnimationEditorRequest> {
        self.editor_clipboard.animation_request.take()
    }

    pub fn editor_graph_local_view(&mut self, space: Handle, region: Handle, curves: &[Handle], restore: bool) -> Result<bool> {
        let raw = self.value(space)?;
        let bit = raw.int("local_view_bit");
        let entering = bit == 0;
        if entering && !curves.iter().any(|&c| self.value(c).is_ok_and(|c| c.int("flag") & 2 != 0)) {
            return Ok(false);
        }
        let bounds = if entering { region_rect(self.value(region)?) }
            else { RECT.map(|axis| raw.float(&format!("local_view_visible_region_before.{axis}"))) };
        let bit = if entering {
            let mut used = 0;
            for screen in self.document().ids("SR") {
                for area in screen.list("areabase") {
                    for s in area.list("spacedata").filter(|s| s.int("spacetype") == 2) { used |= s.int("local_view_bit"); }
                }
            }
            (0..16).map(|i| 1 << i).find(|&bit| used & bit == 0).unwrap_or(0)
        } else { bit };
        if bit == 0 { return Ok(false); }
        self.writable(space)?;
        self.edit(|e| {
            e.int(space.key, "local_view_bit", if entering { bit } else { 0 })?;
            for &curve in curves {
                let raw = e.value(curve.key)?;
                let flags = raw.int("local_view_bits");
                let next = if entering && raw.int("flag") & 2 != 0 { flags | bit } else { flags & !bit };
                if next != flags { e.int(curve.key, "local_view_bits", next)?; }
            }
            if entering {
                for (axis, val) in RECT.into_iter().zip(bounds) {
                    e.floats(space.key, &format!("local_view_visible_region_before.{axis}"), &[val])?;
                }
            }
            Ok(())
        })?;
        if !entering && restore { self.editor_animation_region_rect(region, bounds)?; }
        Ok(true)
    }

    pub fn editor_dopesheet_filter_bits(&mut self, space: Handle, mask: i64, enabled: bool) -> Result<()> {
        let raw = self.value(space)?;
        if let Some(ads) = raw.follow("ads") {
            let h = self.handle(Key::data(space.owner(), ads.old()))?;
            self.editor_animation_set_bits(h, "filterflag", mask, enabled)
        } else {
            self.editor_animation_set_bits(space, "ads.filterflag", mask, enabled)
        }
    }

    pub fn editor_selected_markers_to_action(&mut self, scene: Handle, action: Handle) -> Result<()> {
        let selected: Vec<_> = self.value(scene)?.list("markers").filter(|m| m.int("flag") & 1 != 0)
            .map(|m| (m.old(), m.string("name").to_owned(), m.int("frame"), m.int("flag"), m.ptr("camera"))).collect();
        self.writable(scene)?;
        self.writable(action)?;
        self.edit(|e| {
            for (old, name, frame, flags, camera) in selected {
                let from = Key::data(scene.owner(), old);
                let dst = e.add(action.owner(), "TimeMarker", 1)?;
                e.string(dst, "name", &name)?;
                e.int(dst, "frame", frame)?;
                e.int(dst, "flag", flags)?;
                e.ptr(dst, "camera", camera)?;
                e.push(action.key, "markers", dst)?;
                e.unlink(scene.key, "markers", from)?;
                e.delete(from)?;
            }
            Ok(())
        })
    }

    pub fn editor_replace_active_actions(&mut self, old: Handle, new: Handle, reports: &mut Vec<String>) -> Result<()> {
        let mut bindings = Vec::new();
        let mut seen = HashSet::new();
        for block in self.document().blocks() {
            if block.code[2..] != [0, 0] { continue; }
            let Some(id) = self.document().get(block.old) else { continue; };
            if id.ptr("id.lib") != 0 && id.ptr("id.override_library") == 0 { continue; }
            for data in [Some(id), id.follow("nodetree"), id.follow("compositing_node_group")].into_iter().flatten() {
                if data.ptr("id.lib") != 0 && data.ptr("id.override_library") == 0 { continue; }
                if let Some(adt) = data.follow("adt").filter(|ad| ad.ptr("action") == old.old()) {
                    let owner = if data.ty() == "bNodeTree" && data.old() != id.old() && id.ptr("nodetree") == data.old() { id.old() } else { data.old() };
                    let key = Key::data(owner, adt.old());
                    if seen.insert(key) {
                        bindings.push((key, data.id_name().to_owned()));
                    }
                }
            }
        }
        let mut failures = Vec::new();
        for (binding, name) in bindings {
            let ad = self.handle(binding)?;
            if self.value(ad)?.int("flag") & (1 << 2) != 0 || self.action_binding_set(ad, Some(new), false).is_err() { failures.push(name); }
        }
        if !failures.is_empty() { reports.push(format!("Replacing the action failed on: {}", failures.join(""))); }
        Ok(())
    }

    pub fn editor_action_clear_empty_data(&mut self, owner: Handle, adt: Handle) -> Result<()> {
        let tracks = self.collection_items(adt, "nla_tracks")?;
        self.action_binding_set(adt, None, false)?;
        for track in tracks { self.nla_track_remove(adt, track)?; }
        self.writable(owner)?;
        self.edit(|e| {
            e.ptr(owner.key, "adt", 0)?;
            e.delete(adt.key)
        })
    }

    pub fn editor_sound_to_samples(&mut self, curves: &[Handle], frame: i32, values: &[f32]) -> Result<()> {
        if curves.is_empty() { return Ok(()); }
        self.edit(|e| {
            for &curve in curves {
                let raw = e.value(curve.key)?;
                let old = [raw.ptr("bezt"), raw.ptr("fpt")];
                e.ptr(curve.key, "bezt", 0)?;
                for ptr in old.into_iter().filter(|&ptr| ptr != 0) { e.delete(Key::data(curve.owner(), ptr))?; }
                write_samples(e, curve.key, values.len(), values.iter().enumerate().map(|(i, &value)| [frame as f32 + i as f32, value]))?;
            }
            Ok(())
        })
    }

    pub fn editor_set_ghost_curves(&mut self, space: Handle, curves: &[([f32; 3], Vec<[f32; 2]>)]) -> Result<bool> {
        let raw = self.value(space)?;
        let list = if raw.field("runtime.ghost_curves").is_some() { "runtime.ghost_curves" }
            else if raw.field("ghost_curves").is_some() { "ghost_curves" }
            else { return Err(ShimError::unsupported("saved Graph Editor has no ghost curve list")); };
        let previous: Vec<_> = raw.list(list).map(|r| (r.old(), r.ptr("fpt"))).collect();
        if previous.is_empty() && curves.is_empty() { return Ok(false); }
        self.writable(space)?;
        self.edit(|e| {
            let mut order = Vec::with_capacity(curves.len());
            for &(curve, points) in &previous {
                if points != 0 { e.delete(Key::data(space.owner(), points))?; }
                e.delete(Key::data(space.owner(), curve))?;
            }
            for (color, samples) in curves {
                let key = e.add(space.owner(), "FCurve", 1)?;
                write_samples(e, key, samples.len(), samples.iter().copied())?;
                e.floats(key, "color", color)?;
                order.push(key.old);
            }
            write_list(e, space.key, list, &order)?;
            Ok(true)
        })
    }

    pub fn editor_animation_set_key_active(&mut self, curve: Handle, index: usize) -> Result<()> {
        if self.value(curve)?.field("active_keyframe_index").is_none() { return Ok(()); }
        self.writable(curve)?;
        self.edit(|e| e.int(curve.key, "active_keyframe_index", index as i64))
    }

    pub fn editor_clear_strip_channel(&mut self, strip: Handle, curve: Handle) -> Result<()> {
        self.writable(strip)?;
        self.edit(|e| {
            e.unlink(strip.key, "fcurves", curve.key)?;
            delete_fcurve(e, curve.key)
        })
    }

    pub fn editor_channel_delete_key(&mut self, curve: Handle, time: f32, remove_empty: bool) -> Result<bool> {
        let raw = self.value(curve)?;
        if raw.int("flag") & 8 != 0 || raw.follow("grp").is_some_and(|g| g.int("flag") & 4 != 0) { return Ok(false); }
        let count = raw.int("totvert").max(0) as usize;
        let key = raw.array("bezt").take(count).position(|p| (p.floats::<9>("vec")[3] - time).abs() <= 0.01);
        let Some(key) = key else { return Ok(false); };
        if remove_empty && count == 1 && raw.ptr("modifiers.first") == 0 && raw.ptr("driver") == 0 {
            self.fcurve_remove_disposable(curve)?;
        } else {
            self.fcurve_editor_delete_key(curve, key)?;
        }
        Ok(true)
    }

    pub fn editor_button_path(&self, pointer: Handle, path: &str) -> Result<(Handle, String)> {
        if self.value(pointer)?.ty() == "NlaStrip" { return Ok((pointer, path.to_owned())); }
        let owner = self.animation_owner(pointer, path)?;
        Ok((self.handle(owner.target_key)?, owner.action_path))
    }

    pub fn editor_button_driver_input(&self, owner: Handle, curve: Handle, frame: f32) -> Result<f32> {
        ba_anim::driver::Drivers::remap_input_at(self.value(owner)?, self.value(curve)?, frame)
            .map_err(|err| ShimError::unsupported(err.to_string()))
    }

    pub fn editor_button_key_insert(&mut self, pointer: Handle, path: &str, index: i32, frame: f32) -> Result<bool> {
        let ty = self.value(pointer)?.ty();
        let group = if ty == "Object" && ["location", "rotation", "scale"].into_iter().any(|term| path.contains(term)) {
            Some("Object Transforms")
        } else { None };
        self.keyframe_insert_in_group(pointer, path, index, Some(f64::from(frame)), group, true)
    }

    pub fn editor_set_active_keying_set(&mut self, scene: Handle, index: i64) -> Result<()> {
        self.writable(scene)?;
        self.edit(|e| e.int(scene.key, "active_keyingset", index))
    }
}
