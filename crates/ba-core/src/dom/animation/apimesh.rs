use super::*;

fn bags(bag: ba_blend::Value<'_>) -> (Vec<u64>, Vec<u64>) {
    (
        value_addr_array(bag.file(), bag, "fcurve_array", "fcurve_array_num"),
        value_addr_array(bag.file(), bag, "group_array", "group_array_num"),
    )
}

fn rewrite_groups(edit: &mut Edit<'_>, bag: Key, curves: &[u64], groups: &[u64]) -> Result<()> {
    let mut start = 0;
    for &old in groups {
        let key = Key::data(bag.owner, old);
        let len = usize::try_from(read_edit_int(edit, key, "fcurve_range_length")?)
            .ok()
            .filter(|&len| len <= curves.len() - start)
            .ok_or_else(|| ShimError::invalid("invalid channel group range"))?;
        edit.int(key, "fcurve_range_start", start as i64)?;
        for &curve in &curves[start..start + len] {
            edit.ptr(Key::data(bag.owner, curve), "grp", old)?;
        }
        start += len;
    }
    for &curve in &curves[start..] {
        edit.ptr(Key::data(bag.owner, curve), "grp", 0)?;
    }
    write_ptr_array(
        edit,
        bag.owner,
        bag,
        "fcurve_array",
        "fcurve_array_num",
        curves,
    )?;
    write_ptr_array(
        edit,
        bag.owner,
        bag,
        "group_array",
        "group_array_num",
        groups,
    )
}

impl NativeEngine {
    pub(in crate::dom) fn group_new_action_curves(
        &mut self,
        bag: Handle,
        ranges: &[(String, usize)],
    ) -> Result<()> {
        let (curves, groups) = bags(self.value(bag)?);
        if !groups.is_empty() || curves.len() != ranges.iter().map(|(_, len)| len).sum::<usize>() {
            return Err(ShimError::invalid("baked groups do not cover the new action's curves"));
        }
        self.edit(|edit| {
            let mut out = Vec::with_capacity(ranges.len());
            let mut start = 0;
            for (name, count) in ranges {
                let group = edit.add(bag.owner(), "bActionGroup", 1)?;
                let name = &name[..name.floor_char_boundary(name.len().min(63))];
                edit.string(group, "name", name)?;
                edit.ptr(group, "channel_bag", bag.old())?;
                edit.int(group, "fcurve_range_start", start as i64)?;
                edit.int(group, "fcurve_range_length", *count as i64)?;
                edit.int(group, "flag", 1)?;
                for &address in &curves[start..start + count] {
                    edit.ptr(Key::data(bag.owner(), address), "grp", group.old)?;
                }
                out.push(group.old);
                start += count;
            }
            write_ptr_array(edit, bag.owner(), bag.key, "group_array", "group_array_num", &out)
        })
    }

    pub fn api_action_group_new(&mut self, h: Handle, name: &str) -> Result<Handle> {
        self.writable(h)?;
        let bag = self.value(h)?;
        if bag.ty() != "ActionChannelBag" {
            return Err(ShimError::value("expected an ActionChannelBag"));
        }
        let (_, mut groups) = bags(bag);
        let (end, name) = {
            let names: std::collections::HashSet<_> = groups
                .iter()
                .filter_map(|&old| bag.get(old))
                .map(|group| group.string("name"))
                .collect();
            let end = groups
                .last()
                .and_then(|&old| bag.get(old))
                .map_or(0, |last| {
                    last.int("fcurve_range_start") + last.int("fcurve_range_length")
                });
            if name.contains('\0') {
                return Err(ShimError::value("group name contains a NUL byte"));
            }
            let name = if name.is_empty() { "Group" } else { name };
            let name = &name[..name.floor_char_boundary(name.len().min(63))];
            (
                end,
                super::super::ids::view_layers::unique_name(&names, name),
            )
        };
        let key = self.edit(|e| {
            let group = e.add(h.owner(), "bActionGroup", 1)?;
            e.string(group, "name", &name)?;
            e.ptr(group, "channel_bag", h.old())?;
            e.int(group, "fcurve_range_start", end)?;
            e.int(group, "flag", 1)?;
            groups.push(group.old);
            write_ptr_array(
                e,
                h.owner(),
                h.key,
                "group_array",
                "group_array_num",
                &groups,
            )?;
            Ok(group)
        })?;
        self.handle(key)
    }

    pub fn api_action_group_remove(&mut self, h: Handle, group: Handle) -> Result<()> {
        self.writable(h)?;
        let record = self.value(group)?;
        let bag = self.value(h)?;
        let (mut curves, mut groups) = bags(bag);
        if group.owner() != h.owner() || !groups.contains(&group.old()) {
            return Err(ShimError::value(
                "channel group does not belong to this channel bag",
            ));
        }
        let start = record.int("fcurve_range_start") as usize;
        let len = record.int("fcurve_range_length") as usize;
        let end = groups
            .last()
            .and_then(|&old| bag.get(old))
            .map_or(0, |last| {
                (last.int("fcurve_range_start") + last.int("fcurve_range_length")) as usize
            });
        if end > curves.len() || start > end || len > end - start {
            return Err(ShimError::invalid("invalid channel group range"));
        }
        curves[start..end].rotate_left(len);
        groups.retain(|&old| old != group.old());
        self.edit(|e| {
            rewrite_groups(e, h.key, &curves, &groups)?;
            e.delete(group.key)
        })
    }

    pub(in crate::dom) fn api_fcurve_assign_group(
        &mut self,
        curve: Handle,
        group: Option<Handle>,
    ) -> Result<()> {
        // Blender's RNA setter cannot ungroup through a null PointerRNA.
        let Some(group) = group else { return Ok(()) };
        self.writable(curve)?;
        let target = self.value(group)?;
        let fcurve = self.value(curve)?;
        let original = fcurve.ptr("grp");
        if target.ty() != "bActionGroup"
            || group.owner() != curve.owner()
            || original == group.old()
        {
            return Ok(());
        }
        let Some(bag) = target.follow("channel_bag") else {
            return Ok(());
        };
        let bag_key = Key::data(group.owner(), bag.old());
        let (mut curves, mut groups) = bags(bag);
        let Some(from) = curves.iter().position(|&old| old == curve.old()) else {
            return Ok(());
        };
        let Some(to_group) = groups.iter().position(|&old| old == group.old()) else {
            return Ok(());
        };
        self.edit(|e| {
            if original != 0 && groups.contains(&original) {
                let key = Key::data(group.owner(), original);
                let len = read_edit_int(e, key, "fcurve_range_length")?;
                if len <= 1 {
                    e.int(key, "fcurve_range_length", 0)?;
                } else {
                    e.int(key, "fcurve_range_length", len - 1)?;
                }
            }
            let mut to = 0usize;
            for &old in &groups[..=to_group] {
                let key = Key::data(group.owner(), old);
                let len = usize::try_from(read_edit_int(e, key, "fcurve_range_length")?)
                    .map_err(|_| ShimError::invalid("invalid channel group range"))?;
                to = to
                    .checked_add(len)
                    .filter(|&to| to < curves.len())
                    .ok_or_else(|| ShimError::invalid("invalid channel group range"))?;
            }
            if to < from {
                curves[to..=from].rotate_right(1);
            } else {
                curves[from..=to].rotate_left(1);
            }
            let len = read_edit_int(e, group.key, "fcurve_range_length")?;
            e.int(group.key, "fcurve_range_length", len + 1)?;
            if original != 0 && groups.contains(&original) {
                let old = Key::data(group.owner(), original);
                if read_edit_int(e, old, "fcurve_range_length")? == 0 {
                    groups.retain(|&group| group != original);
                    e.delete(old)?;
                }
            }
            rewrite_groups(e, bag_key, &curves, &groups)
        })
    }
}
