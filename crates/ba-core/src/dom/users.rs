//! Blender 5.3 datablock user counts. The reverse index finds candidate owners;
//! these traversal rules decide which pointers count and with what multiplicity.

use ba_blend::{Blend, Value};
use std::{collections::{HashMap, HashSet}, sync::{OnceLock, atomic::{AtomicU64, Ordering}}};

const ID_FLAG_FAKEUSER: i64 = 1 << 9;

/// Keep an exact result for the first queried ID without creating a map for
/// snapshots that only ask about their edited ID. Bulk readers share one recount.
#[derive(Default)]
pub(super) struct UserCounts {
    first: OnceLock<(u64, i64)>,
    bulk: OnceLock<HashMap<u64, i64>>,
    save_graph_revision: OnceLock<u64>,
}

impl super::NativeEngine {
    /// The exact-user cache and the save graph count different references but
    /// have the same invalidation boundary: only frame metadata, proven
    /// transform edits and ID names leave both graphs unchanged.
    pub fn save_graph_revision(&self) -> Option<u64> {
        if self.frame_eval_active || self.doc.tracking_result().is_some() {
            return None;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Some(*self.doc.users_cache.save_graph_revision.get_or_init(|| NEXT.fetch_add(1, Ordering::Relaxed)))
    }
}

impl UserCounts {
    pub(super) fn is_empty(&self) -> bool {
        self.first.get().is_none() && self.bulk.get().is_none()
    }

    pub(super) fn is_pristine(&self) -> bool {
        self.is_empty() && self.save_graph_revision.get().is_none()
    }

    fn cached(&self, old: u64) -> Option<i64> {
        self.bulk.get().map(|counts| counts.get(&old).copied().unwrap_or(0))
            .or_else(|| self.first.get().filter(|&&(key, _)| key == old).map(|&(_, count)| count))
    }

    pub(super) fn has_cached(&self, old: u64) -> bool {
        self.cached(old).is_some()
    }

    pub(super) fn exact(&self, file: &Blend<'_>, old: u64) -> i64 {
        if let Some(count) = self.cached(old) { return count; }
        if self.first.get().is_none() {
            let &(key, count) = self.first.get_or_init(|| (old, count_id_users(file, old)));
            if key == old { return count; }
        }
        count_id_users(file, old)
    }

    pub(super) fn at_least(&self, file: &Blend<'_>, old: u64, minimum: i64) -> bool {
        self.cached(old).map_or_else(|| id_has_users(file, old, minimum), |count| count >= minimum)
    }

    pub(super) fn all(&self, file: &Blend<'_>) -> &HashMap<u64, i64> {
        self.bulk.get_or_init(|| compute_id_users(file))
    }

    /// The first cached count that differs from a full recount: `(id, cached, full)`.
    pub(super) fn mismatch(&self, file: &Blend<'_>) -> Option<(u64, i64, i64)> {
        if self.is_empty() { return None; }
        let full = compute_id_users(file);
        let count = |old: &u64| full.get(old).copied().unwrap_or(0);
        self.first.get().map(|&(old, cached)| (old, cached, count(&old)))
            .into_iter()
            .chain(self.bulk.get().into_iter().flat_map(|bulk| {
                bulk.keys().chain(full.keys())
                    .map(|old| (*old, bulk.get(old).copied().unwrap_or(0), count(old)))
            }))
            .find(|&(_, cached, full)| cached != full)
    }
}

fn anim_data<'a>(value: Value<'a>, bump: &mut impl FnMut(u64)) {
    let Some(adt) = value.follow("adt") else { return };
    bump(adt.ptr("action"));
    bump(adt.ptr("tmpact"));
    let mut nested = Vec::new();
    let mut strip = |strip: Value<'a>, nested: &mut Vec<Value<'a>>| {
        bump(strip.ptr("act"));
        if strip.ptr("strips.first") != 0 { nested.push(strip); }
    };
    for track in adt.list("nla_tracks") {
        for child in track.list("strips") { strip(child, &mut nested); }
    }
    let mut visited = HashSet::new();
    while let Some(parent) = nested.pop() {
        if !visited.insert(parent.old()) { continue; }
        for child in parent.list("strips") { strip(child, &mut nested); }
    }
}

fn node_tree(tree: Value<'_>, bump: &mut impl FnMut(u64)) {
    anim_data(tree, bump);
    for node in tree.list("nodes") { bump(node.ptr("id")); }
}

fn collection_links(collection: Value<'_>, bump: &mut impl FnMut(u64)) {
    for link in collection.list("gobject") { bump(link.ptr("ob")); }
    for child in collection.list("children") { bump(child.ptr("collection")); }
}

fn object_modifiers(object: Value<'_>, bump: &mut impl FnMut(u64)) {
    for con in object.list("constraints") {
        if let Some(data) = con.follow("data").filter(|data| data.ty() == "bTransformCacheConstraint") {
            bump(data.ptr("cache_file"));
        }
    }
    for modifier in object.list("modifiers") {
        for field in ["cache_file", "node_group", "texture", "mask_texture"] {
            bump(modifier.ptr(field));
        }
    }
}

fn action_constraints(owner: Value<'_>, bump: &mut impl FnMut(u64)) {
    for con in owner.list("constraints") {
        if let Some(data) = con.follow("data").filter(|data| data.ty() == "bActionConstraint") {
            bump(data.ptr("act"));
        }
    }
}

fn id_properties(prop: Value<'_>, bump: &mut impl FnMut(u64)) {
    match prop.int("type") {
        7 => bump(prop.ptr("data.pointer")), // IDP_ID
        6 => { // IDP_GROUP
            for child in prop.list("data.group").filter(|child| child.ty() == "IDProperty") {
                id_properties(child, bump);
            }
        }
        9 => { // IDP_IDPARRAY
            let len = usize::try_from(prop.int("len").max(0)).unwrap_or(0);
            if let Some(arr) = prop.follow("data.pointer") {
                for i in 0..len {
                    if let Some(elem) = arr.at(i) { id_properties(elem, bump); }
                }
            }
        }
        _ => {}
    }
}

fn scene_refs(scene: Value<'_>, bump: &mut impl FnMut(u64)) {
    if let Some(master) = scene.follow("master_collection") { collection_links(master, bump); }
    bump(scene.ptr("world"));
    bump(scene.ptr("clip"));
    let mut effects = scene.list("compositor_effects").peekable();
    if effects.peek().is_none() { bump(scene.ptr("compositing_node_group")); }
    for effect in effects {
        bump(effect.ptr("node_group"));
        if let Some(properties) = effect.follow("system_properties") { id_properties(properties, bump); }
    }
    if let Some(tree) = scene.follow("nodetree").filter(|tree| tree.ty() == "bNodeTree") {
        node_tree(tree, bump);
    }
    if let Some(settings) = scene.follow("toolsettings") {
        for slot in ["imapaint", "vpaint", "wpaint", "sculpt", "gp_paint", "gp_vertexpaint",
            "gp_sculptpaint", "gp_weightpaint", "curves_sculpt"] {
            if let Some(tool) = settings.field(slot).and_then(|field| {
                if slot == "imapaint" { Some(field) } else { field.follow("") }
            }) {
                bump(tool.ptr("paint.palette"));
            }
        }
        for field in ["imapaint.stencil", "imapaint.clone", "imapaint.canvas"] { bump(settings.ptr(field)); }
    }
    for vl in scene.list("view_layers") {
        for lineset in vl.list("freestyle_config.linesets") {
            bump(lineset.ptr("linestyle"));
            bump(lineset.ptr("group"));
        }
        bump(vl.ptr("mat_override"));
        bump(vl.ptr("world_override"));
    }
    anim_data(scene, bump);
}

fn id_fields(value: Value<'_>) -> Option<(Value<'_>, bool)> {
    if value.ty() == "ID" { Some((value, true)) }
    else { Some((value.field("id").filter(|id| id.ty() == "ID")?, false)) }
}

fn visit_owner(value: Value<'_>, code: [u8; 4], mut bump: impl FnMut(u64)) {
    let owner = value.old();
    // Object.parent, Scene.camera, Base.object and ordinary constraint or
    // modifier object targets do not count (IDWALK_CB_NOP).
    match &code {
        b"OB\0\0" => {
            bump(value.ptr("data"));
            value.file().id_material_pointers(owner).for_each(&mut bump);
            object_modifiers(value, &mut bump);
            action_constraints(value, &mut bump);
            if let Some(pose) = value.follow("pose") {
                for pchan in pose.list("chanbase") {
                    action_constraints(pchan, &mut bump);
                    if let Some(prop) = pchan.follow("prop").filter(|p| p.ty() == "IDProperty") {
                        id_properties(prop, &mut bump);
                    }
                }
            }
            anim_data(value, &mut bump);
            bump(value.ptr("instance_collection"));
            if let Some(ll) = value.follow("light_linking") {
                bump(ll.ptr("receiver_collection"));
                bump(ll.ptr("blocker_collection"));
            }
            for psys in value.list("particlesystem") { bump(psys.ptr("part")); }
            if let Some(field) = value.follow("pd") { bump(field.ptr("tex")); }
        }
        b"ME\0\0" | b"CU\0\0" | b"CV\0\0" | b"VO\0\0" | b"MB\0\0" => {
            value.file().id_material_pointers(owner).for_each(&mut bump);
            anim_data(value, &mut bump);
            bump(value.ptr("key"));
            bump(value.ptr("texcomesh"));
            if code == *b"CU\0\0" {
                for field in ["vfont", "vfontb", "vfonti", "vfontbi"] { bump(value.ptr(field)); }
            }
        }
        b"GR\0\0" => { collection_links(value, &mut bump); anim_data(value, &mut bump); }
        b"SC\0\0" => scene_refs(value, &mut bump),
        b"MA\0\0" | b"WO\0\0" | b"LA\0\0" => {
            if let Some(tree) = value.follow("nodetree").filter(|tree| tree.ty() == "bNodeTree") {
                node_tree(tree, &mut bump);
            }
            anim_data(value, &mut bump);
        }
        b"BR\0\0" => bump(value.ptr("paint_curve")),
        b"NT\0\0" => node_tree(value, &mut bump),
        b"PA\0\0" => {
            anim_data(value, &mut bump);
            bump(value.ptr("instance_collection"));
            if let Some(weights) = value.follow("effector_weights") { bump(weights.ptr("group")); }
            for field in ["pd", "pd2"] {
                if let Some(field) = value.follow(field) { bump(field.ptr("tex")); }
            }
            if let Some(slots) = value.field("mtex") {
                for mapping in (0..).map_while(|i| slots.at(i)).filter_map(|slot| slot.follow("")) {
                    bump(mapping.ptr("tex"));
                }
            }
            // ParticleSettings was visited both for particle fields and for
            // animation in the full recount; keep that multiplicity.
            anim_data(value, &mut bump);
        }
        b"CA\0\0" => {
            bump(value.ptr("custom_shader"));
            anim_data(value, &mut bump);
            for bg in value.list("bgpic") {
                bump(bg.ptr("ima"));
                bump(bg.ptr("clip"));
            }
        }
        b"AR\0\0" | b"KE\0\0" | b"CF\0\0" | b"SK\0\0" | b"LP\0\0" | b"LT\0\0" => {
            anim_data(value, &mut bump);
            if code == *b"LT\0\0" { bump(value.ptr("key")); }
        }
        b"TE\0\0" => { bump(value.ptr("ima")); anim_data(value, &mut bump); }
        b"WS\0\0" => {
            for layout in value.list("layouts") { bump(layout.ptr("screen")); }
        }
        _ => {}
    }
    if let Some((id, stub)) = id_fields(value) {
        if !stub {
            for field in ["properties", "system_properties"] {
                if let Some(prop) = id.follow(field).filter(|p| p.ty() == "IDProperty") {
                    id_properties(prop, &mut bump);
                }
            }
        }
        if code != *b"LI\0\0" { bump(id.ptr("lib")); }
    }
}

fn is_id(code: [u8; 4], old: u64) -> bool {
    old != 0 && code[2..] == [0, 0]
}

fn finish_count(id: Value<'_>, stub: bool, code: [u8; 4], count: i64) -> i64 {
    let fake = i64::from(id.int("flag") & ID_FLAG_FAKEUSER != 0);
    let extra = i64::from(id.int("tag") & (1 << 4) != 0);
    let built_in = i64::from(matches!(&code, b"SC\0\0" | b"WM\0\0" | b"WS\0\0"));
    let count = (count.max(extra) + fake).max(built_in);
    if count == 0 && stub { id.int("us").max(0) } else { count }
}

/// Exact Blender 5.3 user counts for all IDs. Used for bulk operations only.
pub(super) fn compute_id_users(file: &Blend<'_>) -> HashMap<u64, i64> {
    let mut counts = HashMap::new();
    file.visit_file_owners(|block, _| {
        if is_id(block.code, block.old) && let Some(value) = file.get(block.old) {
            visit_owner(value, block.code, |addr| {
                if file.id_block_meta(addr).is_some_and(|meta| is_id(meta.code, addr)) {
                    *counts.entry(addr).or_insert(0) += 1;
                }
            });
        }
    });
    file.visit_file_owners(|block, _| {
        if is_id(block.code, block.old)
            && let Some((id, stub)) = file.get(block.old).and_then(id_fields)
        {
            let count = finish_count(id, stub, block.code, counts.get(&block.old).copied().unwrap_or(0));
            if count != 0 { counts.insert(block.old, count); }
        }
    });
    counts
}

fn visit_user_owner(file: &Blend<'_>, owner: u64, old: u64, count: &mut i64) {
    if let Some((value, block)) = file.get(owner).zip(file.id_block_meta(owner))
        && is_id(block.code, owner)
    {
        visit_owner(value, block.code, |addr| *count += i64::from(addr == old));
    }
}

fn walk_shared_roots(file: &Blend<'_>, old: u64, stop_at: i64, mut count: i64) -> i64 {
    let owners: HashSet<_> = file.pointer_blocks(old).map(|hit| hit.owner).collect();
    let shared_roots = owners.iter().copied().filter(|&owner| file.id_block_meta(owner).is_some_and(|block|
        matches!(&block.code, b"GR\0\0" | b"NT\0\0")
    )).collect();
    let mut extra_owners = HashSet::new();
    // A scene can traverse a top-level collection as its master, or an ID can
    // traverse a top-level node tree as its embedded tree. Count that walk as
    // well as the top-level walk. Ordinary ID references are not followed.
    for (root, refs) in file.id_referrers_to(&shared_roots) {
        for hit in refs {
            if hit.meta.code == *b"DATA" { continue; }
            let Some(value) = file.get(hit.owner) else { continue };
            if hit.meta.code == *b"SC\0\0" && value.ptr("master_collection") == root
                || matches!(&hit.meta.code, b"SC\0\0" | b"MA\0\0" | b"WO\0\0" | b"LA\0\0")
                    && value.ptr("nodetree") == root
            {
                if !owners.contains(&hit.owner) && extra_owners.insert(hit.owner) {
                    visit_user_owner(file, hit.owner, old, &mut count);
                    if count >= stop_at { return count; }
                }
            }
        }
    }
    count
}

/// The reverse index is deliberately broader than IDWALK_CB_USER. Walk each
/// candidate owner once, using exactly the same logic as the bulk recount.
fn count_one(file: &Blend<'_>, old: u64, stop_at: i64) -> i64 {
    let Some(meta) = file.id_block_meta(old).filter(|meta| is_id(meta.code, old)) else { return 0 };
    let mut count = 0;
    let mut last_owner = None;
    let mut shared_roots = false;
    for hit in file.pointer_blocks(old) {
        if file.dna().structure(hit.meta.sdna).is_some_and(|s| {
            matches!(s.name.as_str(), "ViewLayer" | "FreestyleLineSet" | "WorkSpaceLayout")
        }) {
            // ViewLayers (including their linesets) and workspace layouts can
            // be reached through the global DATA map by a different root.
            return compute_id_users(file).get(&old).copied().unwrap_or(0);
        }
        if last_owner != Some(hit.owner) {
            last_owner = Some(hit.owner);
            shared_roots |= file.id_block_meta(hit.owner).is_some_and(|block| {
                matches!(&block.code, b"GR\0\0" | b"NT\0\0")
            });
            visit_user_owner(file, hit.owner, old, &mut count);
            if count >= stop_at { return count; }
        }
    }
    if shared_roots { count = walk_shared_roots(file, old, stop_at, count); }
    file.get(old).and_then(id_fields)
        .map_or(count, |(id, stub)| finish_count(id, stub, meta.code, count))
}

pub(super) fn count_id_users(file: &Blend<'_>, old: u64) -> i64 {
    count_one(file, old, i64::MAX)
}

pub(super) fn id_has_users(file: &Blend<'_>, old: u64, minimum: i64) -> bool {
    count_one(file, old, minimum) >= minimum
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Edit, Handle, Kind, NativeEngine, Result};

    #[test]
    fn extra_and_fake_users_follow_blender_5_3_with_properties_and_linked_stubs() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let mesh = engine.create(Kind::Mesh, "Owner")?;
        let extra = engine.create(Kind::Material, "Extra")?;
        let fake = engine.create(Kind::Material, "ExtraFake")?;
        let library = engine.create(Kind::Library, "Reference")?;
        let linked = engine.edit(|edit| {
            edit.int(extra.key, "id.tag", 1 << 4)?;
            edit.int(fake.key, "id.tag", 1 << 4)?;
            edit.int(fake.key, "id.flag", ID_FLAG_FAKEUSER)?;
            let dna = edit.file.dna();
            let sdna = dna.find("ID").unwrap();
            let size = dna.structure(sdna).unwrap().size;
            let linked = edit.add_raw_id(*b"ID\0\0", sdna, 1, size, &vec![0; size])?;
            edit.string(linked, "name", "MALinkedOracle")?;
            edit.int(linked, "us", 1)?;
            edit.ptr(linked, "lib", library.old())?;
            let props = edit.add(mesh.old(), "IDProperty", 1)?;
            edit.int(props, "type", 6)?;
            edit.ptr(mesh.key, "id.properties", props.old())?;
            for addr in [extra.old(), fake.old(), extra.old(), fake.old(), linked.old()] {
                let prop = edit.add(mesh.old(), "IDProperty", 1)?;
                edit.int(prop, "type", 7)?;
                edit.ptr(prop, "data.pointer", addr)?;
                edit.push(props, "data.group", prop)?;
            }
            Ok(linked.old())
        })?;
        let all = compute_id_users(engine.document());
        // Blender 5.3.1: setting use_extra_user before assigning the two
        // properties does not make a third real user. Fake adds one user.
        for (old, expected) in [(extra.old(), 2), (fake.old(), 3), (linked, 1), (library.old(), 1)] {
            assert_eq!(engine.doc.id_users(old), expected);
            assert_eq!(all[&old], expected);
        }
        Ok(())
    }

    #[test]
    fn shared_master_collection_counts_each_walk_but_not_the_parent_pointer() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let scene = engine.active_scene()?;
        let collection = engine.create(Kind::Collection, "SharedMaster")?;
        let object = engine.create(Kind::Object, "Counted")?;
        let child = engine.create(Kind::Object, "Child")?;
        engine.edit(|edit| {
            let member = edit.add(collection.old(), "CollectionObject", 1)?;
            edit.ptr(member, "ob", object.old())?;
            edit.push(collection.key, "gobject", member)?;
            edit.ptr(scene.key, "master_collection", collection.old())?;
            edit.ptr(child.key, "parent", object.old())?;
            Ok(())
        })?;
        assert_eq!(compute_id_users(engine.document())[&object.old()], 2);
        assert_eq!(engine.doc.id_users(object.old()), 2);
        assert!(engine.doc.has_id_users(object.old(), 2));
        assert!(!engine.doc.has_id_users(object.old(), 3));
        Ok(())
    }

    #[test]
    fn id_users_match_bulk_after_slot_and_property_edits() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let mesh = engine.create(Kind::Mesh, "CountedMesh")?;
        let a = engine.create(Kind::Material, "Duplicate")?;
        let b = engine.create(Kind::Material, "Replacement")?;
        let checkpoint = engine.checkpoint();

        let slots = |edit: &mut Edit<'_>, a: Handle, b: Handle, n| -> Result<()> {
            let bytes: Vec<_> = [a.old(), a.old(), b.old()].into_iter().flat_map(u64::to_le_bytes).collect();
            let raw = edit.raw(mesh.old(), &bytes)?;
            edit.ptr(mesh.key, "mat", raw.old())?;
            edit.int(mesh.key, "totcol", n)?;
            Ok(())
        };
        engine.edit(|edit| {
            slots(edit, a, b, 2)?;
            edit.int(a.key, "id.flag", ID_FLAG_FAKEUSER)?;
            edit.int(b.key, "id.tag", 1 << 4)?;
            let prop = edit.add(mesh.old(), "IDProperty", 1)?;
            edit.int(prop, "type", 7)?;
            edit.ptr(prop, "data.pointer", a.old())?;
            edit.ptr(mesh.key, "id.properties", prop.old())?;
            Ok(())
        })?;
        assert_eq!(engine.doc.id_users(a.old()), 4);
        assert_eq!(engine.doc.id_users(b.old()), 1);
        assert!(engine.doc.has_id_users(a.old(), 4));
        assert!(!engine.doc.has_id_users(b.old(), 2));

        let read_all = |file: &Blend<'_>| {
            let counts = compute_id_users(file);
            file.visit_file_owners(|block, _| {
                if is_id(block.code, block.old) {
                    let expected = counts.get(&block.old).copied().unwrap_or(0);
                    assert_eq!(count_id_users(file, block.old), expected, "{:?} at {:#x}", block.code, block.old);
                    assert_eq!(id_has_users(file, block.old, 2), expected >= 2);
                }
            });
            counts
        };
        let mut random = 0u32;
        for _ in 0..24 {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = i64::from((random >> 24) % 4);
            engine.edit(|edit| {
                let (first, last) = if random & (1 << 16) == 0 { (a, b) } else { (b, a) };
                slots(edit, first, last, n)?;
                let prop = edit.value(mesh.key)?.ptr("id.properties");
                edit.ptr(crate::dom::Key::data(mesh.old(), prop), "data.pointer", last.old())?;
                Ok(())
            })?;
            let original = read_all(engine.document());
            let saved = engine.document().to_bytes(ba_blend::Compression::Raw)?;
            assert_eq!(read_all(&Blend::from_raw(saved)?), original);
        }
        engine.restore(&checkpoint)?;
        assert_eq!(engine.doc.id_users(a.old()), 0);
        assert_eq!(engine.doc.id_users(b.old()), 0);
        Ok(())
    }
}
