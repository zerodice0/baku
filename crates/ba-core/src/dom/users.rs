//! Blender 5.3 compatible datablock user-count (`ID.users`) computation.
//!
//! Stock Blender 5.3 writes `ID.us = 0` into `.blend` files on disk and
//! recomputes real reference counts on load (`BKE_main_id_refcount_recompute`).
//! Computing live user counts directly from the document's references matches
//! Blender 5.3 for both loaded `.blend` files and in-memory edits without
//! mutating loaded file bytes.

use ba_blend::{Blend, Value};
use std::collections::{HashMap, HashSet};

const ID_FLAG_FAKEUSER: i64 = 1 << 9;

fn bump(counts: &mut HashMap<u64, i64>, known: &HashSet<u64>, target: u64) {
    if target != 0 && known.contains(&target) {
        *counts.entry(target).or_insert(0) += 1;
    }
}

fn count_material_slots(
    file: &Blend<'_>,
    value: Value<'_>,
    known: &HashSet<u64>,
    counts: &mut HashMap<u64, i64>,
) {
    let count = value.int("totcol");
    if count <= 0 {
        return;
    }
    let Some(bytes) = value.data("mat") else {
        return;
    };
    let header = file.header();
    let ptr_size = header.pointer_size;
    let slots = (count as usize).min(bytes.len() / ptr_size);
    for index in 0..slots {
        let at = index * ptr_size;
        let ptr = if ptr_size == 4 {
            let Some(raw) = bytes.get(at..at + 4).and_then(|s| s.try_into().ok()) else {
                break;
            };
            u64::from(header.endian.u32(raw))
        } else {
            let Some(raw) = bytes.get(at..at + 8).and_then(|s| s.try_into().ok()) else {
                break;
            };
            header.endian.u64(raw)
        };
        bump(counts, known, ptr);
    }
}

fn count_anim_data(value: Value<'_>, known: &HashSet<u64>, counts: &mut HashMap<u64, i64>) {
    let Some(adt) = value.follow("adt") else {
        return;
    };
    bump(counts, known, adt.ptr("action"));
    bump(counts, known, adt.ptr("tmpact"));
    let mut nested = Vec::new();
    for track in adt.list("nla_tracks") {
        for strip in track.list("strips") {
            bump(counts, known, strip.ptr("act"));
            if strip.ptr("strips.first") != 0 { nested.push(strip); }
        }
    }
    let mut visited = HashSet::new();
    while let Some(parent) = nested.pop() {
        if !visited.insert(parent.old()) { continue; }
        for strip in parent.list("strips") {
            bump(counts, known, strip.ptr("act"));
            if strip.ptr("strips.first") != 0 { nested.push(strip); }
        }
    }
}

fn count_node_tree(tree: Value<'_>, known: &HashSet<u64>, counts: &mut HashMap<u64, i64>) {
    count_anim_data(tree, known, counts);
    for node in tree.list("nodes") {
        bump(counts, known, node.ptr("id"));
    }
}

fn count_collection_links(
    collection: Value<'_>,
    known: &HashSet<u64>,
    counts: &mut HashMap<u64, i64>,
) {
    for link in collection.list("gobject") {
        bump(counts, known, link.ptr("ob"));
    }
    for child in collection.list("children") {
        bump(counts, known, child.ptr("collection"));
    }
}

fn count_modifiers(object: Value<'_>, known: &HashSet<u64>, counts: &mut HashMap<u64, i64>) {
    for constraint in object.list("constraints") {
        if let Some(data) = constraint.follow("data").filter(|data| data.ty() == "bTransformCacheConstraint") {
            bump(counts, known, data.ptr("cache_file"));
        }
    }
    for modifier in object.list("modifiers") {
        if modifier.field("cache_file").is_some() {
            bump(counts, known, modifier.ptr("cache_file"));
        }
        if modifier.field("node_group").is_some() {
            bump(counts, known, modifier.ptr("node_group"));
        }
        if modifier.field("texture").is_some() {
            bump(counts, known, modifier.ptr("texture"));
        }
        if modifier.field("mask_texture").is_some() {
            bump(counts, known, modifier.ptr("mask_texture"));
        }
    }
}

fn count_constraints(owner: Value<'_>, known: &HashSet<u64>, counts: &mut HashMap<u64, i64>) {
    if owner.field("constraints").is_none() {
        return;
    }
    for con in owner.list("constraints") {
        if let Some(data) = con.follow("data")
            && data.ty() == "bActionConstraint"
            && data.field("act").is_some()
        {
            bump(counts, known, data.ptr("act"));
        }
    }
}

fn count_id_properties(prop: Value<'_>, known: &HashSet<u64>, counts: &mut HashMap<u64, i64>) {
    const IDP_GROUP: i64 = 6;
    const IDP_ID: i64 = 7;
    const IDP_IDPARRAY: i64 = 9;
    match prop.int("type") {
        IDP_ID => bump(counts, known, prop.ptr("data.pointer")),
        IDP_GROUP => {
            for child in prop.list("data.group") {
                if child.ty() == "IDProperty" {
                    count_id_properties(child, known, counts);
                }
            }
        }
        IDP_IDPARRAY => {
            let len = usize::try_from(prop.int("len").max(0)).unwrap_or(0);
            if let Some(arr) = prop.follow("data.pointer") {
                for i in 0..len {
                    if let Some(elem) = arr.at(i) {
                        count_id_properties(elem, known, counts);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Compute exact Blender 5.3 `ID.users` counts for every top-level datablock in `file`.
pub(super) fn compute_id_users(file: &Blend<'_>) -> HashMap<u64, i64> {
    let mut known = HashSet::new();
    let mut id_codes: HashMap<u64, [u8; 2]> = HashMap::new();
    for block in file.blocks() {
        if block.code == *b"DATA" || block.code[2..] != [0, 0] || block.old == 0 {
            continue;
        }
        known.insert(block.old);
        id_codes.insert(block.old, [block.code[0], block.code[1]]);
    }

    let mut counts: HashMap<u64, i64> = HashMap::with_capacity(known.len());

    // Objects: Object.data, object-linked material slots, modifiers, animation data.
    // Note: in Blender 5.3, Object.parent, Scene.camera, Base.object, and
    // modifier/constraint Object targets are non-refcounting pointers (IDWALK_CB_NOP).
    for ob in file.ids("OB") {
        bump(&mut counts, &known, ob.ptr("data"));
        count_material_slots(file, ob, &known, &mut counts);
        count_modifiers(ob, &known, &mut counts);
        count_constraints(ob, &known, &mut counts);
        if let Some(pose) = ob.follow("pose") {
            for pchan in pose.list("chanbase") {
                count_constraints(pchan, &known, &mut counts);
                if let Some(prop) = pchan.follow("prop").filter(|p| p.ty() == "IDProperty") {
                    count_id_properties(prop, &known, &mut counts);
                }
            }
        }
        count_anim_data(ob, &known, &mut counts);
        if ob.field("instance_collection").is_some() {
            bump(&mut counts, &known, ob.ptr("instance_collection"));
        }
        if ob.field("light_linking").is_some()
            && let Some(ll) = ob.follow("light_linking")
        {
            bump(&mut counts, &known, ll.ptr("receiver_collection"));
            bump(&mut counts, &known, ll.ptr("blocker_collection"));
        }
        for psys in ob.list("particlesystem") {
            bump(&mut counts, &known, psys.ptr("part"));
        }
        if let Some(field) = ob.follow("pd") {
            bump(&mut counts, &known, field.ptr("tex"));
        }
    }

    // Data datablocks with material slots and/or animation data.
    for code in ["ME", "CU", "CV", "VO", "MB"] {
        for v in file.ids(code) {
            count_material_slots(file, v, &known, &mut counts);
            count_anim_data(v, &known, &mut counts);
            if v.field("key").is_some() {
                bump(&mut counts, &known, v.ptr("key"));
            }
            if v.field("texcomesh").is_some() {
                bump(&mut counts, &known, v.ptr("texcomesh"));
            }
        }
    }

    // Collections (top-level GR blocks).
    for col in file.ids("GR") {
        count_collection_links(col, &known, &mut counts);
        count_anim_data(col, &known, &mut counts);
    }

    // Scenes: embedded master_collection, world, compositing node group, animation data.
    for sc in file.ids("SC") {
        if let Some(master) = sc.follow("master_collection") {
            count_collection_links(master, &known, &mut counts);
        }
        bump(&mut counts, &known, sc.ptr("world"));
        bump(&mut counts, &known, sc.ptr("clip"));
        if sc.list("compositor_effects").next().is_none() && sc.field("compositing_node_group").is_some() {
            bump(&mut counts, &known, sc.ptr("compositing_node_group"));
        }
        for effect in sc.list("compositor_effects") {
            bump(&mut counts, &known, effect.ptr("node_group"));
            if let Some(properties) = effect.follow("system_properties") {
                count_id_properties(properties, &known, &mut counts);
            }
        }
        if let Some(tree) = sc.follow("nodetree").filter(|t| t.ty() == "bNodeTree") {
            count_node_tree(tree, &known, &mut counts);
        }
        if let Some(settings) = sc.follow("toolsettings") {
            for slot in ["imapaint", "vpaint", "wpaint", "sculpt", "gp_paint",
                "gp_vertexpaint", "gp_sculptpaint", "gp_weightpaint", "curves_sculpt"] {
                if let Some(tool) = settings.field(slot).and_then(|field| {
                    if slot == "imapaint" { Some(field) } else { field.follow("") }
                }) {
                    bump(&mut counts, &known, tool.ptr("paint.palette"));
                }
            }
            for field in ["imapaint.stencil", "imapaint.clone", "imapaint.canvas"] {
                bump(&mut counts, &known, settings.ptr(field));
            }
        }
        for vl in sc.list("view_layers") {
            for lineset in vl.list("freestyle_config.linesets") {
                bump(&mut counts, &known, lineset.ptr("linestyle"));
                bump(&mut counts, &known, lineset.ptr("group"));
            }
            if vl.field("mat_override").is_some() {
                bump(&mut counts, &known, vl.ptr("mat_override"));
            }
            if vl.field("world_override").is_some() {
                bump(&mut counts, &known, vl.ptr("world_override"));
            }
        }
        count_anim_data(sc, &known, &mut counts);
    }

    // Materials, Worlds, Lights: embedded node trees and animation data.
    for code in ["MA", "WO", "LA"] {
        for v in file.ids(code) {
            if let Some(tree) = v.follow("nodetree").filter(|t| t.ty() == "bNodeTree") {
                count_node_tree(tree, &known, &mut counts);
            }
            count_anim_data(v, &known, &mut counts);
        }
    }

    for brush in file.ids("BR") {
        bump(&mut counts, &known, brush.ptr("paint_curve"));
    }

    // Top-level NodeTrees.
    for nt in file.ids("NT") {
        count_node_tree(nt, &known, &mut counts);
    }

    for part in file.ids("PA") {
        count_anim_data(part, &known, &mut counts);
        bump(&mut counts, &known, part.ptr("instance_collection"));
        if let Some(weights) = part.follow("effector_weights") {
            bump(&mut counts, &known, weights.ptr("group"));
        }
        for name in ["pd", "pd2"] {
            if let Some(field) = part.follow(name) {
                bump(&mut counts, &known, field.ptr("tex"));
            }
        }
        if let Some(slots) = part.field("mtex") {
            for slot in (0..).map_while(|i| slots.at(i)) {
                if let Some(mapping) = slot.follow("") {
                    bump(&mut counts, &known, mapping.ptr("tex"));
                }
            }
        }
    }

    // Cameras, Armatures, ShapeKeys, CacheFiles, Speakers, LightProbes, Lattices.
    for code in ["CA", "AR", "KE", "CF", "SK", "LP", "LT", "PA"] {
        for v in file.ids(code) {
            if code == "CA" {
                bump(&mut counts, &known, v.ptr("custom_shader"));
            }
            count_anim_data(v, &known, &mut counts);
            if code == "CA" && v.field("bgpic").is_some() {
                for bg in v.list("bgpic") {
                    if bg.field("ima").is_some() {
                        bump(&mut counts, &known, bg.ptr("ima"));
                    }
                    if bg.field("clip").is_some() {
                        bump(&mut counts, &known, bg.ptr("clip"));
                    }
                }
            }
            if code == "LT" && v.field("key").is_some() {
                bump(&mut counts, &known, v.ptr("key"));
            }
        }
    }

    // Textures -> Image.
    for tex in file.ids("TE") {
        if tex.field("ima").is_some() {
            bump(&mut counts, &known, tex.ptr("ima"));
        }
        count_anim_data(tex, &known, &mut counts);
    }

    // Curves / Text objects referencing Fonts.
    for cu in file.ids("CU") {
        for field in ["vfont", "vfontb", "vfonti", "vfontbi"] {
            if cu.field(field).is_some() {
                bump(&mut counts, &known, cu.ptr(field));
            }
        }
    }

    for workspace in file.ids("WS") {
        for layout in workspace.list("layouts") {
            bump(&mut counts, &known, layout.ptr("screen"));
        }
    }

    // Fake-user flags and Library reference counts across all ID blocks.
    for (&old, &code) in &id_codes {
        let Some(v) = file.get(old) else {
            continue;
        };
        let (flag, tag, lib, stored_us, is_stub) = if v.ty() == "ID" {
            (v.int("flag"), v.int("tag"), v.ptr("lib"), v.int("us"), true)
        } else if let Some(id) = v.field("id").filter(|id| id.ty() == "ID") {
            (
                id.int("flag"),
                id.int("tag"),
                id.ptr("lib"),
                id.int("us"),
                false,
            )
        } else {
            continue;
        };
        if !is_stub {
            for field in ["id.properties", "id.system_properties"] {
                if let Some(prop) = v.follow(field).filter(|p| p.ty() == "IDProperty") {
                    count_id_properties(prop, &known, &mut counts);
                }
            }
        }
        let fake = i64::from(flag & ID_FLAG_FAKEUSER != 0);
        if tag & (1 << 4) != 0 {
            let count = counts.entry(old).or_insert(0);
            *count = (*count).max(1) + fake;
        } else if fake != 0 {
            *counts.entry(old).or_insert(0) += fake;
        }
        if matches!(&code, b"SC" | b"WM" | b"WS") {
            let entry = counts.entry(old).or_insert(0);
            if *entry == 0 {
                *entry = 1;
            }
        }
        if lib != 0 && code != *b"LI" {
            bump(&mut counts, &known, lib);
        }
        // Linked ID stubs (ty == "ID") may only carry their stored count.
        if is_stub && stored_us > 0 {
            let entry = counts.entry(old).or_insert(0);
            if *entry == 0 {
                *entry = stored_us;
            }
        }
    }

    counts
}