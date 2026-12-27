use super::{Op, Rna, Targets, choice, object_author::{flag, require_active}};
use ba_core::dom::{Handle, NativeEngine, ShimError, spatial_mirror_vertices, topology_mirror_vertices};

macro_rules! key {
    ($id:literal, $keys:expr, $poll:ident, $run:expr) => {
        Op { id: concat!("object.shape_key_", $id), keys: $keys, poll: $poll, run: $run }
    };
}

/// `shape_key_mode_poll`: editable object data of any type, outside edit mode.
fn shape_key_mode(e: &NativeEngine, t: &Targets, mode: &str) -> bool { mode != "EDIT" && editable_data(e, t, mode) }

pub(super) const OPS: &[Op] = &[
    key!("add", &["from_mix"], shape_key_mode, |e, a, t, _| {
        let ob = require_active(e, t)?;
        // `BKE_object_shapekey_insert` adds nothing to other object types.
        if !matches!(e.value(ob)?.int("type"), 1..=3 | 22) { return Ok("CANCELLED"); }
        let from_mix = flag(a, "from_mix", true)?;
        let count = shape_blocks(e, ob)?.len();
        let name = if count == 0 { "Basis".into() } else { format!("Key {count}") };
        e.shape_key_add(ob, &name, from_mix)?;
        Ok("FINISHED")
    }),
    key!("apply_to_basis", &[], has_keys, |e, _, t, _| {
        let ob = require_active(e, t)?;
        if shape_blocks(e, ob)?.iter().any(|&k| e.value(k).is_ok_and(|v| v.int("flag") & 8 != 0)) {
            return Ok("CANCELLED");
        }
        e.apply_mesh_shape_key_mix(ob, true)?;
        Ok("FINISHED")
    }),
    key!("clear", &[], editable_data, |e, _, t, _| {
        let ob = require_active(e, t)?;
        let data = e.ptr(ob, "data")?.ok_or_else(|| ShimError::missing("object data"))?;
        if e.value(data)?.ptr("key") == 0 { return Ok("CANCELLED"); }
        let blocks = shape_blocks(e, ob)?;
        if blocks.is_empty() { return Ok("CANCELLED"); }
        for block in blocks {
            let row = e.value(block)?;
            let value = 0f32.max(row.float("slidermin")).min(row.float("slidermax"));
            e.set_f64(block, "value", f64::from(value))?;
        }
        Ok("FINISHED")
    }),
    key!("copy", &[], has_keys, |e, _, t, _| {
        // Every selected key but the basis is duplicated; only the copies stay selected.
        let ob = require_active(e, t)?;
        let active = e.value(ob)?.int("shapenr") - 1;
        let mut sources = Vec::new();
        for (index, block) in shape_blocks(e, ob)?.into_iter().enumerate() {
            let selected = index as i64 == active || e.value(block)?.int("flag") & 2 != 0;
            e.api_shape_property(block, "select", Some(false))?;
            if selected && index != 0 { sources.push(block); }
        }
        for block in sources {
            let copy = e.copy_mesh_shape_key(ob, block)?;
            e.api_shape_property(copy, "select", Some(true))?;
        }
        Ok("FINISHED")
    }),
    key!("lock", &["action"], keys_exist, |e, a, t, _| {
        let lock = choice(a, "action", "LOCK", &["LOCK", "UNLOCK"])? == "LOCK";
        for block in shape_blocks(e, require_active(e, t)?)? { e.set_bool(block, "lock_shape", lock)?; }
        Ok("FINISHED")
    }),
    key!("move", &["type"], has_keys, |e, a, t, _| {
        let ob = require_active(e, t)?;
        let direction = choice(a, "type", "TOP", &["TOP", "UP", "DOWN", "BOTTOM"])?;
        let mut blocks = shape_blocks(e, ob)?;
        if blocks.len() < 2 { return Ok("CANCELLED"); }
        let up = matches!(direction, "TOP" | "UP");
        let last = blocks.len() - 1;
        let mut bound = if up { 1 } else { last };
        let active = e.value(ob)?.int("shapenr");
        let selected = blocks.iter().enumerate().skip(1).filter_map(|(index, &block)| {
            (active == index as i64 + 1 || e.value(block).is_ok_and(|v| v.int("flag") & 2 != 0))
                .then_some(index)
        }).collect::<Vec<_>>();
        let mut changed = false;
        for i in 0..selected.len() {
            let from = selected[if up { i } else { selected.len() - 1 - i }];
            let to = match direction {
                "UP" => (from - 1).max(bound),
                "DOWN" => (from + 1).min(bound),
                _ => bound,
            };
            if up { bound += 1; } else { bound -= 1; }
            if from != to {
                e.move_mesh_shape_key(ob, &blocks, from, to)?;
                if up { blocks[to..=from].rotate_right(1); }
                else { blocks[from..=to].rotate_left(1); }
                changed = true;
            }
        }
        Ok(if changed { "FINISHED" } else { "CANCELLED" })
    }),
    key!("make_basis", &[], has_non_basis_key, |e, _, t, _| {
        let ob = require_active(e, t)?;
        let Some(block) = active_block(e, ob)? else { return Ok("CANCELLED"); };
        e.move_mesh_shape_key_to_basis(ob, block)?;
        Ok("FINISHED")
    }),
    key!("mirror", &["use_topology"], has_keys, |e, a, t, _| {
        let topology = flag(a, "use_topology", false)?;
        let ob = require_active(e, t)?;
        let Some(block) = active_block(e, ob)? else { return Ok("CANCELLED"); };
        if e.value(block)?.int("flag") & 8 != 0 { return Err(ShimError::invalid(format!("The active shape key of {} is locked", e.value(ob)?.id_name()))); }
        let mesh = e.mesh_read(ob)?;
        let input = e.key_block_points(block)?;
        if input.len() != mesh.positions.len() { return Err(ShimError::invalid("shape key and mesh point counts differ")); }
        let mut result = input.clone();
        let mirrored = if topology { topology_mirror_vertices(&mesh) } else { spatial_mirror_vertices(&mesh.positions) };
        for (i, j) in mirrored.into_iter().enumerate() {
            if let Some(j) = j { let [x, y, z] = input[j]; result[i] = [-x, y, z]; }
        }
        e.key_block_set_points_flat(block, result.as_flattened())?;
        Ok("FINISHED")
    }),
    Op { id: "object.join_shapes", keys: &["use_mirror"], poll: mesh, run: |e, a, t, w| copy_shapes(e, a, t, w, true) },
    Op { id: "object.update_shapes", keys: &["use_mirror"], poll: has_keys, run: |e, a, t, w| copy_shapes(e, a, t, w, false) },
    key!("remove", &["all", "apply_mix"], has_keys, |e, a, t, _| {
        let ob = require_active(e, t)?;
        let all = flag(a, "all", false)?;
        let apply = flag(a, "apply_mix", false)?;
        if all {
            if shape_blocks(e, ob)?.iter().any(|&k| e.value(k).is_ok_and(|v| v.int("flag") & 8 != 0)) {
                return Err(ShimError::invalid(format!("The object {} has locked shape keys", e.value(ob)?.id_name())));
            }
            if apply { e.apply_mesh_shape_key_mix(ob, false)?; } else { e.clear_mesh_shape_keys_operator(ob)?; }
        } else if let Some(block) = active_block(e, ob)? {
            if e.value(block)?.int("flag") & 8 != 0 { return Err(ShimError::invalid(format!("The active shape key of {} is locked", e.value(ob)?.id_name()))); }
            e.remove_mesh_shape_key_operator(ob, block)?;
        } else { return Ok("CANCELLED"); }
        Ok("FINISHED")
    }),
];

fn copy_shapes(e: &mut NativeEngine, a: &serde_json::Map<String, serde_json::Value>, t: &Targets, warnings: &mut Vec<String>, add: bool) -> Rna<&'static str> {
    let target = require_active(e, t)?;
    let mirror = flag(a, "use_mirror", false)?;
    let mesh = e.mesh_read(target)?;
    let selected = super::object_edit::editable_selection(e, t)?;
    let mut copies = Vec::new();
    for source in selected {
        if source == target || e.value(source)?.int("type") != 1 { continue; }
        let name = e.value(source)?.id_name().to_owned();
        let name = if mirror {
            if let Some(n) = name.strip_suffix(".L") { format!("{n}.R") }
            else if let Some(n) = name.strip_suffix(".R") { format!("{n}.L") }
            else {
                warnings.push("Selected objects' names must use .L or .R suffix".into());
                return Ok("CANCELLED");
            }
        } else { name };
        let mut eval_warnings = Vec::new();
        let evaluated = e.object_polygon_mesh(source, true, &mut eval_warnings)?;
        if let Some(warning) = eval_warnings.first() {
            return Err(ShimError::unsupported(format!("cannot evaluate source shape {name:?}: {warning}")));
        }
        let positions = if let Some(evaluated) = evaluated.filter(|m| m.positions.len() == mesh.positions.len()) {
            evaluated.positions
        } else { e.mesh_read(source)?.positions };
        if positions.len() != mesh.positions.len() {
            warnings.push("Selected meshes must have equal numbers of vertices".into());
            return Ok("CANCELLED");
        }
        copies.push((name, positions));
    }
    if copies.is_empty() {
        warnings.push("No source mesh objects selected".into());
        return Ok("CANCELLED");
    }
    let mut blocks = shape_blocks(e, target)?;
    let active = (e.value(target)?.int("shapenr") - 1).max(0) as i32;
    if blocks.is_empty() && add { blocks.push(e.shape_key_add(target, "Basis", false)?); }
    let mirror_map = mirror.then(|| spatial_mirror_vertices(&mesh.positions));
    let mut changed = false;
    for (name, mut positions) in copies {
        let key = if add { e.shape_key_add(target, &name, false)? } else {
            let Some(key) = blocks.iter().copied().find(|&key| e.value(key).is_ok_and(|k| k.string("name") == name)) else { continue; };
            key
        };
        if let Some(map) = &mirror_map {
            let source = positions.clone();
            for (j, index) in map.iter().copied().enumerate() {
                if let Some(index) = index {
                    let [x, y, z] = source[index];
                    positions[j] = [-x, y, z];
                }
            }
        }
        e.key_block_set_points_flat(key, positions.as_flattened())?;
        changed = true;
    }
    if !changed { return Err(ShimError::value("No name matches between selected objects and shape keys")); }
    if add { e.set_i32(target, "active_shape_key_index", active)?; }
    Ok("FINISHED")
}

fn mesh(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode != "EDIT" && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v|
        v.int("type") == 1 && v.ptr("id.lib") == 0 && v.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)))
}

/// `shape_key_poll`: any mode, a local object and local data.
fn editable_data(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| {
        v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0 && v.follow("data")
            .is_some_and(|d| d.ptr("id.lib") == 0 && d.ptr("id.override_library") == 0)
    }))
}

fn keys_exist(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable_data(e, t, mode) && t.active(e).is_some_and(|ob| e.value(ob).ok().and_then(|v| v.follow("data"))
        .is_some_and(|data| data.ptr("key") != 0))
}

fn has_keys(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mesh(e, t, mode) && t.active(e).is_some_and(|ob| e.value(ob).ok().and_then(|v| v.follow("data"))
        .is_some_and(|data| data.ptr("key") != 0))
}

fn has_non_basis_key(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    has_keys(e, t, mode) && t.active(e).is_some_and(|ob| {
        e.value(ob).is_ok_and(|v| v.int("shapenr") > 1)
            && active_block(e, ob).is_ok_and(|block| block.is_some())
    })
}

fn shape_blocks(e: &NativeEngine, ob: Handle) -> Rna<Vec<Handle>> {
    let mesh = e.ptr(ob, "data")?.ok_or_else(|| ShimError::missing("mesh data"))?;
    match e.ptr(mesh, "shape_keys")? {
        Some(key) => e.collection_items(key, "key_blocks"),
        None => Ok(Vec::new()),
    }
}

fn active_block(e: &NativeEngine, ob: Handle) -> Rna<Option<Handle>> {
    let i = (e.value(ob)?.int("shapenr") - 1).max(0) as usize;
    Ok(shape_blocks(e, ob)?.get(i).copied())
}
