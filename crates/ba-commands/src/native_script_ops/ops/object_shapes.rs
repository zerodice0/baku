use super::{Op, Rna, Targets, choice, object_author::{flag, require_active}, object_weights::x_mirror};
use ba_core::dom::{Handle, NativeEngine, ShimError};

macro_rules! key {
    ($id:literal, $keys:expr, $poll:ident, $run:expr) => {
        Op { id: concat!("object.shape_key_", $id), keys: $keys, poll: $poll, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    key!("add", &["from_mix"], mesh, |e, a, t, _| {
        let ob = require_active(e, t)?;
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
    key!("clear", &[], has_keys, |e, _, t, _| {
        for block in shape_blocks(e, require_active(e, t)?)? { e.set_f64(block, "value", 0.0)?; }
        Ok("FINISHED")
    }),
    key!("copy", &[], has_keys, |e, _, t, _| {
        let ob = require_active(e, t)?;
        let Some(block) = active_block(e, ob)? else { return Ok("CANCELLED"); };
        e.copy_mesh_shape_key(ob, block)?;
        Ok("FINISHED")
    }),
    key!("lock", &["action"], has_keys, |e, a, t, _| {
        let lock = choice(a, "action", "LOCK", &["LOCK", "UNLOCK"])? == "LOCK";
        for block in shape_blocks(e, require_active(e, t)?)? { e.set_bool(block, "lock_shape", lock)?; }
        Ok("FINISHED")
    }),
    key!("move", &["type"], has_keys, |e, a, t, _| {
        let ob = require_active(e, t)?;
        let direction = choice(a, "type", "TOP", &["TOP", "UP", "DOWN", "BOTTOM"])?;
        let blocks = shape_blocks(e, ob)?;
        let from = (e.value(ob)?.int("shapenr") - 1).max(0) as usize;
        if from == 0 || from >= blocks.len() { return Ok("CANCELLED"); }
        let to = match direction {
            "TOP" => 1,
            "UP" => (from - 1).max(1),
            "DOWN" => (from + 1).min(blocks.len() - 1),
            _ => blocks.len() - 1,
        };
        if from != to { e.move_mesh_shape_key(ob, &blocks, from, to)?; }
        Ok("FINISHED")
    }),
    key!("make_basis", &[], has_keys, |e, _, t, _| {
        let ob = require_active(e, t)?;
        let Some(block) = active_block(e, ob)? else { return Ok("CANCELLED"); };
        e.move_mesh_shape_key_to_basis(ob, block)?;
        Ok("FINISHED")
    }),
    key!("mirror", &["use_topology"], has_keys, |e, a, t, _| {
        if flag(a, "use_topology", false)? { return Err(ShimError::unsupported("use_topology=true: topology mirror is not supported")); }
        let ob = require_active(e, t)?;
        let Some(block) = active_block(e, ob)? else { return Ok("CANCELLED"); };
        if e.value(block)?.int("flag") & 8 != 0 { return Err(ShimError::invalid(format!("The active shape key of {} is locked", e.value(ob)?.id_name()))); }
        let mesh = e.mesh_read(ob)?;
        let input = e.key_block_points(block)?;
        if input.len() != mesh.positions.len() { return Err(ShimError::invalid("shape key and mesh point counts differ")); }
        let mut result = input.clone();
        for (i, j) in x_mirror(&mesh.positions).into_iter().enumerate() {
            if let Some(j) = j { let [x, y, z] = input[j]; result[i] = [-x, y, z]; }
        }
        e.key_block_set_points_flat(block, result.as_flattened())?;
        Ok("FINISHED")
    }),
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

fn mesh(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode != "EDIT" && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v|
        v.int("type") == 1 && v.ptr("id.lib") == 0 && v.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)))
}

fn has_keys(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mesh(e, t, mode) && t.active(e).is_some_and(|ob| e.value(ob).ok().and_then(|v| v.follow("data"))
        .is_some_and(|data| data.ptr("key") != 0))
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
