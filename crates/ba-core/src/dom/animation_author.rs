use super::*;
use serde_json::{Value as Json, json};

#[path = "animation_editor_keys.rs"]
mod editor_keys;
#[path = "animation_editor_discrete.rs"]
mod discrete;
#[path = "animation_editor_context.rs"]
mod editor_context;
pub use editor_context::AnimationEditorRequest;
#[path = "animation_editor_buffers.rs"]
mod editor_buffers;
pub(in crate::dom) use editor_buffers::{DriverCopy, DriverReference, ModifierCopy, VariableCopy};
pub use editor_keys::{KeySegmentEdit, KeyValueEdit};
#[path = "animation_editor_rotation.rs"]
mod editor_rotation;
#[path = "animation_editor_filters.rs"]
mod editor_filters;
pub use editor_filters::KeyFilter;
#[path = "animation_editor_nla.rs"]
mod editor_nla;
pub use editor_nla::NlaEditTime;
#[path = "animation_editor_slots.rs"]
mod editor_slots;
#[path = "animation_editor_clipboard.rs"]
mod editor_clipboard;
pub(crate) use editor_clipboard::KeyframeClipboard;
pub use editor_clipboard::{KeyframePaste, KeyframeMerge, KeyframeOffset, KeyframeValueOffset};

pub(super) fn cycle_kind(curve: Value<'_>) -> u8 {
    let Some(modifier) = curve.list("modifiers").next() else { return 0; };
    if modifier.int("type") != 4 || modifier.int("flag") & 0b11_1001 != 0 { return 0; }
    let Some(data) = modifier.follow("data") else { return 0; };
    if data.int("before_cycles") != 0 || data.int("after_cycles") != 0 { return 0; }
    match (data.int("before_mode"), data.int("after_mode")) {
        (1, 1) => 1,
        (1 | 2, 1 | 2) => 2,
        _ => 0,
    }
}

pub(in crate::dom) fn recalculate_editor_handles(e: &mut Edit<'_>, curve: Key) -> Result<()> {
    let raw = e.value(curve)?;
    let total = raw.int("totvert").max(0) as usize;
    if total < 2 {
        return Ok(());
    }
    let layout = bez_layout(e.file)?;
    let endian = e.file.header().endian;
    let mut keys = Vec::with_capacity(total);
    for row in raw.data("bezt").unwrap_or_default().chunks_exact(layout.size).take(total) {
        let read = |axis| {
            let offset = layout.vec.offset + axis * 4usize;
            endian.f32(row[offset..offset + 4].try_into().unwrap())
        };
        let flag = |field: Option<FieldOffset>, default| {
            field.map_or(default, |f| row[f.offset + if endian == Endian::Big { f.size - 1 } else { 0 }])
        };
        let mut key = KeyData::new(read(3), read(4));
        key.handle_left = [read(0), read(1)];
        key.handle_right = [read(6), read(7)];
        key.handle_left_type = flag(layout.h1, 0);
        key.handle_right_type = flag(layout.h2, 0);
        key.f1 = flag(layout.f1, 1);
        keys.push(key);
    }
    // Handle times stay at least 0.001 away from their key, so aligned pairs keep a direction.
    for key in &mut keys {
        key.handle_left[0] = key.handle_left[0].min((key.frame - 0.001).next_down());
        key.handle_right[0] = key.handle_right[0].max((key.frame + 0.001).next_up());
    }
    let storage = Key::data(curve.owner, raw.ptr("bezt"));
    let handles = super::fcurve_handles(
        &keys, raw.int("auto_smoothing") != 0, cycle_kind(raw) != 0, raw.int("extend") == 0,
    );
    if keys.iter().zip(&handles).all(|(k, h)| [k.handle_left, k.handle_right] == *h) {
        return Ok(());
    }
    let buffer = e.bytes_mut(storage)?;
    for (i, [left, right]) in handles.into_iter().enumerate() {
        let offset = i * layout.size + layout.vec.offset;
        for (at, x) in [(0, left[0]), (1, left[1]), (6, right[0]), (7, right[1])] {
            put_f32(buffer, offset + at * 4, x, endian)?;
        }
    }
    Ok(())
}

pub(crate) const MODIFIER_TYPES: &[(&str, i64, &str, &str)] = &[
    ("GENERATOR", 1, "FMod_Generator", "Generator"),
    (
        "FNGENERATOR",
        2,
        "FMod_FunctionGenerator",
        "Built-In Function",
    ),
    ("ENVELOPE", 3, "FMod_Envelope", "Envelope"),
    ("CYCLES", 4, "FMod_Cycles", "Cycles"),
    ("NOISE", 5, "FMod_Noise", "Noise"),
    ("LIMITS", 8, "FMod_Limits", "Limits"),
    ("STEPPED", 9, "FMod_Stepped", "Stepped Interpolation"),
    ("SMOOTH", 10, "FMod_Smooth", "Smooth (Gaussian)"),
];

fn records(v: Value<'_>, name: &str) -> Vec<u64> {
    v.list(name).map(Value::old).collect()
}

pub(in crate::dom) fn write_list(e: &mut Edit<'_>, owner: Key, name: &str, items: &[u64]) -> Result<()> {
    e.ptr(
        owner,
        &format!("{name}.first"),
        items.first().copied().unwrap_or(0),
    )?;
    e.ptr(
        owner,
        &format!("{name}.last"),
        items.last().copied().unwrap_or(0),
    )?;
    for (i, &old) in items.iter().enumerate() {
        let key = Key::data(owner.owner, old);
        e.ptr(key, "prev", i.checked_sub(1).map_or(0, |i| items[i]))?;
        e.ptr(key, "next", items.get(i + 1).copied().unwrap_or(0))?;
    }
    Ok(())
}

fn require(v: Value<'_>, ty: &str) -> Result<()> {
    if v.ty() == ty {
        Ok(())
    } else {
        Err(ShimError::invalid(format!("expected {ty}")))
    }
}

fn float(v: &Json) -> Result<f32> {
    v.as_f64()
        .map(|x| x as f32)
        .filter(|x| x.is_finite())
        .ok_or_else(|| ShimError::value("expected a finite number"))
}

pub(in crate::dom) fn write_coefficients(e: &mut Edit<'_>, key: Key, old: u64, values: &[f32]) -> Result<()> {
    let endian = e.file.header().endian;
    let mut bytes = vec![0; values.len() * 4];
    for (i, &x) in values.iter().enumerate() {
        put_f32(&mut bytes, i * 4, x, endian)?;
    }
    let fresh = e.raw(key.owner, &bytes)?;
    e.ptr(key, "coefficients", fresh.old)?;
    e.int(key, "arraysize", values.len() as i64)?;
    if old != 0 {
        e.delete(Key::data(key.owner, old))?;
    }
    Ok(())
}

fn coefficients(v: Value<'_>) -> Vec<f32> {
    v.data("coefficients")
        .unwrap_or_default()
        .as_chunks::<4>()
        .0
        .iter()
        .take(v.int("arraysize").max(0) as usize)
        .map(|&x| v.header().endian.f32(x))
        .collect()
}

pub(super) fn delete_modifier(e: &mut Edit<'_>, key: Key) -> Result<()> {
    let m = e.value(key)?;
    if let Some(d) = m.follow("data") {
        let child = match d.ty() {
            "FMod_Envelope" => d.ptr("data"),
            "FMod_Generator" => d.ptr("coefficients"),
            _ => 0,
        };
        if child != 0 {
            e.delete(Key::data(key.owner, child))?;
        }
    }
    let data = m.ptr("data");
    if data != 0 && m.block(data).is_some() {
        e.delete(Key::data(key.owner, data))?;
    }
    e.delete(key)
}

fn delete_fcurve(e: &mut Edit<'_>, key: Key) -> Result<()> {
    let raw = e.value(key)?;
    let bezt = raw.ptr("bezt");
    let path = raw.ptr(fcurve_path_field(e.file)?);
    delete_curve_children(e, key.owner, key)?;
    for old in [bezt, path] {
        if old != 0 {
            e.delete(Key::data(key.owner, old))?;
        }
    }
    e.delete(key)
}

fn typed_handle(e: &NativeEngine, owner: Handle, old: u64) -> Result<Handle> {
    e.handle(Key::data(owner.owner(), old))
}

impl NativeEngine {
    pub fn fcurve_evaluate(&self, curve: Handle, frame: f32) -> Result<f32> {
        let decoded = ba_blend::rig::driver_curve(self.value(curve)?)
            .ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        if decoded.flag & (1 << 6) == 0 {
            for m in &decoded.modifiers {
                if m.flag & 9 != 0 {
                    continue;
                }
                use ba_blend::rig::ModifierData;
                match &m.data {
                    ModifierData::Unsupported(kind) => {
                        return Err(ShimError::unsupported(format!("F-Curve modifier {kind}")));
                    }
                    _ => {}
                }
            }
        }
        ba_anim::fcurve::evaluate(&decoded, frame)
            .map_err(|error| ShimError::value(error.to_string()))
    }

    pub fn fmodifier_new(&mut self, parent: Handle, kind: &str) -> Result<Handle> {
        let v = self.value(parent)?;
        if !matches!(v.ty(), "FCurve" | "NlaStrip") {
            return Err(ShimError::invalid("expected FCurve or NlaStrip"));
        }
        let &(_, id, ty, label) = MODIFIER_TYPES
            .iter()
            .find(|item| item.0 == kind)
            .ok_or_else(|| {
                if kind == "NULL" {
                    ShimError::unsupported("F-Curve modifier 'NULL'")
                } else {
                    ShimError::rna_type(format!(
                        "FCurveModifiers.new(): error with argument 1, \"type\" -  enum {kind:?} not found in ('NULL', 'GENERATOR', 'FNGENERATOR', 'ENVELOPE', 'CYCLES', 'NOISE', 'LIMITS', 'STEPPED', 'SMOOTH')"
                    ))
                }
            })?;
        let is_curve = v.ty() == "FCurve";
        let first = v.list("modifiers").next().is_none();
        let name = available_name(label, v.list("modifiers").map(|m| m.string("name")));
        self.writable(parent)?;
        let key = self.edit(|e| {
            let m = e.add(parent.owner(), "FModifier", 1)?;
            let d = e.add(parent.owner(), ty, 1)?;
            e.ptr(m, "data", d.old)?;
            if is_curve {
                e.ptr(m, "curve", parent.old())?;
            }
            e.int(m, "type", id)?;
            e.int(m, "ui_expand_flag", 1)?;
            e.int(
                m,
                "flag",
                if matches!(id, 4 | 10) && !first { 1 } else { 0 } | if first { 4 } else { 0 },
            )?;
            e.floats(m, "influence", &[1.0])?;
            e.string(m, "name", &name)?;
            match id {
                1 => {
                    e.int(d, "poly_order", 1)?;
                    write_coefficients(e, d, 0, &[0.0, 1.0])?;
                }
                2 => {
                    e.floats(d, "amplitude", &[1.0])?;
                    e.floats(d, "phase_multiplier", &[1.0])?;
                }
                3 => {
                    e.floats(d, "min", &[-1.0])?;
                    e.floats(d, "max", &[1.0])?;
                }
                4 => {
                    e.int(d, "before_mode", 1)?;
                    e.int(d, "after_mode", 1)?;
                }
                5 => {
                    for (field, x) in [
                        ("size", 1.0),
                        ("strength", 1.0),
                        ("phase", 1.0),
                        ("roughness", 0.5),
                        ("lacunarity", 2.0),
                    ] {
                        e.floats(d, field, &[x])?;
                    }
                }
                9 => e.floats(d, "step_size", &[2.0])?,
                10 => {
                    e.floats(d, "sigma", &[0.33])?;
                    e.int(d, "filter_width", 6)?;
                }
                _ => {}
            }
            e.push(parent.key, "modifiers", m)?;
            Ok(m)
        })?;
        // The new blocks are readable once the edit above has been applied.
        if is_curve && id == 4 && first {
            self.edit(|e| recalculate_editor_handles(e, parent.key))?;
        }
        self.handle(key)
    }

    pub fn editor_activate_fmodifier(&mut self, parent: Handle, active: Handle) -> Result<()> {
        let mods = self.collection_items(parent,"modifiers")?;
        self.edit(|e| {
            for m in mods {
                let flags = e.value(m.key)?.int("flag");
                let next = (flags & !(1<<2)) | if m == active { 1<<2 } else { 0 };
                if flags != next { e.int(m.key,"flag",next)?; }
            }
            Ok(())
        })
    }

    pub fn editor_reveal_fcurve(&mut self, curve: Handle, select: bool) -> Result<()> {
        let raw = self.value(curve)?;
        let flag = raw.int("flag");
        let group = raw.follow("grp").filter(|g| g.int("flag") & (1<<5) != 0)
            .map(|g| (Key::data(curve.owner(),g.old()),g.int("flag")));
        if flag & 1 != 0 && group.is_none() { return Ok(()); }
        self.writable(curve)?;
        self.edit(|e| {
            if flag & 1 == 0 {
                e.int(curve.key,"flag", (flag | 1) & !2 | if select { 2 } else { 0 })?;
            }
            if let Some((group,flag)) = group { e.int(group,"flag",flag & !(1<<5))?; }
            Ok(())
        })
    }

    pub fn fmodifier_remove(&mut self, parent: Handle, item: Handle) -> Result<()> {
        let v = self.value(parent)?;
        let is_curve = v.ty() == "FCurve";
        let cycle = if is_curve { cycle_kind(v) } else { 0 };
        let mut order = records(v, "modifiers");
        let index = order
            .iter()
            .position(|&old| item.owner() == parent.owner() && old == item.old())
            .ok_or_else(|| ShimError::value("modifier is not in this stack"))?;
        order.remove(index);
        self.writable(parent)?;
        self.transaction(|engine| {
        engine.edit(|e| {
            e.unlink(parent.key, "modifiers", item.key)?;
            if let Some(&first) = order.first() {
                let first = Key::data(parent.owner(), first);
                if matches!(read_edit_int(e, first, "type")?, 4 | 10) {
                    let flag = read_edit_int(e, first, "flag")?;
                    e.int(first, "flag", flag & !1)?;
                }
            }
            delete_modifier(e, item.key)
        })?;
        // The new stack is readable once the edit above has been applied.
        if is_curve && cycle_kind(engine.value(parent)?) != cycle {
            engine.editor_recalculate_handles(parent)?;
        }
        Ok(())
        })
    }

    pub(crate) fn fmodifier_generator_get(
        &self,
        modifier: Handle,
        path: &str,
    ) -> Result<Option<Json>> {
        let Some(d) = self
            .value(modifier)?
            .follow("data")
            .filter(|v| v.ty() == "FMod_Generator")
        else {
            return Ok(None);
        };
        Ok(Some(match path {
            "poly_order" => json!(d.int("poly_order")),
            "mode" => json!(if d.int("mode") == 0 {
                "POLYNOMIAL"
            } else {
                "POLYNOMIAL_FACTORISED"
            }),
            "coefficients" => json!(coefficients(d)),
            _ => return Ok(None),
        }))
    }

    pub(crate) fn fmodifier_generator_set(
        &mut self,
        modifier: Handle,
        path: &str,
        v: &Json,
    ) -> Result<bool> {
        let Some(d) = self
            .value(modifier)?
            .follow("data")
            .filter(|v| v.ty() == "FMod_Generator")
        else {
            return Ok(false);
        };
        let (mut mode, mut order) = (d.int("mode"), d.int("poly_order"));
        let mut values = coefficients(d);
        match path {
            "mode" => {
                mode = match v.as_str() {
                    Some("POLYNOMIAL") => 0,
                    Some("POLYNOMIAL_FACTORISED") => 1,
                    _ => return Err(ShimError::value("invalid Generator mode")),
                }
            }
            "poly_order" => {
                order = v
                    .as_i64()
                    .ok_or_else(|| ShimError::value("expected an integer order"))?
                    .clamp(1, 100)
            }
            "coefficients" => {
                let array = v
                    .as_array()
                    .filter(|a| a.len() == values.len())
                    .ok_or_else(|| {
                        ShimError::value(format!("expected {} coefficients", values.len()))
                    })?;
                values = array.iter().map(float).collect::<Result<_>>()?;
            }
            _ => return Ok(false),
        }
        let count = if mode == 1 { 2 * order } else { order + 1 };
        values.resize(count as usize, 0.0);
        let key = Key::data(modifier.owner(), d.old());
        let old = d.ptr("coefficients");
        self.edit(|e| {
            e.int(key, "mode", mode)?;
            e.int(key, "poly_order", order)?;
            write_coefficients(e, key, old, &values)
        })?;
        Ok(true)
    }

    pub fn fmodifier_envelope_point(
        &mut self,
        modifier: Handle,
        op: &str,
        index: usize,
        field: &str,
        x: Option<f32>,
    ) -> Result<Json> {
        let d = self
            .value(modifier)?
            .follow("data")
            .filter(|v| v.ty() == "FMod_Envelope")
            .ok_or_else(|| ShimError::invalid("expected an envelope modifier"))?;
        let mut points: Vec<_> = d
            .array("data")
            .take(d.int("totvert").max(0) as usize)
            .map(|v| [v.float("time"), v.float("min"), v.float("max")])
            .collect();
        if op == "len" {
            return Ok(json!(points.len()));
        }
        let order = match field {
            "frame" => 0,
            "min" => 1,
            "max" => 2,
            "" => 0,
            _ => return Err(ShimError::value("invalid envelope point property")),
        };
        if op == "get" {
            return points
                .get(index)
                .map(|p| json!(p[order]))
                .ok_or_else(|| ShimError::range("envelope point index"));
        }
        let finite = || {
            x.filter(|x| x.is_finite())
                .ok_or_else(|| ShimError::value("expected a finite envelope coordinate"))
        };
        let result = match op {
            "add" => {
                let t = finite()?;
                let i = points.partition_point(|p| p[0] < t - 0.0001);
                if points.get(i).is_some_and(|p| (p[0] - t).abs() < 0.0001) {
                    return Ok(json!(i));
                }
                points.insert(i, [t, -1.0, 1.0]);
                i
            }
            "remove" if index < points.len() => {
                points.remove(index);
                index
            }
            "set" if index < points.len() => {
                let value = finite()?;
                if order == 0
                    && (index > 0 && points[index - 1][0] >= value
                        || points.get(index + 1).is_some_and(|next| next[0] <= value))
                {
                    return Err(ShimError::value(
                        "envelope points must remain in frame order",
                    ));
                }
                points[index][order] = value;
                index
            }
            _ => return Err(ShimError::range("envelope point index")),
        };
        self.writable(modifier)?;
        let key = Key::data(modifier.owner(), d.old());
        let old = d.ptr("data");
        self.edit(|e| {
            let data = if points.is_empty() {
                0
            } else {
                let dna = e.file.dna();
                let layout = dna
                    .find("FCM_EnvelopeData")
                    .ok_or_else(|| ShimError::unsupported("missing FCM_EnvelopeData"))?;
                let offsets = ["time", "min", "max"]
                    .map(|name| dna.field(layout, name).map_or(0, |f| f.offset));
                let size = dna
                    .structure(layout)
                    .ok_or_else(|| ShimError::invalid("invalid envelope SDNA"))?
                    .size;
                let endian = e.file.header().endian;
                let data = e.add(key.owner, "FCM_EnvelopeData", points.len())?;
                let bytes = e.bytes_mut(data)?;
                for (i, point) in points.iter().enumerate() {
                    for (&offset, &x) in offsets.iter().zip(point) {
                        put_f32(bytes, i * size + offset, x, endian)?;
                    }
                }
                data.old
            };
            e.int(key, "totvert", points.len() as i64)?;
            e.ptr(key, "data", data)?;
            if old != 0 {
                e.delete(Key::data(key.owner, old))?;
            }
            Ok(())
        })?;
        Ok(json!(result))
    }
}

const SLOT_TYPES: &[(&str, &str)] = &[
    ("OBJECT", "OB"),
    ("MESH", "ME"),
    ("ARMATURE", "AR"),
    ("KEY", "KE"),
    ("CAMERA", "CA"),
    ("LIGHT", "LA"),
    ("SCENE", "SC"),
    ("MATERIAL", "MA"),
    ("WORLD", "WO"),
    ("NODETREE", "NT"),
    ("COLLECTION", "GR"),
    ("CURVE", "CU"),
    ("CURVES", "CV"),
    ("LATTICE", "LT"),
    ("METABALL", "MB"),
    ("VOLUME", "VO"),
    ("POINTCLOUD", "PT"),
    ("GREASEPENCIL", "GP"),
    ("SPEAKER", "SK"),
    ("LIGHT_PROBE", "LP"),
    ("TEXTURE", "TE"),
    ("IMAGE", "IM"),
    ("UNSPECIFIED", "XX"),
];

fn slot_code(kind: &str) -> Result<&'static str> {
    SLOT_TYPES
        .iter()
        .find(|entry| entry.0 == kind)
        .map(|entry| entry.1)
        .ok_or_else(|| ShimError::value(format!("invalid action slot ID type {kind}")))
}

fn idtype(code: &str) -> i64 {
    if code == "XX" {
        0
    } else {
        i64::from(u16::from_le_bytes(code.as_bytes().try_into().unwrap()))
    }
}

fn slot_suitable(slot: Value<'_>, owner: Value<'_>) -> bool {
    let owner_type = owner.string("id.name").get(..2);
    slot.int("idtype") == 0 || owner_type.is_some_and(|code| slot.int("idtype") == idtype(code))
}

fn choose_slot<'a>(action: Value<'a>, owner: Value<'a>, previous: &str) -> Option<Value<'a>> {
    let suitable = || {
        action
            .pointers("slot_array")
            .filter_map(|old| action.get(old))
            .filter(|s| slot_suitable(*s, owner))
    };
    let field = slot_name_field(action.file());
    if !previous.is_empty()
        && let Some(slot) = suitable().find(|s| s.string(field) == previous)
    {
        return Some(slot);
    }
    let name = owner.id_name();
    if let Some(slot) = suitable().find(|s| s.string(field).get(2..) == Some(name)) {
        return Some(slot);
    }
    let mut iter = suitable();
    let one = iter.next()?;
    iter.next().is_none().then_some(one)
}

pub(in crate::dom) fn slot_identifier_field(v: Value<'_>) -> Option<&'static str> {
    ["last_slot_identifier", "action_slot_name", "slot_name"]
        .into_iter()
        .find(|field| v.field(field).is_some())
}

fn slot_identifier(v: Value<'_>) -> &str {
    slot_identifier_field(v).map_or("", |field| v.string(field))
}

fn write_slot(e: &mut Edit<'_>, key: Key, slot: Option<(i64, String)>) -> Result<()> {
    let v = e.value(key).ok();
    let field = match v.map(|v| v.ty()) {
        Some("AnimData") if has_field(e.file, "AnimData", "slot_handle") => "slot_handle",
        _ => "action_slot_handle",
    };
    let handle = slot.as_ref().map_or(0, |s| s.0);
    e.int(key, field, handle)?;
    if let Some((_, identifier)) = slot
        && let Some(field) = v.and_then(slot_identifier_field)
    {
        e.string(key, field, &identifier)?;
    }
    Ok(())
}

pub(super) fn action_users(e: &mut Edit<'_>, old: u64, delta: i64) -> Result<()> {
    if old == 0 {
        return Ok(());
    }
    let action = Key::id(old);
    let users = read_edit_int(e, action, "id.us")?;
    let minimum = i64::from(read_edit_int(e, action, "id.flag")? & 512 != 0);
    e.int(action, "id.us", (users + delta).max(minimum))
}

fn delete_ptr_array(e: &mut Edit<'_>, owner: u64, value: Value<'_>, field: &str) -> Result<()> {
    let old = value.ptr(field);
    if old != 0 {
        e.delete(Key::data(owner, old))?;
    }
    Ok(())
}

fn delete_channelbag(
    e: &mut Edit<'_>,
    owner: u64,
    bag: Value<'_>,
    legacy_curves: &HashSet<u64>,
) -> Result<()> {
    for old in bag.pointers("fcurve_array") {
        if legacy_curves.contains(&old) {
            update_legacy_groups_on_unlink(e, owner, old)?;
            e.unlink(Key::id(owner), "curves", Key::data(owner, old))?;
        }
        delete_fcurve(e, Key::data(owner, old))?;
    }
    for old in bag.pointers("group_array") {
        e.delete(Key::data(owner, old))?;
    }
    delete_ptr_array(e, owner, bag, "fcurve_array")?;
    delete_ptr_array(e, owner, bag, "group_array")?;
    e.delete(Key::data(owner, bag.old()))
}

fn remove_action_topology(
    e: &mut Edit<'_>,
    action: Value<'_>,
    layer: Value<'_>,
    strip: Option<Value<'_>>,
) -> Result<()> {
    let owner = action.old();
    let layer_key = Key::data(owner, layer.old());
    let action_key = Key::id(owner);
    let removed: Vec<_> = if let Some(strip) = strip {
        vec![strip]
    } else {
        layer
            .pointers("strip_array")
            .filter_map(|old| action.get(old))
            .collect()
    };
    let removed_data: HashSet<_> = removed.iter().map(|s| s.int("data_index")).collect();
    let data = value_addr_array(
        action.file(),
        action,
        "strip_keyframe_data_array",
        "strip_keyframe_data_array_num",
    );
    let legacy_curves = action.list("curves").map(Value::old).collect();
    let retained_strips = action
        .pointers("layer_array")
        .filter_map(|old| action.get(old))
        .flat_map(|l| l.pointers("strip_array"))
        .filter_map(|old| action.get(old))
        .filter(|s| !removed.iter().any(|r| r.old() == s.old()))
        .collect::<Vec<_>>();
    let mut retained_data = Vec::with_capacity(data.len());
    let mut remapped = Vec::with_capacity(data.len());
    for (index, &old) in data.iter().enumerate() {
        if removed_data.contains(&(index as i64))
            && !retained_strips
                .iter()
                .any(|s| s.int("data_index") == index as i64)
        {
            let d = action
                .get(old)
                .ok_or_else(|| ShimError::missing("missing action keyframe data"))?;
            for bag in d.pointers("channelbag_array").filter_map(|old| d.get(old)) {
                delete_channelbag(e, owner, bag, &legacy_curves)?;
            }
            delete_ptr_array(e, owner, d, "channelbag_array")?;
            e.delete(Key::data(owner, old))?;
            remapped.push(None);
        } else {
            remapped.push(Some(retained_data.len()));
            retained_data.push(old);
        }
    }
    for s in retained_strips {
        let index = s.int("data_index");
        if let Some(Some(new)) = remapped.get(index as usize)
            && index != *new as i64
        {
            e.int(Key::data(owner, s.old()), "data_index", *new as i64)?;
        }
    }
    if data != retained_data {
        write_ptr_array(
            e,
            owner,
            action_key,
            "strip_keyframe_data_array",
            "strip_keyframe_data_array_num",
            &retained_data,
        )?;
    }
    for s in removed {
        e.delete(Key::data(owner, s.old()))?;
    }
    if let Some(strip) = strip {
        let remaining = layer
            .pointers("strip_array")
            .filter(|&old| old != strip.old())
            .collect::<Vec<_>>();
        write_ptr_array(
            e,
            owner,
            layer_key,
            "strip_array",
            "strip_array_num",
            &remaining,
        )?;
    } else {
        let remaining = action
            .pointers("layer_array")
            .filter(|&old| old != layer.old())
            .collect::<Vec<_>>();
        write_ptr_array(
            e,
            owner,
            action_key,
            "layer_array",
            "layer_array_num",
            &remaining,
        )?;
        if action.field("layer_active_index").is_some() {
            let old = action.int("layer_active_index");
            let removed = action
                .pointers("layer_array")
                .position(|addr| addr == layer.old())
                .unwrap() as i64;
            let new = if remaining.is_empty() {
                -1
            } else if old >= removed {
                (old - 1).clamp(0, remaining.len() as i64 - 1)
            } else {
                old
            };
            e.int(action_key, "layer_active_index", new)?;
        }
        delete_ptr_array(e, owner, layer, "strip_array")?;
        e.delete(layer_key)?;
    }
    Ok(())
}

fn strip_data(strip: Value<'_>, action: Value<'_>) -> Option<u64> {
    let i = usize::try_from(strip.int("data_index")).ok()?;
    action.pointers("strip_keyframe_data_array").nth(i)
}

impl NativeEngine {
    pub fn action_slot_new(&mut self, action: Handle, kind: &str, name: &str) -> Result<Handle> {
        let code = slot_code(kind)?;
        let v = self.value(action)?;
        require(v, "bAction")?;
        let mut slots = value_addr_array(v.file(), v, "slot_array", "slot_array_num");
        let field = slot_name_field(v.file());
        let identifier = available_name(
            &format!("{code}{}", if name.is_empty() { "Slot" } else { name }),
            slots
                .iter()
                .filter_map(|&old| v.get(old))
                .map(|s| s.string(field)),
        );
        let last = v.int("last_slot_handle").max(0x37627bf5);
        let handle = slots
            .iter()
            .filter_map(|&old| v.get(old))
            .map(|s| s.int("handle"))
            .fold(last, i64::max)
            .checked_add(1)
            .filter(|v| *v <= i32::MAX as i64)
            .ok_or_else(|| ShimError::range("action slot handle overflow"))?;
        let flags = if has_field(v.file(), "ActionSlot", "slot_flags") {
            "slot_flags"
        } else {
            "flag"
        };
        self.writable(action)?;
        let slot = self.edit(|e| {
            let s = e.add(action.old(), "ActionSlot", 1)?;
            write_text_field(e, action.old(), s, "ActionSlot", field, &identifier)?;
            e.int(s, "idtype", idtype(code))?;
            e.int(s, "handle", handle)?;
            e.int(s, flags, 1)?;
            e.int(action.key, "last_slot_handle", handle)?;
            slots.push(s.old);
            write_ptr_array(
                e,
                action.old(),
                action.key,
                "slot_array",
                "slot_array_num",
                &slots,
            )?;
            Ok(s)
        })?;
        self.handle(slot)
    }

    pub fn action_layer_new(&mut self, action: Handle, name: &str) -> Result<Handle> {
        let v = self.value(action)?;
        require(v, "bAction")?;
        if v.int("layer_array_num") != 0 {
            return Err(ShimError::value(
                "An Action may not have more than one layer",
            ));
        }
        self.writable(action)?;
        let layer = self.edit(|e| {
            let l = e.add(action.old(), "ActionLayer", 1)?;
            write_text_field(
                e,
                action.old(),
                l,
                "ActionLayer",
                "name",
                if name.is_empty() { "Layer" } else { name },
            )?;
            e.floats(l, "influence", &[1.0])?;
            e.int(l, "layer_flags", 1)?;
            write_ptr_array(
                e,
                action.old(),
                action.key,
                "layer_array",
                "layer_array_num",
                &[l.old],
            )?;
            e.int(action.key, "layer_active_index", 0)?;
            Ok(l)
        })?;
        self.handle(layer)
    }

    pub fn action_strip_new(&mut self, layer: Handle, kind: &str) -> Result<Handle> {
        if kind != "KEYFRAME" {
            return Err(ShimError::rna_type(format!(
                "ActionStrips.new(): error with keyword argument \"type\" -  enum {kind:?} not found in ('KEYFRAME')"
            )));
        }
        let v = self.value(layer)?;
        require(v, "ActionLayer")?;
        if v.int("strip_array_num") != 0 {
            return Err(ShimError::value(
                "An Action layer may not have more than one strip",
            ));
        }
        let action = self
            .document()
            .get(layer.owner())
            .ok_or_else(|| ShimError::missing("missing Action"))?;
        let mut data = value_addr_array(
            action.file(),
            action,
            "strip_keyframe_data_array",
            "strip_keyframe_data_array_num",
        );
        self.writable(layer)?;
        let s = self.edit(|e| {
            let s = e.add(layer.owner(), "ActionStrip", 1)?;
            let d = e.add(layer.owner(), "ActionStripKeyframeData", 1)?;
            e.int(s, "data_index", data.len() as i64)?;
            e.floats(s, "frame_start", &[DEFAULT_FRAME_START])?;
            e.floats(s, "frame_end", &[DEFAULT_FRAME_END])?;
            data.push(d.old);
            write_ptr_array(
                e,
                layer.owner(),
                Key::id(layer.owner()),
                "strip_keyframe_data_array",
                "strip_keyframe_data_array_num",
                &data,
            )?;
            write_ptr_array(
                e,
                layer.owner(),
                layer.key,
                "strip_array",
                "strip_array_num",
                &[s.old],
            )?;
            Ok(s)
        })?;
        self.handle(s)
    }

    pub fn action_slot_remove(&mut self, action: Handle, slot: Handle) -> Result<()> {
        let a = self.value(action)?;
        let s = self.value(slot)?;
        if slot.owner() != action.old() || !a.pointers("slot_array").any(|old| old == slot.old()) {
            return Err(ShimError::value("slot is not part of this Action"));
        }
        self.writable(action)?;
        let handle = s.int("handle");
        self.edit(|e| {
            let a = e.value(action.key)?;
            let legacy_curves = a.list("curves").map(Value::old).collect();
            for data in a
                .pointers("strip_keyframe_data_array")
                .filter_map(|old| a.get(old))
            {
                let mut bags = Vec::new();
                let mut changed = false;
                for old in data.pointers("channelbag_array") {
                    let bag = data
                        .get(old)
                        .ok_or_else(|| ShimError::missing("missing action channelbag"))?;
                    if bag.int("slot_handle") == handle {
                        delete_channelbag(e, action.old(), bag, &legacy_curves)?;
                        changed = true;
                    } else {
                        bags.push(old);
                    }
                }
                if changed {
                    write_ptr_array(
                        e,
                        action.old(),
                        Key::data(action.old(), data.old()),
                        "channelbag_array",
                        "channelbag_array_num",
                        &bags,
                    )?;
                }
            }
            let slots = a
                .pointers("slot_array")
                .filter(|&old| old != slot.old())
                .collect::<Vec<_>>();
            write_ptr_array(
                e,
                action.old(),
                action.key,
                "slot_array",
                "slot_array_num",
                &slots,
            )?;
            e.delete(slot.key)
        })
    }

    pub fn action_layer_remove(&mut self, action: Handle, layer: Handle) -> Result<()> {
        let a = self.value(action)?;
        self.value(layer)?;
        if layer.owner() != action.old() || !a.pointers("layer_array").any(|old| old == layer.old())
        {
            return Err(ShimError::value("layer is not part of this Action"));
        }
        self.writable(action)?;
        self.edit(|e| {
            let (a, l) = (e.value(action.key)?, e.value(layer.key)?);
            remove_action_topology(e, a, l, None)
        })
    }

    pub fn action_strip_remove(&mut self, layer: Handle, strip: Handle) -> Result<()> {
        let l = self.value(layer)?;
        self.value(strip)?;
        if strip.owner() != layer.owner()
            || !l.pointers("strip_array").any(|old| old == strip.old())
        {
            return Err(ShimError::value("strip is not part of this layer"));
        }
        self.writable(layer)?;
        self.edit(|e| {
            let (a, l, s) = (
                e.value(Key::id(layer.owner()))?,
                e.value(layer.key)?,
                e.value(strip.key)?,
            );
            remove_action_topology(e, a, l, Some(s))
        })
    }

    pub fn action_channelbag_remove(&mut self, strip: Handle, bag: Handle) -> Result<()> {
        let v = self.value(strip)?;
        let a = self
            .document()
            .get(strip.owner())
            .ok_or_else(|| ShimError::missing("missing Action"))?;
        let data = strip_data(v, a)
            .and_then(|old| a.get(old))
            .ok_or_else(|| ShimError::invalid("Action strip has no keyframe data"))?;
        self.value(bag)?;
        if bag.owner() != strip.owner()
            || !data
                .pointers("channelbag_array")
                .any(|old| old == bag.old())
        {
            return Err(ShimError::value("channelbag is not part of this strip"));
        }
        let data_key = Key::data(strip.owner(), data.old());
        let bags = data
            .pointers("channelbag_array")
            .filter(|&old| old != bag.old())
            .collect::<Vec<_>>();
        self.writable(strip)?;
        self.edit(|e| {
            write_ptr_array(
                e,
                strip.owner(),
                data_key,
                "channelbag_array",
                "channelbag_array_num",
                &bags,
            )?;
            let b = e.value(bag.key)?;
            let legacy_curves = e
                .value(Key::id(strip.owner()))?
                .list("curves")
                .map(Value::old)
                .collect();
            delete_channelbag(e, strip.owner(), b, &legacy_curves)
        })
    }

    pub fn action_channelbag(
        &mut self,
        strip: Handle,
        slot: Handle,
        ensure: bool,
    ) -> Result<Option<Handle>> {
        let v = self.value(strip)?;
        require(v, "ActionStrip")?;
        let handle = self.value(slot)?.int("handle");
        let action = self
            .document()
            .get(strip.owner())
            .ok_or_else(|| ShimError::missing("missing Action"))?;
        if slot.owner() != strip.owner()
            || !action.pointers("slot_array").any(|old| old == slot.old())
        {
            return Err(ShimError::value("slot is not part of this Action"));
        }
        let data = strip_data(v, action)
            .and_then(|old| action.get(old))
            .ok_or_else(|| ShimError::invalid("Action strip has no keyframe data"))?;
        let mut bags = value_addr_array(
            data.file(),
            data,
            "channelbag_array",
            "channelbag_array_num",
        );
        if let Some(old) = bags.iter().copied().find(|&old| {
            data.get(old)
                .is_some_and(|b| b.int("slot_handle") == handle)
        }) {
            return typed_handle(self, strip, old).map(Some);
        }
        if !ensure {
            return Ok(None);
        }
        self.writable(strip)?;
        let d = Key::data(strip.owner(), data.old());
        let bag = self.edit(|e| {
            let b = e.add(strip.owner(), "ActionChannelBag", 1)?;
            e.int(b, "slot_handle", handle)?;
            bags.push(b.old);
            write_ptr_array(
                e,
                strip.owner(),
                d,
                "channelbag_array",
                "channelbag_array_num",
                &bags,
            )?;
            Ok(b)
        })?;
        self.handle(bag).map(Some)
    }

    pub fn action_channelbag_fcurve_new(
        &mut self,
        bag: Handle,
        path: &str,
        index: i32,
        group: Option<&str>,
    ) -> Result<Handle> {
        let v = self.value(bag)?;
        require(v, "ActionChannelBag")?;
        if path.is_empty() || path.contains('\0') || index < 0 {
            return Err(ShimError::value("invalid F-Curve data path or index"));
        }
        let mut curves = value_addr_array(v.file(), v, "fcurve_array", "fcurve_array_num");
        let field = fcurve_path_field(v.file())?;
        if curves
            .iter()
            .filter_map(|&old| v.get(old))
            .any(|c| c.string(field) == path && c.int("array_index") == i64::from(index))
        {
            return Err(ShimError::value(
                "F-Curve already exists for this path and index",
            ));
        }
        let group = group.filter(|name| !name.is_empty());
        if group.is_some_and(|name| name.contains('\0')) {
            return Err(ShimError::value("group name contains a NUL byte"));
        }
        self.writable(bag)?;
        let key = self.edit(|e| {
            let fc = create_fcurve(e, bag.owner(), path, index, &[])?.key;
            if let Some(name) = group {
                let name = &name[..name.floor_char_boundary(name.len().min(63))];
                let at = extend_channel_group(e, bag.key, curves.len(), std::iter::once(fc.old), name)?;
                curves.insert(at, fc.old);
            } else {
                curves.push(fc.old);
            }
            write_ptr_array(
                e,
                bag.owner(),
                bag.key,
                "fcurve_array",
                "fcurve_array_num",
                &curves,
            )?;
            Ok(fc)
        })?;
        self.handle(key)
    }

    pub fn action_editor_ungroup_curve(&mut self, curve: Handle) -> Result<()> {
        let record = self.value(curve)?;
        let Some(group) = record.follow("grp") else { return Ok(()); };
        let bag_field = if group.field("channelbag").is_some() { "channelbag" } else { "channel_bag" };
        let bag = group.follow(bag_field).ok_or_else(|| ShimError::unsupported("ungrouping legacy action F-Curves"))?;
        let bag_key = Key::data(curve.owner(), bag.old());
        let group_key = Key::data(curve.owner(), group.old());
        let mut curves = value_addr_array(bag.file(), bag, "fcurve_array", "fcurve_array_num");
        let position = curves.iter().position(|&old| old == curve.old()).ok_or_else(|| ShimError::missing("channel group F-Curve"))?;
        let len = group.int("fcurve_range_length") - 1;
        curves[position..].rotate_left(1);
        self.writable(curve)?;
        self.edit(|e| {
            let groups = value_addr_array(e.file, e.value(bag_key)?, "group_array", "group_array_num");
            e.ptr(curve.key, "grp", 0)?;
            e.int(group_key, "fcurve_range_length", len)?;
            let mut start = 0;
            for &old in &groups {
                let key = Key::data(curve.owner(), old);
                e.int(key, "fcurve_range_start", start)?;
                start += read_edit_int(e, key, "fcurve_range_length")?;
            }
            if len == 0 {
                let mut groups = groups;
                groups.retain(|&old| old != group_key.old);
                write_ptr_array(e, curve.owner(), bag_key, "group_array", "group_array_num", &groups)?;
                e.delete(group_key)?;
            }
            write_ptr_array(e, curve.owner(), bag_key, "fcurve_array", "fcurve_array_num", &curves)
        })
    }

    pub fn action_editor_remove_empty_group(&mut self, group: Handle) -> Result<()> {
        let value = self.value(group)?;
        if value.int("fcurve_range_length") != 0 { return Ok(()); }
        let bag_field = if value.field("channelbag").is_some() { "channelbag" } else { "channel_bag" };
        let Some(bag) = value.follow(bag_field) else { return Ok(()); };
        let mut groups = value_addr_array(bag.file(), bag, "group_array", "group_array_num");
        groups.retain(|&old| old != group.old());
        let bag_key = Key::data(group.owner(), bag.old());
        self.writable(group)?;
        self.edit(|e| {
            write_ptr_array(e, group.owner(), bag_key, "group_array", "group_array_num", &groups)?;
            e.delete(group.key)
        })
    }

    pub fn animation_channel_select(&mut self, channel: Handle, selected: bool) -> Result<()> {
        let value = self.value(channel)?;
        let (flag, clear_active) = match value.ty() {
            "bActionGroup" => (1, 2),
            "NlaTrack" => (2, 1),
            "AnimData" => (1 << 14, 1 << 15),
            "ActionSlot" => return self.set_bool(channel, "select", selected),
            "FCurve" => return self.graph_editor_set_curve_selected(channel, selected, selected && value.int("flag") & 4 != 0),
            _ => return Err(ShimError::invalid("expected an animation channel")),
        };
        let flags = value.int("flag");
        let new = flags & !(flag | clear_active) | if selected { flag } else { 0 };
        if new == flags { return Ok(()); }
        self.writable(channel)?;
        self.edit(|e| e.int(channel.key, "flag", new))
    }

    pub fn action_channelbag_fcurve_remove(&mut self, bag: Handle, fc: Handle) -> Result<()> {
        let v = self.value(bag)?;
        require(v, "ActionChannelBag")?;
        let mut curves = value_addr_array(v.file(), v, "fcurve_array", "fcurve_array_num");
        let index = curves
            .iter()
            .position(|&old| fc.owner() == bag.owner() && old == fc.old())
            .ok_or_else(|| ShimError::value("F-Curve is not part of this channelbag"))?;
        curves.remove(index);
        self.writable(bag)?;
        self.edit(|e| {
            update_channel_bag_groups(e, bag.key, bag.owner(), index)?;
            write_ptr_array(
                e,
                bag.owner(),
                bag.key,
                "fcurve_array",
                "fcurve_array_num",
                &curves,
            )?;
            let action = e.value(Key::id(bag.owner()))?;
            if action.list("curves").any(|c| c.old() == fc.old()) {
                update_legacy_groups_on_unlink(e, bag.owner(), fc.old())?;
                e.unlink(Key::id(bag.owner()), "curves", fc.key)?;
            }
            delete_fcurve(e, fc.key)
        })
    }

    pub fn action_binding_get(&self, binding: Handle, slot: bool) -> Result<Option<Handle>> {
        let v = animation_binding(self.value(binding)?)?;
        let (action_field, slot_field) = animation_binding_fields(v)?;
        let Some(a) = v.follow(action_field).filter(|a| a.ty() == "bAction") else {
            return Ok(None);
        };
        if !slot {
            return self.handle(Key::id(a.old())).map(Some);
        }
        let number = v.int(slot_field);
        a.pointers("slot_array")
            .filter_map(|old| a.get(old))
            .find(|s| s.int("handle") == number)
            .map(|s| self.handle(Key::data(a.old(), s.old())))
            .transpose()
    }

    pub fn action_binding_set(
        &mut self,
        binding: Handle,
        target: Option<Handle>,
        is_slot: bool,
    ) -> Result<()> {
        let v = animation_binding(self.value(binding)?)?;
        let key = Key::data(binding.owner(), v.old());
        let (action_field, _) = animation_binding_fields(v)?;
        let previous = v.ptr(action_field);
        let owner = self
            .document()
            .get(binding.owner())
            .ok_or_else(|| ShimError::missing("missing animation owner"))?;
        let action = if is_slot {
            v.follow(action_field)
        } else {
            target.map(|h| self.value(h)).transpose()?
        };
        let (address, slot) = if let Some(action) = action {
            require(action, "bAction")?;
            let slot = if !is_slot {
                choose_slot(action, owner, slot_identifier(v))
            } else if let Some(target) = target {
                let slot = self.value(target)?;
                if target.owner() != action.old()
                    || !action.pointers("slot_array").any(|old| old == target.old())
                    || !slot_suitable(slot, owner)
                {
                    return Err(ShimError::value(
                        "slot is not suitable for this action and owner",
                    ));
                }
                Some(slot)
            } else {
                None
            };
            (
                action.old(),
                slot.map(|s| {
                    (
                        s.int("handle"),
                        s.string(slot_name_field(s.file())).to_owned(),
                    )
                }),
            )
        } else {
            if is_slot && target.is_some() {
                return Err(ShimError::value(
                    "assign an action before assigning its slot",
                ));
            }
            (0, None)
        };
        self.writable(binding)?;
        self.edit(|e| {
            if previous != address {
                action_users(e, previous, -1)?;
                action_users(e, address, 1)?;
            }
            e.ptr(key, action_field, address)?;
            write_slot(e, key, slot)
        })
    }
}

fn animation_binding(v: Value<'_>) -> Result<Value<'_>> {
    if v.ty() == "bConstraint" {
        return v
            .follow("data")
            .filter(|data| data.ty() == "bActionConstraint")
            .ok_or_else(|| ShimError::value("expected an Action constraint"));
    }
    Ok(v)
}

fn animation_binding_fields(v: Value<'_>) -> Result<(&'static str, &'static str)> {
    match v.ty() {
        "AnimData" => Ok((
            "action",
            if v.field("slot_handle").is_some() {
                "slot_handle"
            } else {
                "action_slot_handle"
            },
        )),
        "NlaStrip" | "bActionConstraint" => Ok(("act", "action_slot_handle")),
        _ => Err(ShimError::invalid(
            "expected AnimData, NlaStrip, or Action constraint",
        )),
    }
}

fn delete_strip(e: &mut Edit<'_>, key: Key) -> Result<()> {
    for old in records(e.value(key)?, "strips") {
        delete_strip(e, Key::data(key.owner, old))?;
    }
    delete_strip_record(e, key)
}

fn delete_strip_record(e: &mut Edit<'_>, key: Key) -> Result<()> {
    let v = e.value(key)?;
    let action = v.ptr("act");
    for old in records(v, "fcurves") {
        delete_fcurve(e, Key::data(key.owner, old))?;
    }
    for old in records(v, "modifiers") {
        delete_modifier(e, Key::data(key.owner, old))?;
    }
    action_users(e, action, -1)?;
    e.delete(key)
}

fn strip_curve<'a>(v: Value<'a>, path: &str) -> Option<Value<'a>> {
    let field = fcurve_path_field(v.file()).ok()?;
    v.list("fcurves")
        .find(|c| c.int("array_index") == 0 && c.string(field) == path)
}

fn strip_control(path: &str) -> Result<i64> {
    match path {
        "influence" => Ok(1 << 5),
        "strip_time" => Ok(1 << 6),
        _ => Err(ShimError::value(
            "an NLA strip only animates influence and strip_time",
        )),
    }
}

impl NativeEngine {
    pub fn nla_track_new(&mut self, adt: Handle, previous: Option<Handle>) -> Result<Handle> {
        let v = self.value(adt)?;
        require(v, "AnimData")?;
        let mut order = records(v, "nla_tracks");
        let mut at = if let Some(previous) = previous {
            order
                .iter()
                .position(|&old| previous.owner() == adt.owner() && old == previous.old())
                .map(|i| i + 1)
                .ok_or_else(|| {
                    ShimError::value("previous track is not part of this animation data")
                })?
        } else {
            order.len()
        };
        const LOCAL_OVERRIDE_TRACK: i64 = 1 << 16;
        if self.document().get(adt.owner()).is_some_and(|id| id.ptr("id.override_library") != 0) {
            if let Some(first_local) = v.list("nla_tracks").position(|track| track.int("flag") & LOCAL_OVERRIDE_TRACK != 0) {
                at = at.max(first_local);
            }
        }
        let name = available_name("NlaTrack", v.list("nla_tracks").map(|t| t.string("name")));
        self.writable(adt)?;
        let track = self.edit(|e| {
            let t = e.add(adt.owner(), "NlaTrack", 1)?;
            e.string(t, "name", &name)?;
            for &old in &order {
                let key = Key::data(adt.owner(), old);
                let flag = read_edit_int(e, key, "flag")?;
                if flag & 1 != 0 {
                    e.int(key, "flag", flag & !1)?;
                }
            }
            e.int(t, "flag", 3 | LOCAL_OVERRIDE_TRACK)?;
            e.int(t, "index", at as i64)?;
            order.insert(at, t.old);
            write_list(e, adt.key, "nla_tracks", &order)?;
            Ok(t)
        })?;
        self.handle(track)
    }

    pub fn nla_track_remove(&mut self, adt: Handle, track: Handle) -> Result<()> {
        let v = self.value(adt)?;
        require(v, "AnimData")?;
        if track.owner() != adt.owner() || !v.list("nla_tracks").any(|t| t.old() == track.old()) {
            return Err(ShimError::value("track is not part of this animation data"));
        }
        if v.int("flag") & 4 != 0 {
            return Err(ShimError::value(
                "exit NLA tweak mode before removing tracks",
            ));
        }
        let flags = v.int("flag");
        let solo = self.value(track)?.int("flag") & 8 != 0;
        let strips = records(self.value(track)?, "strips");
        self.writable(adt)?;
        self.edit(|e| {
            for old in strips {
                delete_strip(e, Key::data(adt.owner(), old))?;
            }
            e.unlink(adt.key, "nla_tracks", track.key)?;
            if solo {
                e.int(adt.key, "flag", flags & !1)?;
            }
            e.delete(track.key)
        })
    }

    pub fn nla_track_solo(&mut self, track: Handle, solo: bool) -> Result<()> {
        let v = self.value(track)?;
        let adt = v
            .file()
            .get(track.owner())
            .and_then(|id| id.follow("adt"))
            .ok_or_else(|| ShimError::missing("missing NLA animation data"))?;
        let flag = adt.int("flag");
        let adt_key = Key::data(track.owner(), adt.old());
        let states = adt
            .list("nla_tracks")
            .map(|t| (t.old(), t.int("flag")))
            .collect::<Vec<_>>();
        let any_solo = solo
            || states
                .iter()
                .any(|&(old, bits)| old != track.old() && bits & 8 != 0);
        self.edit(|e| {
            for (old, bits) in states {
                let set = if old == track.old() {
                    if solo { bits | 8 } else { bits & !8 }
                } else if solo {
                    bits & !8
                } else {
                    bits
                };
                if set != bits {
                    e.int(Key::data(track.owner(), old), "flag", set)?;
                }
            }
            e.int(adt_key, "flag", if any_solo { flag | 1 } else { flag & !1 })
        })
    }

    /// The track and clip a new Speaker starts with (`BKE_nla_add_soundstrip`): ten frames from
    /// `start`, as a speaker without a sound gives.
    pub fn nla_sound_track_new(&mut self, adt: Handle, start: f32) -> Result<()> {
        let track = self.nla_track_new(adt, None)?;
        self.edit(|e| {
            e.string(track.key, "name", "SoundTrack")?;
            let strip = e.add(track.owner(), "NlaStrip", 1)?;
            e.string(strip, "name", "NLA Strip")?;
            // Selected, a sound clip, extrapolating nothing.
            e.int(strip, "flag", 2)?;
            e.int(strip, "type", 3)?;
            e.int(strip, "extendmode", 2)?;
            for (field, value) in [("start", start), ("end", start + 10.0), ("repeat", 1.0), ("scale", 1.0)] {
                e.floats(strip, field, &[value])?;
            }
            write_list(e, track.key, "strips", &[strip.old])
        })
    }

    pub fn nla_strip_new(
        &mut self,
        track: Handle,
        name: &str,
        start: i32,
        action: Handle,
    ) -> Result<Handle> {
        self.nla_strip_try_new(track, name, start, action)?
            .ok_or_else(|| ShimError::value("NLA strip overlaps another strip in this track"))
    }

    pub fn nla_strip_try_new(&mut self, track: Handle, name: &str, start: i32, action: Handle) -> Result<Option<Handle>> {
        self.nla_clip_try_new(track, name, Some(start as f32), action)
    }

    fn nla_clip_try_new(&mut self, track: Handle, name: &str, start: Option<f32>, action: Handle) -> Result<Option<Handle>> {
        let v = self.value(track)?;
        require(v, "NlaTrack")?;
        let a = self.value(action)?;
        require(a, "bAction")?;
        let id = self
            .document()
            .get(track.owner())
            .ok_or_else(|| ShimError::missing("missing NLA owner"))?;
        // The track belongs to the ID or to its embedded node tree.
        let (owner, adt) = [Some(id), id.follow("nodetree")]
            .into_iter()
            .flatten()
            .find_map(|owner| {
                let adt = owner.follow("adt")?;
                adt.list("nla_tracks")
                    .any(|t| t.old() == track.old())
                    .then_some((owner, adt))
            })
            .ok_or_else(|| ShimError::missing("missing NLA animation data"))?;
        let slot = if start.is_none() {
            let (_, field) = animation_binding_fields(adt)?;
            a.pointers("slot_array").filter_map(|old| a.get(old)).find(|s| s.int("handle") == adt.int(field))
        } else {
            choose_slot(a, owner, slot_identifier(adt))
        };
        let identifier_field = if has_field(a.file(), "NlaStrip", "last_slot_identifier") {
            "last_slot_identifier"
        } else {
            "action_slot_name"
        };
        let number = slot.map_or(0, |s| s.int("handle"));
        let identifier = slot
            .map_or("", |s| s.string(slot_name_field(a.file())))
            .to_owned();
        let parsed =
            ba_blend::rig::action(a).ok_or_else(|| ShimError::invalid("invalid action"))?;
        let (begin, end) = if a.int("flag") & (1 << 12) != 0 {
            (parsed.frame_start, parsed.frame_end)
        } else {
            let range = parsed
                .layers
                .iter()
                .flat_map(|l| &l.strips)
                .flat_map(|s| &s.channelbags)
                .filter(|bag| i64::from(bag.slot_handle) == number)
                .flat_map(|b| &b.fcurves)
                .chain(parsed.fcurves.iter())
                .flat_map(|c| c.keyframes.iter().map(|k| k.frame))
                .fold(None::<(f32, f32)>, |range, t| {
                    Some(range.map_or((t, t), |(lo, hi)| (lo.min(t), hi.max(t))))
                });
            range.unwrap_or((0.0, 0.0))
        };
        let end = if end <= begin { begin + 1.0 } else { end };
        let stop = start.map_or(end, |start| start + end - begin);
        let start = start.unwrap_or(begin);
        let mut order = Vec::new();
        let mut at = 0;
        for other in v.list("strips") {
            if start < other.float("end") && stop > other.float("start") {
                return Ok(None);
            }
            if other.float("start") < start {
                at += 1;
            }
            order.push(other.old());
        }
        let name = available_name(
            if name.is_empty() { a.id_name() } else { name },
            adt.list("nla_tracks")
                .flat_map(|t| t.list("strips"))
                .map(|s| s.string("name")),
        );
        let mut flag = 2;
        if a.int("flag") & (1 << 12) == 0 {
            flag |= 1 << 9;
        }
        if a.int("flag") & (1 << 13) != 0 {
            flag |= 1 << 7;
        }
        self.writable(track)?;
        let strip = self.edit(|e| {
            let s = e.add(track.owner(), "NlaStrip", 1)?;
            e.string(s, "name", &name)?;
            e.int(s, "flag", flag)?;
            e.ptr(s, "act", action.old())?;
            e.int(s, "action_slot_handle", number)?;
            e.string(s, identifier_field, &identifier)?;
            for (field, value) in [
                ("start", start),
                ("end", stop),
                ("actstart", begin),
                ("actend", end),
                ("repeat", 1.0),
                ("scale", 1.0),
            ] {
                e.floats(s, field, &[value])?;
            }
            action_users(e, action.old(), 1)?;
            order.insert(at, s.old);
            write_list(e, track.key, "strips", &order)?;
            Ok(s)
        })?;
        self.handle(strip).map(Some)
    }

    pub fn nla_push_active_action(&mut self, ad: Handle, action: Handle) -> Result<()> {
        let raw = self.value(ad)?;
        let influence = raw.float("act_influence");
        let blend = raw.int("act_blendmode");
        let extend = raw.int("act_extendmode");
        let action_name = self.value(action)?.id_name().to_owned();
        let owner = self.document().get(ad.owner()).ok_or_else(|| ShimError::missing("NLA owner"))?;
        let library_override = owner.ptr("id.override_library") != 0;
        let last = self.collection_items(ad, "nla_tracks")?.last().copied();
        let mut strip = None;
        if let Some(track) = last {
            let flags = self.value(track)?.int("flag");
            if flags & (1 << 4) == 0 && (!library_override || flags & (1 << 16) != 0) {
                strip = self.nla_clip_try_new(track, "", None, action)?;
            }
        }
        let strip = if let Some(strip) = strip {
            strip
        } else {
            let track = self.nla_track_new(ad, last)?;
            self.edit(|e| {
                e.string(track.key, "name", &action_name)?;
                if library_override { e.int(track.key, "flag", 3 | (1 << 16))?; }
                Ok(())
            })?;
            self.nla_clip_try_new(track, "", None, action)?
                .ok_or_else(|| ShimError::invalid("new NLA track already overlaps the action range"))?
        };
        let mut strips = Vec::new();
        for track in self.collection_items(ad, "nla_tracks")? {
            strips.extend(self.collection_items(track, "strips")?);
        }
        self.edit(|e| {
            for candidate in strips {
                let flags = e.value(candidate.key)?.int("flag");
                let next = (flags & !1) | i64::from(candidate == strip);
                if flags != next { e.int(candidate.key, "flag", next)?; }
            }
            e.floats(strip.key, "influence", &[influence])?;
            e.int(strip.key, "blendmode", blend)?;
            e.int(strip.key, "extendmode", extend)
        })?;
        if influence < 1. {
            let raw = self.value(strip)?;
            let flags = raw.int("flag") | (1 << 5);
            let mut key = KeyData::new(raw.float("start"), influence);
            key.handle_left = [0.; 2];
            key.handle_right = [0.; 2];
            key.f1 = 0;
            key.f2 = 0;
            key.f3 = 0;
            self.edit(|e| {
                let curve = create_fcurve(e, strip.owner(), "influence", 0, &[key])?.key;
                e.int(curve, "flag", 3)?;
                e.int(strip.key, "flag", flags)?;
                e.push(strip.key, "fcurves", curve)
            })?;
        }
        self.action_binding_set(ad, None, false)
    }

    pub fn nla_unlink_active_action(&mut self, ad: Handle, force_delete: bool) -> Result<()> {
        let Some(action) = self.action_binding_get(ad, false)? else { return Ok(()); };
        if force_delete {
            self.set_bool(action, "use_fake_user", false)?;
            for track in self.collection_items(ad, "nla_tracks")? {
                if !self.value(track)?.string("name").contains("[Action Stash]") { continue; }
                for strip in self.collection_items(track, "strips")? {
                    let raw = self.value(strip)?;
                    if raw.ptr("act") == action.old() {
                        self.nla_strip_remove(track, strip)?;
                    }
                }
                if self.value(track)?.ptr("strips.first") == 0 {
                    self.nla_track_remove(ad, track)?;
                }
            }
        }
        if self.value(ad)?.int("flag") & (1 << 2) != 0 {
            self.nla_tweak(ad, false, false)
        } else {
            self.action_binding_set(ad, None, false)
        }
    }

    pub fn nla_strip_move_track(
        &mut self,
        from: Handle,
        to: Handle,
        strip: Handle,
    ) -> Result<bool> {
        let source = self.value(from)?;
        let target = self.value(to)?;
        require(source, "NlaTrack")?;
        require(target, "NlaTrack")?;
        if from == to || from.owner() != to.owner() || strip.owner() != from.owner()
            || !source.list("strips").any(|r| r.old() == strip.old())
        {
            return Err(ShimError::value("incompatible NLA track move"));
        }
        let point = self.value(strip)?;
        let (start, end) = (point.float("start"), point.float("end"));
        if target.int("flag") & (1 << 4) != 0 || target.list("strips").any(|r| {
            start < r.float("end") && end > r.float("start")
        }) {
            return Ok(false);
        }
        self.writable(from)?;
        self.writable(to)?;
        let insert_before = target.list("strips").find(|r| r.float("start") >= end).map(|r| r.old());
        self.edit(|e| {
            e.unlink(from.key, "strips", strip.key)?;
            let mut rows = records(e.value(to.key)?, "strips");
            let at = insert_before.and_then(|old| rows.iter().position(|&r| r == old)).unwrap_or(rows.len());
            rows.insert(at, strip.old());
            write_list(e, to.key, "strips", &rows)
        })?;
        Ok(true)
    }

    pub fn nla_strip_remove(&mut self, track: Handle, strip: Handle) -> Result<()> {
        let v = self.value(track)?;
        require(v, "NlaTrack")?;
        if strip.owner() != track.owner() || !v.list("strips").any(|s| s.old() == strip.old()) {
            return Err(ShimError::value("strip is not part of this NLA track"));
        }
        if v.int("flag") & (1 << 10) != 0 {
            return Err(ShimError::value(
                "exit NLA tweak mode before removing the strip",
            ));
        }
        self.writable(track)?;
        self.edit(|e| {
            e.unlink(track.key, "strips", strip.key)?;
            delete_strip(e, strip.key)
        })
    }

    pub fn nla_control_curve(&mut self, strip: Handle, path: &str, enable: bool) -> Result<Handle> {
        let mask = strip_control(path)?;
        let v = self.value(strip)?;
        require(v, "NlaStrip")?;
        let flag = v.int("flag");
        let start = v.float("start");
        let value = v.float(path);
        let existing = strip_curve(v, path).map(Value::old);
        self.writable(strip)?;
        let key = self.edit(|e| {
            e.int(
                strip.key,
                "flag",
                if enable { flag | mask } else { flag & !mask },
            )?;
            if let Some(old) = existing {
                return Ok(Key::data(strip.owner(), old));
            }
            let key = if path == "influence" && enable {
                create_fcurve(e, strip.owner(), path, 0, &[KeyData::new(start, value)])?.key
            } else {
                create_fcurve(e, strip.owner(), path, 0, &[])?.key
            };
            e.push(strip.key, "fcurves", key)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn nla_control_remove(&mut self, strip: Handle, fc: Handle) -> Result<()> {
        let v = self.value(strip)?;
        let raw = self.value(fc)?;
        let path = raw.string(fcurve_path_field(raw.file())?);
        let mask = strip_control(path)?;
        if fc.owner() != strip.owner() || !v.list("fcurves").any(|c| c.old() == fc.old()) {
            return Err(ShimError::value("F-Curve is not part of this NLA strip"));
        }
        self.writable(strip)?;
        let flag = v.int("flag");
        self.edit(|e| {
            e.int(strip.key, "flag", flag & !mask)?;
            e.unlink(strip.key, "fcurves", fc.key)?;
            delete_fcurve(e, fc.key)
        })
    }

    pub(super) fn nla_control_key(&mut self, strip: Handle, path: &str, frame: f32) -> Result<()> {
        let value = self.value(strip)?.float(path);
        let curve = self.nla_control_curve(strip, path, true)?;
        self.fcurve_insert_key(curve, frame, value).map(|_| ())
    }

    pub(crate) fn nla_strip_set(&mut self, strip: Handle, path: &str, arg: &Json) -> Result<bool> {
        let v = self.value(strip)?;
        if path == "use_animated_influence" || path == "use_animated_time" {
            let on = arg
                .as_bool()
                .ok_or_else(|| ShimError::value("expected a boolean"))?;
            let control = if path == "use_animated_influence" {
                "influence"
            } else {
                "strip_time"
            };
            if on {
                self.nla_control_curve(strip, control, true)?;
            } else {
                let flag = v.int("flag") & !strip_control(control)?;
                self.edit(|e| e.int(strip.key, "flag", flag))?;
            }
            return Ok(true);
        }
        if path == "use_auto_blend" {
            let on = arg
                .as_bool()
                .ok_or_else(|| ShimError::value("expected a boolean"))?;
            let mut row = NlaBlendRow::read(v);
            row.flags = (row.flags & !NLA_AUTO_BLEND) | if on { NLA_AUTO_BLEND } else { 0 };
            self.edit(|e| {
                e.int(strip.key, "flag", row.flags)?;
                if on {
                    update_nla_blends(e, strip.owner(), row)
                } else {
                    e.floats(strip.key, "blendin", &[0.0])?;
                    e.floats(strip.key, "blendout", &[0.0])
                }
            })?;
            return Ok(true);
        }
        let field = match path {
            "repeat" => "repeat",
            "scale" => "scale",
            "action_frame_start" => "actstart",
            "action_frame_end" => "actend",
            "blend_in" => "blendin",
            "blend_out" => "blendout",
            "frame_start" | "frame_start_raw" | "frame_start_ui" => "start",
            "frame_end" | "frame_end_raw" | "frame_end_ui" => "end",
            _ => return Ok(false),
        };
        let mut x = float(arg)?;
        let start = v.float("start");
        let end = v.float("end");
        let lower = v
            .follow("prev")
            .map_or(DEFAULT_FRAME_START, |s| s.float("end"));
        let upper = v
            .follow("next")
            .map_or(DEFAULT_FRAME_END, |s| s.float("start"));
        let mut extra = None;
        match path {
            "frame_start_ui" => {
                x = x.clamp(lower, (upper - (end - start)).max(lower));
                extra = Some(("end", x + end - start));
            }
            "frame_end_ui" => {
                x = x.clamp((start + 0.1).min(upper), upper);
                let len = (v.float("actend") - v.float("actstart")).max(0.0001);
                let scale = v.float("scale").max(0.0001);
                extra = if v.float("repeat") == 1.0 {
                    Some(("actend", v.float("actstart") + (x - start) / scale))
                } else {
                    Some(("repeat", (x - start) / (len * scale)))
                };
            }
            "frame_start" | "frame_end" => x = x.clamp(lower.min(upper), upper),
            "blend_in" => x = x.clamp(0.0, (end - start - v.float("blendout")).max(0.0)),
            "blend_out" => x = x.clamp(0.0, (end - start - v.float("blendin")).max(0.0)),
            "repeat" | "scale" | "action_frame_start" | "action_frame_end" => {
                let mut a = v.float("actstart");
                let mut b = v.float("actend");
                let mut repeat = v.float("repeat");
                let mut scale = v.float("scale");
                match field {
                    "repeat" => {
                        x = x.clamp(0.01, 1000.0);
                        repeat = x;
                    }
                    "scale" => {
                        x = x.clamp(0.0001, 1000.0);
                        scale = x;
                    }
                    "actstart" => {
                        x = x.min(b);
                        a = x;
                    }
                    _ => {
                        x = x.max(a);
                        b = x;
                    }
                }
                let length = if b > a { b - a } else { 1.0 };
                let new_end = start + length * repeat * scale;
                if new_end > upper {
                    return Err(ShimError::value("NLA strip would overlap the next strip"));
                }
                extra = Some(("end", new_end));
            }
            _ => {}
        }
        let mut row = NlaBlendRow::read(v);
        for (field, value) in std::iter::once((field, x)).chain(extra) {
            match field {
                "start" => row.start = value,
                "end" => row.end = value,
                _ => {}
            }
        }
        self.edit(|e| {
            e.floats(strip.key, field, &[x])?;
            if let Some((field, value)) = extra {
                e.floats(strip.key, field, &[value])?;
            }
            if !matches!(field, "blendin" | "blendout") {
                if row.flags & NLA_AUTO_BLEND != 0 {
                    update_nla_blends(e, strip.owner(), row)?;
                } else {
                    row.write_blend(e, strip.owner(), row.blend)?;
                }
            }
            Ok(())
        })?;
        Ok(true)
    }
}

const NLA_AUTO_BLEND: i64 = 1 << 10;

#[derive(Clone, Copy)]
struct NlaBlendRow {
    old: u64,
    start: f32,
    end: f32,
    blend: [f32; 2],
    flags: i64,
    transition: bool,
}

impl NlaBlendRow {
    fn read(row: Value<'_>) -> Self {
        Self {
            old: row.old(),
            start: row.float("start"),
            end: row.float("end"),
            blend: [row.float("blendin"), row.float("blendout")],
            flags: row.int("flag"),
            transition: row.int("type") == 1,
        }
    }

    fn write_blend(self, e: &mut Edit<'_>, owner: u64, mut blend: [f32; 2]) -> Result<()> {
        let len = (self.end - self.start).max(0.);
        blend[0] = blend[0].clamp(0., (len - blend[1]).max(0.));
        blend[1] = blend[1].clamp(0., len - blend[0]);
        let key = Key::data(owner, self.old);
        for (i, field) in ["blendin", "blendout"].into_iter().enumerate() {
            if blend[i] != self.blend[i] { e.floats(key, field, &[blend[i]])?; }
        }
        Ok(())
    }
}

fn nla_connected(end: f32, start: f32) -> bool {
    (end - start).abs() < f32::EPSILON
}

fn nla_overlaps(strip: NlaBlendRow, rows: &[NlaBlendRow]) -> [Option<f32>; 2] {
    let mut ends = [None; 2];
    for (i, row) in rows.iter().enumerate() {
        if row.start <= strip.start && row.end >= strip.end { return [None; 2]; }
        if row.end < strip.start { continue; }
        if row.start > strip.end { break; }
        if row.end > strip.start && row.end < strip.end
            && rows.get(i + 1).is_none_or(|next| !nla_connected(row.end, next.start))
        {
            ends[0] = Some(row.end);
        }
        if row.start < strip.end && row.start > strip.start
            && (i == 0 || !nla_connected(rows[i - 1].end, row.start))
        {
            ends[1] = Some(row.start);
        }
    }
    ends
}

fn update_nla_blends(e: &mut Edit<'_>, owner: u64, changed: NlaBlendRow) -> Result<()> {
    let Some(ad) = e.value(Key::id(owner))?.follow("adt") else { return Ok(()); };
    let mut tracks: Vec<_> = ad.list("nla_tracks").map(|track| {
        let rows = track.list("strips").map(|strip| {
            if strip.old() == changed.old { changed } else { NlaBlendRow::read(strip) }
        }).collect::<Vec<_>>();
        (track.old(), rows)
    }).collect();
    let multi_track = tracks.len() > 1;
    for i in 0..tracks.len() {
        let (track, rows) = &mut tracks[i];
        let mut removed = false;
        let mut j = 0;
        while j < rows.len() {
            let row = rows[j];
            if row.transition {
                let start = j.checked_sub(1).map(|p| rows[p].end);
                let end = rows.get(j + 1).map(|s| s.start);
                if let (Some(start), Some(end)) = (start, end) && start < end {
                    let key = Key::data(owner, row.old);
                    if start != row.start { e.floats(key, "start", &[start])?; }
                    if end != row.end { e.floats(key, "end", &[end])?; }
                    rows[j].start = start;
                    rows[j].end = end;
                } else {
                    delete_strip(e, Key::data(owner, row.old))?;
                    rows.remove(j);
                    removed = true;
                    continue;
                }
            }
            j += 1;
        }
        if removed {
            let order: Vec<_> = rows.iter().map(|row| row.old).collect();
            write_list(e, Key::data(owner, *track), "strips", &order)?;
        }
        let rows = &tracks[i].1;
        for (j, &row) in rows.iter().enumerate() {
            let mut blend = row.blend;
            if multi_track && row.flags & NLA_AUTO_BLEND != 0 {
                let prev = i.checked_sub(1).map_or([None; 2], |k| nla_overlaps(row, &tracks[k].1));
                let next = tracks.get(i + 1).map_or([None; 2], |(_, rows)| nla_overlaps(row, rows));
                blend[0] = if j > 0 && nla_connected(rows[j - 1].end, row.start) { 0. }
                    else { prev[0].or(next[0]).map_or(0., |end| end - row.start) };
                blend[1] = if rows.get(j + 1).is_some_and(|next| nla_connected(row.end, next.start)) { 0. }
                    else { prev[1].or(next[1]).map_or(0., |start| row.end - start) };
            }
            row.write_blend(e, owner, blend)?;
        }
    }
    Ok(())
}

fn bone_collection_list(file: &Blend<'_>) -> &'static str {
    if has_field(file, "bArmature", "collections_legacy") {
        "collections_legacy"
    } else {
        "collections"
    }
}

fn bone_collections(arm: Value<'_>) -> Vec<u64> {
    if arm.ptr("collection_array") != 0 {
        value_addr_array(arm.file(), arm, "collection_array", "collection_array_num")
    } else {
        records(arm, bone_collection_list(arm.file()))
    }
}

fn collection_hierarchy(arm: Value<'_>, all: &[u64]) -> Result<Vec<Vec<u64>>> {
    let roots = arm.int("collection_root_count").max(0) as usize;
    let mut groups = Vec::with_capacity(all.len() + 1);
    groups.push(
        all.get(..roots)
            .ok_or_else(|| ShimError::invalid("invalid bone collection root count"))?
            .to_vec(),
    );
    for &old in all {
        let c = arm
            .get(old)
            .ok_or_else(|| ShimError::missing("bone collection"))?;
        let first = c.int("child_index").max(0) as usize;
        let count = c.int("child_count").max(0) as usize;
        groups.push(if count == 0 {
            Vec::new()
        } else {
            all.get(first..first.saturating_add(count))
                .ok_or_else(|| ShimError::invalid("invalid bone collection children"))?
                .to_vec()
        });
    }
    Ok(groups)
}

fn write_bone_collections(
    e: &mut Edit<'_>,
    arm: Key,
    roots: &[u64],
    children: &std::collections::HashMap<u64, Vec<u64>>,
) -> Result<()> {
    let mut all = roots.to_vec();
    let mut cursor = 0;
    let mut seen = HashSet::new();
    while cursor < all.len() {
        let old = all[cursor];
        if !seen.insert(old) {
            return Err(ShimError::value("cycle in bone collection hierarchy"));
        }
        let key = Key::data(arm.owner, old);
        let items = children.get(&old).map_or(&[][..], Vec::as_slice);
        e.int(
            key,
            "child_index",
            if items.is_empty() {
                0
            } else {
                all.len() as i64
            },
        )?;
        e.int(key, "child_count", items.len() as i64)?;
        all.extend_from_slice(items);
        cursor += 1;
    }
    // Blender's serialized representation uses the legacy list, not the runtime pointer array.
    let old_array = read_edit_ptr(e, arm, "collection_array")?;
    if old_array != 0 {
        e.ptr(arm, "collection_array", 0)?;
        e.delete(Key::data(arm.owner, old_array))?;
    }
    e.int(arm, "collection_array_num", all.len() as i64)?;
    e.int(arm, "collection_root_count", roots.len() as i64)?;
    let field = bone_collection_list(e.file);
    write_list(e, arm, field, &all)
}

type CollectionChildren = std::collections::HashMap<u64, Vec<u64>>;

fn collection_tree(arm: Value<'_>) -> Result<(Vec<u64>, CollectionChildren)> {
    let all = bone_collections(arm);
    let groups = collection_hierarchy(arm, &all)?;
    let mut groups = groups.into_iter();
    let roots = groups.next().unwrap_or_default();
    Ok((roots, all.into_iter().zip(groups).collect()))
}

impl NativeEngine {
    pub fn bone_collection_items(&self, h: Handle, key: &str) -> Result<Vec<Handle>> {
        let v = self.value(h)?;
        let arm = self
            .document()
            .get(h.owner())
            .filter(|v| v.ty() == "bArmature")
            .ok_or_else(|| ShimError::invalid("expected an armature"))?;
        let all = bone_collections(arm);
        let addresses = match (v.ty(), key) {
            ("bArmature", "collections") => all
                .iter()
                .copied()
                .take(arm.int("collection_root_count").max(0) as usize)
                .collect(),
            ("bArmature", "collections_all") => all,
            ("Bone", "collections") => all
                .into_iter()
                .filter(|&old| {
                    arm.get(old)
                        .is_some_and(|c| c.list("bones").any(|m| m.ptr("bone") == h.old()))
                })
                .collect(),
            ("BoneCollection", "bones") => v
                .list("bones")
                .map(|m| m.ptr("bone"))
                .filter(|&bone| bone != 0)
                .collect(),
            ("BoneCollection", "children") => {
                let first = v.int("child_index").max(0) as usize;
                let count = v.int("child_count").max(0) as usize;
                all.into_iter().skip(first).take(count).collect()
            }
            _ => return Err(ShimError::invalid("invalid bone collection access")),
        };
        addresses
            .into_iter()
            .map(|old| typed_handle(self, h, old))
            .collect()
    }

    pub fn active_bone_collection(&self, arm: Handle) -> Result<Option<Handle>> {
        let value = self.value(arm)?;
        let name = value.string("active_collection_name");
        Ok(self.bone_collection_items(arm, "collections_all")?.into_iter().find(|&c| {
            self.value(c).is_ok_and(|v| v.string("name") == name)
        }))
    }

    pub fn set_active_bone_collection(
        &mut self,
        arm: Handle,
        collection: Option<Handle>,
    ) -> Result<()> {
        self.writable(arm)?;
        let name = match collection {
            Some(c) if c.owner() == arm.old() && self.value(c)?.ty() == "BoneCollection" => {
                self.value(c)?.string("name").to_owned()
            }
            None => String::new(),
            Some(_) => return Err(ShimError::value("collection belongs to another armature")),
        };
        self.edit(|edit| edit.string(arm.key, "active_collection_name", &name))
    }

    pub fn bone_visible_in_collections(&self, bone: Handle) -> Result<bool> {
        let collections = self.bone_collection_items(bone, "collections")?;
        if collections.is_empty() {
            return Ok(true);
        }
        for collection in collections {
            if self.bone_collection_visibility(collection, true)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn bone_collection_parent(&self, collection: Handle) -> Result<Option<Handle>> {
        let c = self.value(collection)?;
        require(c, "BoneCollection")?;
        let arm = self
            .document()
            .get(collection.owner())
            .ok_or_else(|| ShimError::missing("missing armature"))?;
        let all = bone_collections(arm);
        let i = all
            .iter()
            .position(|&old| old == collection.old())
            .ok_or_else(|| ShimError::value("bone collection has no armature"))?;
        all.into_iter()
            .filter_map(|old| arm.get(old))
            .find(|parent| {
                let index = parent.int("child_index").max(0) as usize;
                let count = parent.int("child_count").max(0) as usize;
                (index..index + count).contains(&i)
            })
            .map(|p| typed_handle(self, collection, p.old()))
            .transpose()
    }

    pub fn move_bone_collection(&mut self, collection: Handle, up: bool) -> Result<bool> {
        let parent = self.bone_collection_parent(collection)?;
        let arm = self.document().get(collection.owner())
            .ok_or_else(|| ShimError::missing("missing armature"))?;
        let (mut roots, mut children) = collection_tree(arm)?;
        let siblings = parent.map_or(&mut roots, |h| children.get_mut(&h.old()).unwrap());
        let index = siblings.iter().position(|&old| old == collection.old())
            .ok_or_else(|| ShimError::invalid("bone collection has no parent or root entry"))?;
        let adjacent = if up { index.checked_sub(1) } else { (index + 1 < siblings.len()).then_some(index + 1) };
        let Some(adjacent) = adjacent else { return Ok(false) };
        siblings.swap(index, adjacent);
        self.writable(collection)?;
        self.edit(|e| write_bone_collections(e, Key::id(collection.owner()), &roots, &children))?;
        Ok(true)
    }

    pub fn bone_collection_set_parent(
        &mut self,
        collection: Handle,
        parent: Option<Handle>,
    ) -> Result<()> {
        let current = self.bone_collection_parent(collection)?;
        if current == parent {
            return Ok(());
        }
        let arm = self
            .document()
            .get(collection.owner())
            .ok_or_else(|| ShimError::missing("missing armature"))?;
        let (mut roots, mut children) = collection_tree(arm)?;
        if let Some(parent) = parent
            && (parent.owner() != collection.owner() || !children.contains_key(&parent.old()))
        {
            return Err(ShimError::value(
                "parent collection must belong to the same armature",
            ));
        }
        let mut ancestor = parent;
        let mut seen = HashSet::new();
        while let Some(h) = ancestor {
            if h == collection || !seen.insert(h.old()) {
                return Err(ShimError::value("cycle in bone collection hierarchy"));
            }
            ancestor = self.bone_collection_parent(h)?;
        }
        let from = current.map_or(&mut roots, |h| children.get_mut(&h.old()).unwrap());
        from.retain(|&old| old != collection.old());
        let dest = parent.map_or(&mut roots, |h| children.get_mut(&h.old()).unwrap());
        dest.push(collection.old());
        self.writable(collection)?;
        self.edit(|e| write_bone_collections(e, Key::id(collection.owner()), &roots, &children))
    }

    pub fn bone_collection_new(
        &mut self,
        arm: Handle,
        name: &str,
        parent: Option<Handle>,
    ) -> Result<Handle> {
        let v = self.value(arm)?;
        require(v, "bArmature")?;
        let (mut roots, mut children) = collection_tree(v)?;
        if let Some(parent) = parent
            && (parent.owner() != arm.old() || !children.contains_key(&parent.old()))
        {
            return Err(ShimError::value(
                "parent collection must belong to the same armature",
            ));
        }
        let name = available_name(
            if name.is_empty() { "Bones" } else { name },
            children
                .keys()
                .filter_map(|&old| v.get(old))
                .map(|c| c.string("name")),
        );
        self.writable(arm)?;
        let key = self.edit(|e| {
            let collection = e.add(arm.old(), "BoneCollection", 1)?;
            e.string(collection, "name", &name)?;
            e.int(collection, "flags", 1 | 2 | 8 | 32)?;
            let dest = parent.map_or(&mut roots, |h| children.get_mut(&h.old()).unwrap());
            dest.push(collection.old);
            write_bone_collections(e, arm.key, &roots, &children)?;
            Ok(collection)
        })?;
        self.handle(key)
    }

    pub fn bone_collection_remove(&mut self, arm: Handle, collection: Handle) -> Result<()> {
        let v = self.value(arm)?;
        require(v, "bArmature")?;
        let c = self.value(collection)?;
        if collection.owner() != arm.old() || c.ty() != "BoneCollection" {
            return Err(ShimError::value("collection is not part of this armature"));
        }
        let (mut roots, mut children) = collection_tree(v)?;
        let promoted = children
            .remove(&collection.old())
            .ok_or_else(|| ShimError::value("collection is not part of this armature"))?;
        let parent = self.bone_collection_parent(collection)?;
        let siblings = parent.map_or(&mut roots, |h| children.get_mut(&h.old()).unwrap());
        let index = siblings
            .iter()
            .position(|&old| old == collection.old())
            .ok_or_else(|| ShimError::invalid("bone collection has no parent or root entry"))?;
        siblings.splice(index..=index, promoted);
        let members = records(c, "bones");
        let active = v.string("active_collection_name") == c.string("name");
        self.writable(arm)?;
        self.edit(|e| {
            for old in members {
                e.delete(Key::data(arm.old(), old))?;
            }
            e.delete(collection.key)?;
            if active {
                e.string(arm.key, "active_collection_name", "")?;
            }
            write_bone_collections(e, arm.key, &roots, &children)
        })
    }

    pub fn bone_collection_assign(
        &mut self,
        collection: Handle,
        bone: Handle,
        assign: bool,
    ) -> Result<bool> {
        let c = self.value(collection)?;
        require(c, "BoneCollection")?;
        let b = self.value(bone)?;
        let old = match b.ty() {
            "Bone" if bone.owner() == collection.owner() => bone.old(),
            "bPoseChannel"
                if self
                    .document()
                    .get(bone.owner())
                    .is_some_and(|ob| ob.ptr("data") == collection.owner()) =>
            {
                // In Blender 5.3 the saved pose channel has no Bone pointer.
                // Resolve its name in the owning armature, not in the scene.
                self.find_bone(self.handle(Key::id(collection.owner()))?, b.string("name"))?.old()
            }
            _ => {
                return Err(ShimError::value(
                    "expected a bone in the collection's armature",
                ));
            }
        };
        if old == 0 {
            return Err(ShimError::missing("pose channel has no bone"));
        }
        let existing = c
            .list("bones")
            .find(|m| m.ptr("bone") == old)
            .map(Value::old);
        self.writable(collection)?;
        match (assign, existing) {
            (true, None) => self.edit(|e| {
                let m = e.add(collection.owner(), "BoneCollectionMember", 1)?;
                e.ptr(m, "bone", old)?;
                e.push(collection.key, "bones", m)?;
                Ok(true)
            }),
            (false, Some(member)) => self.edit(|e| {
                let m = Key::data(collection.owner(), member);
                e.unlink(collection.key, "bones", m)?;
                e.delete(m)?;
                Ok(true)
            }),
            _ => Ok(false),
        }
    }

    pub(crate) fn bone_collection_visibility(
        &self,
        collection: Handle,
        effective: bool,
    ) -> Result<bool> {
        let c = self.value(collection)?;
        let arm = self
            .document()
            .get(collection.owner())
            .ok_or_else(|| ShimError::missing("missing armature"))?;
        if effective
            && bone_collections(arm)
                .iter()
                .filter_map(|&old| arm.get(old))
                .any(|v| v.int("flags") & 16 != 0)
        {
            return Ok(c.int("flags") & 16 != 0);
        }
        if effective && c.int("flags") & 1 == 0 {
            return Ok(false);
        }
        let mut cursor = self.bone_collection_parent(collection)?;
        let mut seen = HashSet::new();
        while let Some(parent) = cursor {
            if !seen.insert(parent.old()) {
                return Err(ShimError::invalid("invalid bone collection hierarchy"));
            }
            if self.value(parent)?.int("flags") & 1 == 0 {
                return Ok(false);
            }
            cursor = self.bone_collection_parent(parent)?;
        }
        Ok(true)
    }
}

const INTERPOLATION: &[&str] = &[
    "CONSTANT", "LINEAR", "BEZIER", "BACK", "BOUNCE", "CIRC", "CUBIC", "ELASTIC", "EXPO", "QUAD",
    "QUART", "QUINT", "SINE",
];
const HANDLES: &[&str] = &["FREE", "AUTO", "VECTOR", "ALIGNED", "AUTO_CLAMPED"];
const EASING: &[&str] = &["AUTO", "EASE_IN", "EASE_OUT", "EASE_IN_OUT"];
const KEY_TYPES: &[&str] = &[
    "KEYFRAME",
    "EXTREME",
    "BREAKDOWN",
    "JITTER",
    "MOVING_HOLD",
    "GENERATED",
];

enum PointProperty {
    Pair(usize),
    Scalar(&'static str),
    Enum(&'static str, &'static [&'static str]),
    Bool(&'static str),
}

fn point_property(path: &str) -> Result<PointProperty> {
    Ok(match path {
        "co" | "co_ui" => PointProperty::Pair(3),
        "handle_left" => PointProperty::Pair(0),
        "handle_right" => PointProperty::Pair(6),
        "interpolation" => PointProperty::Enum("ipo", INTERPOLATION),
        "easing" => PointProperty::Enum("easing", EASING),
        "handle_left_type" => PointProperty::Enum("h1", HANDLES),
        "handle_right_type" => PointProperty::Enum("h2", HANDLES),
        "type" => PointProperty::Enum("hide", KEY_TYPES),
        "back" => PointProperty::Scalar("back"),
        "amplitude" => PointProperty::Scalar("amplitude"),
        "period" => PointProperty::Scalar("period"),
        "select_left_handle" => PointProperty::Bool("f1"),
        "select_control_point" => PointProperty::Bool("f2"),
        "select_right_handle" => PointProperty::Bool("f3"),
        _ => return Err(ShimError::missing("Keyframe property")),
    })
}

fn replace_keys(e: &mut Edit<'_>, curve: Key, keys: &[KeyData]) -> Result<()> {
    let old = read_edit_ptr(e, curve, "bezt")?;
    let samples = read_edit_ptr(e, curve, "fpt")?;
    let data = if keys.is_empty() {
        0
    } else {
        create_bezts(e, curve.owner, keys)?.old
    };
    e.ptr(curve, "bezt", data)?;
    e.ptr(curve, "fpt", 0)?;
    e.int(curve, "totvert", keys.len() as i64)?;
    for old in [old, samples] {
        if old != 0 {
            e.delete(Key::data(curve.owner, old))?;
        }
    }
    Ok(())
}

impl NativeEngine {
    pub fn fcurve_point_get(&self, curve: Handle, index: usize, path: &str) -> Result<Json> {
        let v = self.value(curve)?;
        let point = v
            .array("bezt")
            .take(v.int("totvert").max(0) as usize)
            .nth(index)
            .ok_or_else(|| ShimError::range("keyframe index"))?;
        Ok(match point_property(path)? {
            PointProperty::Pair(i) => {
                let v = point.floats::<9>("vec");
                json!([v[i], v[i + 1]])
            }
            PointProperty::Scalar(field) => json!(point.float(field)),
            PointProperty::Bool(field) => json!(point.int(field) & 1 != 0),
            PointProperty::Enum(field, names) => {
                json!(names.get(point.int(field) as usize).unwrap_or(&names[0]))
            }
        })
    }

    pub fn fcurve_point_set(
        &mut self,
        curve: Handle,
        index: usize,
        path: &str,
        value: &Json,
    ) -> Result<()> {
        let v = self.value(curve)?;
        if index >= v.int("totvert").max(0) as usize || v.ptr("bezt") == 0 {
            return Err(ShimError::range("keyframe index"));
        }
        let key = Key::data(curve.owner(), v.ptr("bezt"));
        let property = point_property(path)?;
        self.writable(curve)?;
        self.edit(|e| {
            let layout = bez_layout(e.file)?;
            let endian = e.file.header().endian;
            let base = index * layout.size;
            let dna = e.file.dna();
            let index = dna
                .find("BezTriple")
                .ok_or_else(|| ShimError::unsupported("missing BezTriple"))?;
            let get = |name| {
                dna.field(index, name)
                    .map(|f| (f.offset, f.size))
                    .ok_or_else(|| ShimError::missing("missing BezTriple field"))
            };
            match property {
                PointProperty::Pair(i) => {
                    let xy = value
                        .as_array()
                        .filter(|v| v.len() == 2)
                        .ok_or_else(|| ShimError::value("expected a coordinate pair"))?;
                    let [x, y] = [float(&xy[0])?, float(&xy[1])?];
                    let bytes = e.bytes_mut(key)?;
                    let offset = base + layout.vec.offset;
                    if path == "co_ui" {
                        let at = |i: usize| offset + i * 4;
                        let read =
                            |b: &[u8], off: usize| endian.f32(b[off..off + 4].try_into().unwrap());
                        let dx = x - read(bytes, at(3));
                        let dy = y - read(bytes, at(4));
                        for i in [0, 6] {
                            let (hx, hy) = (read(bytes, at(i)), read(bytes, at(i + 1)));
                            put_f32(bytes, at(i), hx + dx, endian)?;
                            put_f32(bytes, at(i + 1), hy + dy, endian)?;
                        }
                    }
                    put_f32(bytes, offset + i * 4, x, endian)?;
                    put_f32(bytes, offset + (i + 1) * 4, y, endian)
                }
                PointProperty::Scalar(name) => {
                    let (off, _) = get(name)?;
                    put_f32(e.bytes_mut(key)?, base + off, float(value)?, endian)
                }
                PointProperty::Bool(name) => {
                    let (off, size) = get(name)?;
                    let select = value
                        .as_bool()
                        .ok_or_else(|| ShimError::value("expected a boolean"))?;
                    let bytes = e.bytes_mut(key)?;
                    let old = u64::from(bytes[base + off]);
                    put_uint(
                        bytes,
                        base + off,
                        size,
                        (old & !1) | u64::from(select),
                        endian,
                    )
                }
                PointProperty::Enum(name, names) => {
                    let (off, size) = get(name)?;
                    let id = value
                        .as_str()
                        .and_then(|v| names.iter().position(|&name| name == v))
                        .ok_or_else(|| ShimError::value(format!("invalid keyframe {path}")))?;
                    put_uint(e.bytes_mut(key)?, base + off, size, id as u64, endian)
                }
            }
        })
    }

    /// Update the enum on selected control points without rewriting other keyframe data.
    pub fn fcurve_set_selected_enum(&mut self, curve: Handle, path: &str, name: &str) -> Result<()> {
        let PointProperty::Enum(field, names) = point_property(path)? else {
            return Err(ShimError::value("expected a keyframe enum property"));
        };
        let index = names.iter().position(|&item| item == name)
            .ok_or_else(|| ShimError::value(format!("invalid keyframe {path}: {name}")))?;
        let record = self.value(curve)?;
        let count = record.int("totvert").max(0) as usize;
        if !record.array("bezt").take(count).any(|k| k.int("f2") & 1 != 0 && k.int(field) != index as i64) {
            return Ok(());
        }
        self.writable(curve)?;
        let key = Key::data(curve.owner(), record.ptr("bezt"));
        self.edit(|e| {
            let layout = bez_layout(e.file)?;
            let endian = e.file.header().endian;
            let dna = e.file.dna();
            let sdna = dna.find("BezTriple").ok_or_else(|| ShimError::missing("BezTriple"))?;
            let point_flags = dna.field(sdna, "f2").ok_or_else(|| ShimError::missing("BezTriple.f2"))?.offset;
            let member = dna.field(sdna, field).ok_or_else(|| ShimError::missing(field))?;
            let (offset, size) = (member.offset, member.size);
            for row in e.bytes_mut(key)?.chunks_exact_mut(layout.size).take(count) {
                if row[point_flags] & 1 != 0 {
                    put_uint(row, offset, size, index as u64, endian)?;
                }
            }
            Ok(())
        })
    }

    /// Set or invert key selection as a whole, taking the control point as the
    /// source for inversion and keeping the two handles in sync with it.
    pub fn fcurve_select_keys(&mut self, curve: Handle, selected: Option<bool>) -> Result<()> {
        let record = self.value(curve)?;
        let count = record.int("totvert").max(0) as usize;
        if !record.array("bezt").take(count).any(|k| {
            let bits = [k.int("f1"), k.int("f2"), k.int("f3")];
            selected.is_none_or(|value| bits.iter().any(|&bits| (bits & 1 != 0) != value))
        }) {
            return Ok(());
        }
        self.writable(curve)?;
        let key = Key::data(curve.owner(), record.ptr("bezt"));
        self.edit(|e| {
            let layout = bez_layout(e.file)?;
            let offsets = [layout.f1, layout.f2, layout.f3].map(|field| field.map(|field| field.offset));
            let [Some(left), Some(point), Some(right)] = offsets else {
                return Err(ShimError::missing("BezTriple selection fields"));
            };
            for row in e.bytes_mut(key)?.chunks_exact_mut(layout.size).take(count) {
                let bit = u8::from(selected.unwrap_or(row[point] & 1 == 0));
                for i in [left, point, right] {
                    row[i] = (row[i] & !1) | bit;
                }
            }
            Ok(())
        })
    }

    pub fn editor_select_keys_by(
        &mut self, curve: Handle, mut decide: impl FnMut(usize, f32, u8, &[bool]) -> Option<bool>,
    ) -> Result<()> {
        let v = self.value(curve)?;
        let count = v.int("totvert").max(0) as usize;
        let rows: Vec<_> = v.array("bezt").take(count).collect();
        if rows.is_empty() { return Ok(()); }
        let selected: Vec<_> = rows.iter().map(|k| ["f1","f2","f3"].iter().any(|p| k.int(p) & 1 != 0)).collect();
        let updates: Vec<_> = rows.iter().enumerate().filter_map(|(i,k)| {
            let bit = decide(i,k.floats::<9>("vec")[3],k.int("hide") as u8,&selected)?;
            ["f1","f2","f3"].iter().any(|p| (k.int(p) & 1 != 0) != bit).then_some((i,u8::from(bit)))
        }).collect();
        if updates.is_empty() { return Ok(()); }
        self.writable(curve)?;
        let key = Key::data(curve.owner(),v.ptr("bezt"));
        self.edit(|e| {
            let layout = bez_layout(e.file)?;
            let [Some(left), Some(point), Some(right)] = [layout.f1,layout.f2,layout.f3] else {
                return Err(ShimError::missing("BezTriple selection fields"));
            };
            let bytes = e.bytes_mut(key)?;
            for (i,bit) in updates {
                for f in [left,point,right] {
                    let flag = &mut bytes[i*layout.size+f.offset];
                    *flag = (*flag & !1)|bit;
                }
            }
            Ok(())
        })
    }

    /// Update the editable Graph Editor's cursor without coercing driver time to a frame number.
    pub fn graph_editor_set_cursor(&mut self, space: Handle, time: Option<f32>, value: f32) -> Result<()> {
        require(self.value(space)?, "SpaceIpo")?;
        self.writable(space)?;
        self.edit(|e| {
            if let Some(time) = time { e.floats(space.key, "cursorTime", &[time])?; }
            e.floats(space.key, "cursorVal", &[value])
        })
    }

    pub fn graph_editor_set_curve_selected(
        &mut self, curve: Handle, selected: bool, active: bool,
    ) -> Result<()> {
        let value = self.value(curve)?;
        require(value, "FCurve")?;
        let flags = value.int("flag");
        let new_flags = (flags & !6) | if active { 6 } else if selected { 2 } else { 0 };
        if new_flags == flags { return Ok(()); }
        self.writable(curve)?;
        self.edit(|e| e.int(curve.key, "flag", new_flags))
    }

    pub fn fcurve_remove_disposable(&mut self, curve: Handle) -> Result<()> {
        let root = self.handle(Key::id(curve.owner()))?;
        let action = self.value(root)?;
        if action.ty() == "bAction" {
            for bag in self.collection_items(root, "channelbags")? {
                if self.collection_items(bag, "fcurves")?.contains(&curve) {
                    return self.action_channelbag_fcurve_remove(bag, curve);
                }
            }
            self.writable(root)?;
            return self.edit(|e| {
                update_legacy_groups_on_unlink(e, root.owner(), curve.old())?;
                e.unlink(root.key, "curves", curve.key)?;
                delete_fcurve(e, curve.key)
            });
        }
        let ad = self.ptr(root, "adt")?.ok_or_else(|| ShimError::missing("FCurve owner animation data"))?;
        if !self.collection_items(ad, "drivers")?.contains(&curve) {
            return Err(ShimError::unsupported("deleting this FCurve owner"));
        }
        self.writable(ad)?;
        self.edit(|e| {
            e.unlink(ad.key, "drivers", curve.key)?;
            delete_fcurve(e, curve.key)
        })
    }

    pub fn fcurves_edit_selected(&mut self, curves: &[Handle], duplicate: bool) -> Result<bool> {
        let mut owners = std::collections::HashMap::new();
        let mut changed = false;
        for &curve in curves {
            changed |= self.fcurve_edit_selected(curve, duplicate, |e, curve| {
                let owner = curve.owner();
                let bags = match owners.entry(owner) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let root = e.handle(Key::id(owner))?;
                        let mut bags = std::collections::HashMap::new();
                        if e.value(root)?.ty() == "bAction" {
                            for bag in e.collection_items(root, "channelbags")? {
                                for channel in e.collection_items(bag, "fcurves")? {
                                    bags.entry(channel).or_insert(bag);
                                }
                            }
                        }
                        entry.insert(bags)
                    }
                };
                if let Some(&bag) = bags.get(&curve) {
                    e.action_channelbag_fcurve_remove(bag, curve)
                } else {
                    e.fcurve_remove_disposable(curve)
                }
            })?;
        }
        Ok(changed)
    }

    fn fcurve_edit_selected(
        &mut self, curve: Handle, duplicate: bool,
        remove: impl FnOnce(&mut Self, Handle) -> Result<()>,
    ) -> Result<bool> {
        let raw = self.value(curve)?;
        let total = raw.int("totvert").max(0) as usize;
        let selected = raw.array("bezt").take(total).filter(|v| v.int("f2") & 1 != 0).count();
        if selected == 0 { return Ok(false); }
        if !duplicate && selected == total && raw.ptr("driver") == 0 && raw.ptr("modifiers.first") == 0 {
            remove(self, curve)?;
            return Ok(true);
        }
        let rows = raw.ptr("bezt");
        self.writable(curve)?;
        self.edit(|e| {
            let layout = bez_layout(e.file)?;
            let flags = [layout.f1, layout.f2, layout.f3].map(|f| f.map(|f| f.offset));
            let [Some(left), Some(control), Some(right)] = flags else {
                return Err(ShimError::missing("BezTriple selection fields"));
            };
            let count = if duplicate { total.checked_add(selected).ok_or_else(|| ShimError::range("too many keyframes"))? } else { total - selected };
            let next = if count == 0 { 0 } else {
                let out = e.add(curve.owner(), "BezTriple", count)?;
                let source = e.file.local_payload(curve.owner(), rows)
                    .ok_or_else(|| ShimError::missing("BezTriple array"))?;
                let dest = e.bytes_mut(out)?;
                let mut out_rows = dest.chunks_exact_mut(layout.size);
                for row in source.chunks_exact(layout.size).take(total) {
                    let pick = row[control] & 1 != 0;
                    if !duplicate && pick { continue; }
                    let next = out_rows.next().ok_or_else(|| ShimError::invalid("keyframe count changed"))?;
                    next.copy_from_slice(row);
                    if duplicate && pick {
                        for offset in [left, control, right] { next[offset] &= !1; }
                        let copy = out_rows.next().ok_or_else(|| ShimError::invalid("keyframe count changed"))?;
                        copy.copy_from_slice(row);
                        for offset in [left, control, right] { copy[offset] |= 1; }
                    }
                }
                out.old
            };
            e.ptr(curve.key, "bezt", next)?;
            e.int(curve.key, "totvert", count as i64)?;
            if !duplicate { e.int(curve.key, "active_keyframe_index", -1)?; }
            e.delete(Key::data(curve.owner(), rows))
        })?;
        self.editor_recalculate_handles(curve)?;
        Ok(true)
    }

    pub fn fcurve_set_handle_types(&mut self, curve: Handle, kind: &str, handles_visible: bool) -> Result<()> {
        let mode = HANDLES.iter().position(|&v| v == kind).ok_or_else(|| ShimError::value(format!("unknown handle type {kind:?}")))? as u8;
        let raw = self.value(curve)?;
        let total = raw.int("totvert").max(0) as usize;
        if !raw.array("bezt").take(total).any(|k| (k.int("f2") | if handles_visible { k.int("f1") | k.int("f3") } else { 0 }) & 1 != 0) {
            return Ok(());
        }
        let key = Key::data(curve.owner(), raw.ptr("bezt"));
        self.writable(curve)?;
        self.edit(|e| {
            let l = bez_layout(e.file)?;
            let [Some(a), Some(b), Some(c), Some(left), Some(right)] = [l.f1, l.f2, l.f3, l.h1, l.h2].map(|f| f.map(|f| f.offset)) else {
                return Err(ShimError::missing("BezTriple handle fields"));
            };
            for row in e.bytes_mut(key)?.chunks_exact_mut(l.size).take(total) {
                let select_left = handles_visible && row[a] & 1 != 0;
                let select_right = handles_visible && row[c] & 1 != 0;
                let all = row[b] & 1 != 0;
                if !(select_left || select_right || all) { continue; }
                let both = all || matches!(mode, 1 | 4);
                if both || select_left { row[left] = mode; }
                if both || select_right { row[right] = mode; }
                // Free/aligned cannot be mixed on the two ends of a single key.
                match (mode, row[left], row[right]) {
                    (3, 3, 0 | 1 | 4) => row[right] = 3,
                    (3, 0 | 1 | 4, 3) => row[left] = 3,
                    (0, 0, 1 | 3 | 4) => row[right] = 0,
                    (0, 1 | 3 | 4, 0) => row[left] = 0,
                    (2, 2, 1 | 4) => row[right] = 0,
                    (2, 1 | 4, 2) => row[left] = 0,
                    _ => {},
                }
            }
            Ok(())
        })?;
        self.editor_recalculate_handles(curve)
    }

    pub fn fcurve_snap_selected(
        &mut self, curve: Handle, horizontal: bool, affected_value: Option<f32>,
        map_time: impl Fn(f32) -> f32,
    ) -> Result<()> {
        let raw = self.value(curve)?;
        if !raw.array("bezt").take(raw.int("totvert").max(0) as usize).any(|k| k.int("f2") & 1 != 0) {
            return Ok(());
        }
        let merge_values = raw.int("flag") & ((1 << 11) | (1 << 12)) == 0;
        let curve_data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut points: Vec<_> = decoded_keys(Some(raw), &curve_data).enumerate().collect();
        for (_, k) in &mut points {
            if k.f2 & 1 == 0 { continue; }
            if horizontal {
                k.handle_left[1] = k.value;
                k.handle_right[1] = k.value;
                if matches!(k.handle_left_type, 1 | 2 | 4) { k.handle_left_type = 3; }
                if matches!(k.handle_right_type, 1 | 2 | 4) { k.handle_right_type = 3; }
            } else if let Some(value) = affected_value {
                let dy = value - k.value;
                k.value = value;
                k.handle_left[1] += dy;
                k.handle_right[1] += dy;
            } else {
                let frame = map_time(k.frame);
                let dx = frame - k.frame;
                k.frame = frame;
                k.handle_left[0] += dx;
                k.handle_right[0] += dx;
            }
        }
        if points.iter().any(|p| !p.1.frame.is_finite() || !p.1.value.is_finite()) {
            return Err(ShimError::value("non-finite keyframe after snapping"));
        }
        points.sort_by(|a, b| a.1.frame.total_cmp(&b.1.frame));
        let selected = |k: &KeyData| (k.f1 | k.f2 | k.f3) & 1 != 0;
        let mut write = 0;
        let mut start = 0;
        while start < points.len() {
            let time = points[start].1.frame;
            let end = start + points[start..].partition_point(|p| p.1.frame - time <= 0.01);
            let same_time = &points[start..end];
            if let Some(mut keep) = same_time.iter().copied().find(|p| selected(&p.1)) {
                if merge_values {
                    let (sum, count) = same_time.iter().filter(|p| selected(&p.1))
                        .fold((0., 0), |(sum, count), p| (sum + p.1.value, count + 1));
                    keep.1.value = sum / count as f32;
                }
                points[write] = keep;
                write += 1;
            } else {
                points.copy_within(start..end, write);
                write += end - start;
            }
            start = end;
        }
        points.truncate(write);
        self.editor_write_keys(curve, &points)?;
        self.editor_recalculate_handles(curve)
    }

    pub fn fcurve_clean(
        &mut self, curve: Handle, threshold: f32, remove_default: Option<f32>,
    ) -> Result<()> {
        let raw = self.value(curve)?;
        let total = raw.int("totvert").max(0) as usize;
        if raw.ptr("bezt") == 0 || total == 0 || total == 1 && remove_default.is_none() { return Ok(()); }
        let disposable = raw.ptr("driver") == 0 && raw.ptr("modifiers.first") == 0;
        let curve_data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut rows = decoded_keys(Some(raw), &curve_data).enumerate().peekable();
        let mut kept = Vec::new();
        let same = |a: f32, b: f32| (a - b).abs() <= threshold;
        while let Some((i, mut point)) = rows.next() {
            let unselected = point.f2 & 1 == 0;
            let add = kept.last().is_none_or(|&(_, prev): &(usize, KeyData)| {
                let next = rows.peek().map(|p| p.1);
                if unselected && remove_default.is_none() { return true; }
                if same(point.frame, prev.frame) {
                    if let Some(n) = next && same(point.frame, n.frame) && !same(n.value, prev.value) {
                        return point.value > n.value && !same(point.value, prev.value);
                    }
                    return !same(point.value, prev.value);
                }
                !same(point.value, prev.value) || next.is_some_and(|n| !same(point.value, n.value))
            });
            if add {
                if unselected && (kept.is_empty() || remove_default.is_none()) {
                    point.f1 = 0; point.f2 = 0; point.f3 = 0;
                }
                if kept.last().is_some_and(|&(_, prev)| (point.frame-prev.frame).abs() <= 0.01) {
                    kept.pop();
                }
                kept.push((i, point));
            }
        }
        drop(rows);
        if kept.len() == 1 && remove_default == Some(kept[0].1.value) {
            if disposable { return self.fcurve_remove_disposable(curve); }
            kept.clear();
        }
        self.editor_write_keys(curve, &kept)?;
        self.editor_recalculate_handles(curve)
    }

    fn editor_write_keys(&mut self, curve: Handle, rows: &[(usize, KeyData)]) -> Result<()> {
        self.editor_store_keys(curve, rows.iter().map(|&(i, key)| (Some(i), key)), -1)
    }

    fn editor_store_keys(
        &mut self, curve: Handle, rows: impl ExactSizeIterator<Item = (Option<usize>, KeyData)>, active: i64,
    ) -> Result<()> {
        let storage = self.value(curve)?.ptr("bezt");
        self.writable(curve)?;
        self.edit(|e| {
            let count = rows.len();
            let next = if count == 0 { 0 } else {
                let layout = bez_layout(e.file)?;
                let endian = e.file.header().endian;
                let block = e.add(curve.owner(), "BezTriple", count)?;
                let source = e.file.local_payload(curve.owner(), storage).unwrap_or_default();
                for ((old, key), dest) in rows.zip(e.bytes_mut(block)?.chunks_exact_mut(layout.size)) {
                    if let Some(old) = old {
                        let offset = old * layout.size;
                        let from = source.get(offset .. offset + layout.size)
                            .ok_or_else(|| ShimError::missing("BezTriple record"))?;
                        dest.copy_from_slice(from);
                    } else {
                        for (field, value) in [(layout.back, key.back), (layout.amplitude, key.amplitude), (layout.period, key.period)] {
                            if let Some(field) = field { put_f32(dest, field.offset, value, endian)?; }
                        }
                    }
                    for (axis, n) in [(0,key.handle_left[0]), (1,key.handle_left[1]),
                        (3,key.frame), (4,key.value), (6,key.handle_right[0]), (7,key.handle_right[1])]
                    {
                        put_f32(dest, layout.vec.offset + axis * 4, n, endian)?;
                    }
                    for (field, value) in [(layout.h1,key.handle_left_type), (layout.h2,key.handle_right_type),
                        (layout.f1,key.f1), (layout.f2,key.f2), (layout.f3,key.f3),
                        (layout.ipo,key.interpolation), (layout.key_type,key.key_type), (layout.easing,key.easing)]
                    {
                        put_optional_uint(dest, 0, field, u64::from(value), endian)?;
                    }
                }
                block.old
            };
            e.ptr(curve.key, "bezt", next)?;
            e.int(curve.key, "totvert", count as i64)?;
            e.int(curve.key, "active_keyframe_index", active)?;
            if storage != 0 { e.delete(Key::data(curve.owner(), storage))?; }
            Ok(())
        })
    }

    fn editor_recalculate_handles(&mut self, curve: Handle) -> Result<()> {
        self.edit(|e| recalculate_editor_handles(e, curve.key))
    }

    pub fn fcurve_editor_set_extrapolation(&mut self, curve: Handle, linear: bool) -> Result<()> {
        self.writable(curve)?;
        // The handle pass reads the stored setting, so it needs its own edit.
        self.transaction(|engine| {
            engine.edit(|e| e.int(curve.key, "extend", i64::from(linear)))?;
            engine.editor_recalculate_handles(curve)
        })
    }

    pub(in crate::dom) fn replace_pose_asset_keys(&mut self, curves: &[(Handle, f32)]) -> Result<()> {
        for &(curve, _) in curves { self.writable(curve)?; }
        self.edit(|edit| {
            for &(curve, value) in curves {
                let mut key = KeyData::new(1., value);
                key.handle_left_type = 1;
                key.handle_right_type = 1;
                replace_keys(edit, curve.key, &[key])?;
            }
            Ok(())
        })
    }

    pub fn fcurve_insert_key(&mut self, curve: Handle, frame: f32, value: f32) -> Result<usize> {
        let raw = self.value(curve)?;
        if !frame.is_finite() || !value.is_finite() {
            return Err(ShimError::value("non-finite keyframe"));
        }
        if raw.ptr("fpt") != 0 {
            return Err(ShimError::value(
                "cannot insert keys into a sampled F-Curve",
            ));
        }
        let curve_data = ba_blend::rig::driver_curve(raw)
            .ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut keys = decoded_keys(Some(raw), &curve_data).collect();
        insert_key(&mut keys, KeyData::new(frame, value));
        let index = keys.partition_point(|k| k.frame < frame);
        self.writable(curve)?;
        self.edit(|e| replace_keys(e, curve.key, &keys))?;
        Ok(index)
    }

    /// Insert the same value on a series of frames of each given curve in one edit.
    pub fn pose_propagate_keys(&mut self, values: &[(Handle, f32)], frames: &[f32]) -> Result<()> {
        let mut edits = Vec::with_capacity(values.len());
        for &(curve, value) in values {
            self.writable(curve)?;
            let raw = self.value(curve)?;
            let decoded = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
            let mut keys: Vec<_> = decoded_keys(Some(raw), &decoded).collect();
            for &frame in frames {
                let i = keys.partition_point(|k| k.frame < frame);
                let replacement = [Some(i), i.checked_sub(1)].into_iter().flatten()
                    .find(|&j| keys.get(j).is_some_and(|k| (k.frame - frame).abs() < 0.01));
                if let Some(j) = replacement {
                    let key = &mut keys[j];
                    let delta = value - key.value;
                    key.value = value;
                    key.handle_left[1] += delta;
                    key.handle_right[1] += delta;
                    key.f1 |= 1;
                    key.f2 |= 1;
                    key.f3 |= 1;
                } else {
                    let mut key = KeyData::new(frame, value);
                    if let Some(neighbor) = i.checked_sub(1).and_then(|j| keys.get(j)).or_else(|| keys.get(i)) {
                        key.interpolation = neighbor.interpolation;
                    }
                    keys.insert(i, key);
                }
            }
            edits.push((curve.key, keys));
        }
        self.edit(move |e| {
            for (curve, keys) in edits { replace_keys(e, curve, &keys)?; }
            Ok(())
        })
    }

    pub fn fcurve_remove_key(&mut self, curve: Handle, index: usize) -> Result<()> {
        let raw = self.value(curve)?;
        if raw.ptr("fpt") != 0 {
            return Err(ShimError::value(
                "cannot remove keys from a sampled F-Curve",
            ));
        }
        let data = ba_blend::rig::driver_curve(raw)
            .ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut keys: Vec<_> = decoded_keys(Some(raw), &data).collect();
        if index >= keys.len() {
            return Err(ShimError::range("keyframe index"));
        }
        keys.remove(index);
        self.writable(curve)?;
        self.edit(|e| replace_keys(e, curve.key, &keys))
    }

    pub fn fcurve_bake(
        &mut self,
        curve: Handle,
        start: i32,
        end: i32,
        step: f32,
        remove: &str,
    ) -> Result<()> {
        let raw = self.value(curve)?;
        let data = ba_blend::rig::driver_curve(raw)
            .ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        if raw.ptr("fpt") != 0 {
            return Err(ShimError::value(
                "convert sampled F-Curve to keyframes before baking",
            ));
        }
        if !step.is_finite()
            || step < 0.01
            || end < start
            || (end as f32 - start as f32) / step > 1_000_000.0
        {
            return Err(ShimError::range("invalid F-Curve bake range or step"));
        }
        if !matches!(remove, "NONE" | "IN_RANGE" | "OUT_RANGE" | "ALL") {
            return Err(ShimError::value("invalid F-Curve bake remove mode"));
        }
        let (start, end) = (start as f32, end as f32);
        let mut keys: Vec<_> = decoded_keys(Some(raw), &data)
            .filter(|k| {
                let inside = (start..=end).contains(&k.frame);
                match remove {
                    "IN_RANGE" => !inside,
                    "OUT_RANGE" => inside,
                    "ALL" => false,
                    _ => true,
                }
            })
            .collect();
        let count = ((end - start) / step).floor() as u32;
        for i in 0..=count {
            let frame = start + i as f32 * step;
            let value = ba_anim::fcurve::evaluate(&data, frame)
                .map_err(|e| ShimError::value(e.to_string()))?;
            let mut key = KeyData::new(frame, value);
            key.interpolation = 1;
            keys.push(key);
        }
        keys.sort_by(|a, b| a.frame.total_cmp(&b.frame));
        keys.dedup_by(|next, previous| {
            if next.frame == previous.frame {
                *previous = *next;
                true
            } else {
                false
            }
        });
        self.writable(curve)?;
        self.edit(|e| replace_keys(e, curve.key, &keys))
    }

    pub fn fcurve_convert(
        &mut self,
        curve: Handle,
        start: i32,
        end: i32,
        to_samples: bool,
    ) -> Result<()> {
        if end <= start || i64::from(end) - i64::from(start) > 1_000_000 {
            return Err(ShimError::range("invalid F-Curve conversion range"));
        }
        let raw = self.value(curve)?;
        let old_points = raw.ptr(if to_samples { "bezt" } else { "fpt" });
        if old_points == 0 {
            return Err(ShimError::value(if to_samples {
                "F-Curve has no keyframes"
            } else {
                "F-Curve has no samples"
            }));
        }
        let data = ba_blend::rig::driver_curve(raw)
            .ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        self.writable(curve)?;
        if !to_samples {
            let samples = data.keyframes;
            let mut keys = Vec::with_capacity((end - start) as usize);
            for frame in start..end {
                let f = frame as f32;
                let at = samples.partition_point(|point| point.frame < f);
                let key = &samples[at.min(samples.len() - 1)];
                let value = if key.frame > f && at > 0 {
                    samples[at - 1].value
                } else {
                    key.value
                };
                let mut k = KeyData::new(f, value);
                k.interpolation = 1;
                keys.push(k);
            }
            return self.edit(|e| replace_keys(e, curve.key, &keys));
        }
        let points = (start..end)
            .map(|i| {
                let t = i as f32;
                ba_anim::fcurve::evaluate(&data, t)
                    .map(|x| [t, x])
                    .map_err(|e| ShimError::value(e.to_string()))
            })
            .collect::<Result<Vec<_>>>()?;
        self.edit(|e| {
            let dna = e.file.dna();
            let layout = dna
                .find("FPoint")
                .ok_or_else(|| ShimError::unsupported("missing FPoint"))?;
            let off = dna
                .field(layout, "vec")
                .ok_or_else(|| ShimError::missing("FPoint.vec"))?
                .offset;
            let width = dna
                .structure(layout)
                .ok_or_else(|| ShimError::invalid("invalid FPoint"))?
                .size;
            let endian = e.file.header().endian;
            let block = e.add(curve.owner(), "FPoint", points.len())?;
            let bytes = e.bytes_mut(block)?;
            for (i, [t, x]) in points.iter().copied().enumerate() {
                put_f32(bytes, i * width + off, t, endian)?;
                put_f32(bytes, i * width + off + 4, x, endian)?;
            }
            e.ptr(curve.key, "fpt", block.old)?;
            e.ptr(curve.key, "bezt", 0)?;
            e.int(curve.key, "totvert", points.len() as i64)?;
            e.delete(Key::data(curve.owner(), old_points))
        })
    }
}

impl NativeEngine {
    pub(crate) fn action_slot_type(&self, slot: Handle) -> Result<&'static str> {
        let v = self.value(slot)?;
        let number = v.int("idtype");
        Ok(SLOT_TYPES
            .iter()
            .find(|s| number == idtype(s.1))
            .map_or("UNSPECIFIED", |s| s.0))
    }

    pub(crate) fn fcurve_set_path(&mut self, curve: Handle, path: &str) -> Result<()> {
        let v = self.value(curve)?;
        require(v, "FCurve")?;
        if path.contains('\0') || path.len() > 4096 {
            return Err(ShimError::value("invalid F-Curve path"));
        }
        let field = fcurve_path_field(v.file())?;
        let old = v.ptr(field);
        self.edit(|e| {
            write_text_field(e, curve.owner(), curve.key, "FCurve", field, path)?;
            if old != 0 {
                e.delete(Key::data(curve.owner(), old))?;
            }
            Ok(())
        })
    }

    pub(crate) fn bone_collection_solo(&mut self, collection: Handle, solo: bool) -> Result<()> {
        let c = self.value(collection)?;
        let arm = self
            .document()
            .get(collection.owner())
            .ok_or_else(|| ShimError::missing("missing armature"))?;
        let has_solo = solo
            || bone_collections(arm)
                .iter()
                .filter_map(|&old| arm.get(old))
                .any(|c| c.old() != collection.old() && c.int("flags") & 16 != 0);
        let (cflag, aflag) = (c.int("flags"), arm.int("flag"));
        self.edit(|e| {
            e.int(
                collection.key,
                "flags",
                if solo { cflag | 16 } else { cflag & !16 },
            )?;
            e.int(
                Key::id(collection.owner()),
                "flag",
                if has_solo { aflag | 64 } else { aflag & !64 },
            )
        })
    }

    pub fn nla_tweak(&mut self, adt: Handle, on: bool, upper_tracks: bool) -> Result<()> {
        let v = self.value(adt)?;
        require(v, "AnimData")?;
        let (_, slot_field) = animation_binding_fields(v)?;
        let name_field = slot_identifier_field(v)
            .ok_or_else(|| ShimError::unsupported("AnimData slot identifier"))?;
        let tmp_name_field = if v.field("tmp_last_slot_identifier").is_some() {
            "tmp_last_slot_identifier"
        } else {
            "tmp_slot_name"
        };
        let flag = v.int("flag");
        if (flag & 4 != 0) == on {
            return Ok(());
        }
        let tracks: Vec<_> = v.list("nla_tracks").collect();
        let active = if on {
            let tr = tracks
                .iter()
                .copied()
                .find(|t| t.int("flag") & 1 != 0)
                .or_else(|| {
                    tracks
                        .iter()
                        .copied()
                        .rev()
                        .find(|t| t.int("flag") & 2 != 0)
                })
                .ok_or_else(|| ShimError::value("select an NLA track to enter tweak mode"))?;
            let eligible = |s: &Value<'_>| s.ptr("act") != 0 && s.int("type") == 0;
            let strip = tr
                .list("strips")
                .find(|s| eligible(s) && s.int("flag") & 1 != 0)
                .or_else(|| {
                    tr.list("strips")
                        .find(|s| eligible(s) && s.int("flag") & 2 != 0)
                })
                .ok_or_else(|| {
                    ShimError::value("select an action strip to enter NLA tweak mode")
                })?;
            Some((tr, strip))
        } else {
            None
        };
        let (a, slot, name) = if on {
            (
                v.ptr("action"),
                v.int(slot_field),
                v.string(name_field).to_owned(),
            )
        } else {
            (
                v.ptr("tmpact"),
                v.int("tmp_slot_handle"),
                v.string(tmp_name_field).to_owned(),
            )
        };
        let tweaked = active.map(|(t, s)| {
            (
                t.old(),
                s.old(),
                s.ptr("act"),
                s.int("action_slot_handle"),
                slot_identifier(s).to_owned(),
            )
        });
        let old_action = v.ptr("action");
        let mut disable = false;
        let track_flags: Vec<_> = tracks
            .into_iter()
            .map(|t| {
                let old = t.int("flag");
                let active = tweaked.as_ref().is_some_and(|s| s.0 == t.old());
                if active {
                    disable = true;
                }
                let flag = if active || disable && !upper_tracks {
                    old | (1 << 10)
                } else {
                    old & !(1 << 10)
                };
                (t.old(), flag)
            })
            .collect();
        self.writable(adt)?;
        self.edit(|e| {
            for (track, flags) in track_flags {
                e.int(Key::data(adt.owner(), track), "flag", flags)?;
            }
            if let Some((track, strip, action, number, identifier)) = tweaked {
                action_users(e, action, 1)?;
                e.ptr(adt.key, "tmpact", a)?;
                e.int(adt.key, "tmp_slot_handle", slot)?;
                e.string(adt.key, tmp_name_field, &name)?;
                e.ptr(adt.key, "action", action)?;
                e.int(adt.key, slot_field, number)?;
                e.string(adt.key, name_field, &identifier)?;
                e.ptr(adt.key, "act_track", track)?;
                e.ptr(adt.key, "actstrip", strip)?;
                let key = Key::data(adt.owner(), strip);
                let flags = read_edit_int(e, key, "flag")?;
                e.int(key, "flag", flags | 1)?;
                e.int(
                    adt.key,
                    "flag",
                    (flag | 4) & !(1 << 5) | if upper_tracks { 1 << 5 } else { 0 },
                )?;
            } else {
                action_users(e, old_action, -1)?;
                e.ptr(adt.key, "action", a)?;
                e.int(adt.key, slot_field, slot)?;
                e.string(adt.key, name_field, &name)?;
                e.ptr(adt.key, "tmpact", 0)?;
                e.int(adt.key, "tmp_slot_handle", 0)?;
                e.string(adt.key, tmp_name_field, "")?;
                e.ptr(adt.key, "act_track", 0)?;
                e.ptr(adt.key, "actstrip", 0)?;
                e.int(adt.key, "flag", flag & !4)?;
            }
            Ok(())
        })
    }
}

pub(in crate::dom) fn available_name<'a>(requested: &str, used: impl Iterator<Item = &'a str>) -> String {
    let used: HashSet<_> = used.collect();
    let truncate = |s: &str, max: usize| {
        let mut n = s.len().min(max);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s[..n].to_owned()
    };
    let base = truncate(requested, 63);
    if !used.contains(base.as_str()) {
        return base;
    }
    for index in 1.. {
        let suffix = format!(".{index:03}");
        let name = truncate(&base, 63 - suffix.len()) + &suffix;
        if !used.contains(name.as_str()) {
            return name;
        }
    }
    unreachable!()
}
