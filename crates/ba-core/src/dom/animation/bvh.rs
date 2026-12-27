//! Author contiguous sampled channels in a Blender action group.

use super::*;

impl NativeEngine {
    pub fn action_channelbag_append_linear_group(
        &mut self,
        bag: Handle,
        name: &str,
        channels: &[(&str, &[(f64, Vec<f32>)])],
    ) -> Result<()> {
        self.action_channelbag_append_sampled_group(bag, name, channels, true)
    }

    pub fn action_channelbag_append_sampled_group(
        &mut self,
        bag: Handle,
        name: &str,
        channels: &[(&str, &[(f64, Vec<f32>)])],
        linear: bool,
    ) -> Result<()> {
        let value = self.value(bag)?;
        if value.ty() != "ActionChannelBag" {
            return Err(ShimError::invalid("expected an ActionChannelBag"));
        }
        self.writable(bag)?;
        let mut curves = value_addr_array(value.file(), value, "fcurve_array", "fcurve_array_num");
        let mut groups = value_addr_array(value.file(), value, "group_array", "group_array_num");
        self.edit(|edit| {
            let start = curves.len();
            let group = edit.add(bag.owner(), "bActionGroup", 1)?;
            edit.string(group, "name", name)?;
            edit.ptr(group, "channel_bag", bag.old())?;
            edit.int(group, "fcurve_range_start", start as i64)?;
            for &(path, rows) in channels {
                let Some((_, first)) = rows.first() else {
                    continue;
                };
                for component in 0..first.len() {
                    let keys: Vec<_> = rows
                        .iter()
                        .map(|(frame, row)| {
                            let mut key = KeyData::new(*frame as f32, row[component]);
                            if linear {
                                key.interpolation = 1; // BEZT_IPO_LIN
                            }
                            key
                        })
                        .collect();
                    let curve =
                        create_fcurve(edit, bag.owner(), path, component as i32, &keys)?.key;
                    edit.ptr(curve, "grp", group.old)?;
                    curves.push(curve.old);
                }
            }
            edit.int(group, "fcurve_range_length", (curves.len() - start) as i64)?;
            groups.push(group.old);
            write_ptr_array(
                edit,
                bag.owner(),
                bag.key,
                "fcurve_array",
                "fcurve_array_num",
                &curves,
            )?;
            write_ptr_array(
                edit,
                bag.owner(),
                bag.key,
                "group_array",
                "group_array_num",
                &groups,
            )
        })
    }

    /// Append several sampled channel groups to one channelbag in a single edit.
    pub fn action_channelbag_append_sampled_groups(
        &mut self,
        bag: Handle,
        groups: &[(String, Vec<(String, Vec<(f64, Vec<f32>)>)>)],
        linear: bool,
    ) -> Result<()> {
        let value = self.value(bag)?;
        if value.ty() != "ActionChannelBag" {
            return Err(ShimError::invalid("expected an ActionChannelBag"));
        }
        self.writable(bag)?;
        let mut curves = value_addr_array(value.file(), value, "fcurve_array", "fcurve_array_num");
        let mut existing = value_addr_array(value.file(), value, "group_array", "group_array_num");
        self.edit(|edit| {
            for (name, channels) in groups {
                let start = curves.len();
                let group = edit.add(bag.owner(), "bActionGroup", 1)?;
                edit.string(group, "name", name)?;
                edit.ptr(group, "channel_bag", bag.old())?;
                edit.int(group, "fcurve_range_start", curves.len() as i64)?;
                for (path, rows) in channels {
                    let Some((_, first)) = rows.first() else {
                        continue;
                    };
                    for component in 0..first.len() {
                        let keys: Vec<_> = rows
                            .iter()
                            .map(|(frame, row)| {
                                let mut key = KeyData::new(*frame as f32, row[component]);
                                if linear {
                                    key.interpolation = 1; // BEZT_IPO_LIN
                                }
                                key
                            })
                            .collect();
                        let curve =
                            create_fcurve(edit, bag.owner(), path, component as i32, &keys)?.key;
                        edit.ptr(curve, "grp", group.old)?;
                        curves.push(curve.old);
                    }
                }
                edit.int(group, "fcurve_range_length", (curves.len() - start) as i64)?;
                existing.push(group.old);
            }
            write_ptr_array(
                edit,
                bag.owner(),
                bag.key,
                "fcurve_array",
                "fcurve_array_num",
                &curves,
            )?;
            write_ptr_array(
                edit,
                bag.owner(),
                bag.key,
                "group_array",
                "group_array_num",
                &existing,
            )
        })
    }
}
