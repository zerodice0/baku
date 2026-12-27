//! Hashing for Blender's packed linked-ID archives. The source file hash is
//! of the original encoded file, not of a reserialized dependency closure.
use super::{Error, Result, Value};
use std::collections::{HashMap, HashSet};
use twox_hash::XxHash3_128;

#[path = "packed_dependencies.rs"]
mod deps;

const NULL_LINK: u32 = 452942579;
const CYCLIC_LINK: u32 = 234632342;
const MAX_DEPTH: usize = 256;

pub(super) fn source_hash(bytes: &[u8]) -> u128 { XxHash3_128::oneshot(bytes) }

pub(super) fn hash_bytes(hash: u128) -> [u8; 16] {
    // XXH128_hash_t is two native-endian uint64_t values, low half first.
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&(hash as u64).to_ne_bytes());
    bytes[8..].copy_from_slice(&((hash >> 64) as u64).to_ne_bytes());
    bytes
}

pub(super) fn stored_hash(id: Value<'_>) -> Option<u128> {
    let bytes = id.field("deep_hash")?.bytes();
    let low = u64::from_ne_bytes(bytes.get(..8)?.try_into().ok()?);
    let high = u64::from_ne_bytes(bytes.get(8..16)?.try_into().ok()?);
    let hash = u128::from(low) | (u128::from(high) << 64);
    (hash != 0).then_some(hash)
}

pub(super) struct Hashes<'a> {
    file: &'a crate::Blend<'a>,
    source: u128,
    computed: HashMap<u64, u128>,
    visiting: HashSet<u64>,
}

impl<'a> Hashes<'a> {
    pub(super) fn new(file: &'a crate::Blend<'a>, source: u128, computed: HashMap<u64, u128>) -> Self {
        Self { file, source, computed, visiting: HashSet::new() }
    }

    pub(super) fn deep(&mut self, old: u64) -> Result<u128> {
        if let Some(&hash) = self.computed.get(&old) { return Ok(hash); }
        if self.visiting.len() >= MAX_DEPTH { return Err(Error::Invalid("packed ID dependency graph is too deep")); }
        let file = self.file;
        let value = file.get(old).ok_or(Error::Invalid("missing packed ID hash dependency"))?;
        let id = if value.ty() == "ID" { value } else { value.field("id").ok_or(Error::Invalid("expected packed ID"))? };
        if let Some(hash) = stored_hash(id) {
            self.computed.insert(old, hash);
            return Ok(hash);
        }
        if id.ptr("lib") != 0 { return Err(Error::Invalid("unresolved packed library dependency")); }
        let mut shallow = XxHash3_128::new();
        shallow.write(id.string("name").as_bytes());
        shallow.write(&hash_bytes(self.source));
        let mut hash = XxHash3_128::new();
        hash.write(&hash_bytes(shallow.finish_128()));
        self.visiting.insert(old);
        let walked = visit_id(value, &mut |target| {
            if target == 0 { hash.write(&NULL_LINK.to_ne_bytes()); }
            else if self.visiting.contains(&target) { hash.write(&CYCLIC_LINK.to_ne_bytes()); }
            else { hash.write(&hash_bytes(self.deep(target)?)); }
            Ok(())
        }, 0);
        self.visiting.remove(&old);
        walked?;
        let hash = hash.finish_128();
        self.computed.insert(old, hash);
        Ok(hash)
    }
}

type LinkVisitor<'a> = dyn FnMut(u64) -> Result<()> + 'a;

fn fields(record: Value<'_>, fields: &[&str], visit: &mut LinkVisitor<'_>) -> Result<()> {
    for field in fields { visit(record.ptr(field))?; }
    Ok(())
}

fn property(value: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    if depth >= MAX_DEPTH { return Err(Error::Invalid("packed ID properties are too deeply nested")); }
    match value.int("type") {
        6 => for entry in value.list("data.group") { property(entry, visit, depth + 1)?; },
        7 => visit(value.ptr("data.pointer"))?,
        5 if value.int("subtype") == 6 => {
            for old in value.pointers("data.pointer").take(value.int("len").max(0) as usize) {
                if let Some(item) = value.get(old) { property(item, visit, depth + 1)?; }
            }
        }
        9 => for item in value.array("data.pointer") { property(item, visit, depth + 1)?; },
        _ => {}
    }
    Ok(())
}

fn props(value: Value<'_>, names: &[&str], visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    for name in names {
        if let Some(property_value) = value.follow(name) { property(property_value, visit, depth + 1)?; }
    }
    Ok(())
}

fn driver(curve: Value<'_>, visit: &mut LinkVisitor<'_>) -> Result<()> {
    if let Some(driver) = curve.follow("driver") {
        for var in driver.list("variables") {
            if let Some(targets) = var.field("targets") {
                for i in 0..var.int("num_targets").clamp(0, 8) as usize {
                    visit(targets.at(i).map_or(0, |target| target.ptr("id")))?;
                }
            }
        }
    }
    Ok(())
}

fn strips(parent: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    if depth >= MAX_DEPTH { return Err(Error::Invalid("packed NLA is too deeply nested")); }
    for strip in parent.list("strips") {
        visit(strip.ptr("act"))?;
        for curve in strip.list("fcurves") { driver(curve, visit)?; }
        strips(strip, visit, depth + 1)?;
    }
    Ok(())
}

fn socket_default(socket: Value<'_>, member: &str, visit: &mut LinkVisitor<'_>) -> Result<()> {
    if let Some(default) = socket.follow(member) {
        if matches!(default.ty(), "bNodeSocketValueObject" | "bNodeSocketValueImage"
            | "bNodeSocketValueCollection" | "bNodeSocketValueTexture" | "bNodeSocketValueMaterial"
            | "bNodeSocketValueFont" | "bNodeSocketValueScene" | "bNodeSocketValueText"
            | "bNodeSocketValueMask" | "bNodeSocketValueSound")
        { visit(default.ptr("value"))?; }
    }
    Ok(())
}

fn interface_panel(panel: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    if depth >= MAX_DEPTH { return Err(Error::Invalid("packed node interface is too deeply nested")); }
    for address in panel.pointers("items_array").take(panel.int("items_num").max(0) as usize) {
        let item = panel.get(address).ok_or(Error::Invalid("missing packed interface item"))?;
        match item.ty() {
            "bNodeTreeInterfacePanel" => interface_panel(item, visit, depth + 1)?,
            "bNodeTreeInterfaceSocket" => {
                props(item, &["properties"], visit, depth)?;
                socket_default(item, "socket_data", visit)?;
            }
            _ => return Err(Error::Invalid("invalid packed node interface item")),
        }
    }
    Ok(())
}

fn node_tree(tree: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    visit(tree.ptr("gpd"))?;
    for node in tree.list("nodes") {
        visit(node.ptr("id"))?;
        props(node, &["prop", "system_properties"], visit, depth)?;
        for socket in node.list("inputs").chain(node.list("outputs")) {
            props(socket, &["prop"], visit, depth)?;
            socket_default(socket, "default_value", visit)?;
        }
    }
    if let Some(root) = tree.field("tree_interface.root_panel") { interface_panel(root, visit, depth)?; }
    Ok(())
}

fn materials(value: Value<'_>, visit: &mut LinkVisitor<'_>) -> Result<()> {
    let count = value.int("totcol").max(0) as usize;
    if count != 0 {
        let mut slots = value.pointers("mat");
        for _ in 0..count { visit(slots.next().unwrap_or(0))?; }
    }
    Ok(())
}

fn constraints(owner: Value<'_>, visit: &mut LinkVisitor<'_>) -> Result<()> {
    for constraint in owner.list("constraints") {
        if let Some(data) = constraint.follow("data") {
            let members: &[&str] = match data.ty() {
                "bKinematicConstraint" => &["tar", "poletar"],
                "bActionConstraint" => &["tar", "act"],
                "bFollowTrackConstraint" => &["clip", "camera", "depth_ob"],
                "bCameraSolverConstraint" => &["clip"],
                "bObjectSolverConstraint" => &["clip", "camera"],
                "bTransformCacheConstraint" => &["cache_file"],
                "bShrinkwrapConstraint" | "bGeometryAttributeConstraint" => &["target"],
                "bArmatureConstraint" => {
                    for target in data.list("targets") { visit(target.ptr("tar"))?; }
                    &[]
                }
                "bSplineIKConstraint" | "bTrackToConstraint" | "bRotateLikeConstraint"
                | "bLocateLikeConstraint" | "bSizeLikeConstraint" | "bTransLikeConstraint"
                | "bMinMaxConstraint" | "bLockTrackConstraint" | "bDampTrackConstraint"
                | "bFollowPathConstraint" | "bStretchToConstraint" | "bClampToConstraint"
                | "bChildOfConstraint" | "bTransformConstraint" | "bPivotConstraint"
                | "bDistLimitConstraint" => &["tar"],
                "bSameVolumeConstraint" | "bLocLimitConstraint" | "bRotLimitConstraint"
                | "bSizeLimitConstraint" => &[],
                _ => return Err(Error::Invalid("packed constraint dependency traversal is not supported")),
            };
            fields(data, members, visit)?;
        }
        visit(constraint.ptr("space_object"))?;
    }
    Ok(())
}

fn bones(parent: Value<'_>, list: &str, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    if depth >= MAX_DEPTH { return Err(Error::Invalid("packed armature is too deeply nested")); }
    for bone in parent.list(list) {
        props(bone, &["prop", "system_properties"], visit, depth)?;
        bones(bone, "childbase", visit, depth + 1)?;
    }
    Ok(())
}

fn grease_layers(group: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    if depth >= MAX_DEPTH { return Err(Error::Invalid("packed grease-pencil layers are too deeply nested")); }
    for child in group.list("children") {
        if child.ty() == "GreasePencilLayerTreeGroup" {
            grease_layers(child, visit, depth + 1)?;
        } else if child.ty() == "GreasePencilLayer" && child.ptr("parent") != 0 {
            visit(child.ptr("parent"))?;
        }
    }
    Ok(())
}

fn scene_collections(parent: Value<'_>, master: bool, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    if depth >= MAX_DEPTH { return Err(Error::Invalid("packed scene layers are too deeply nested")); }
    for layer in parent.list("layer_collections") {
        if !master { visit(layer.ptr("collection"))?; }
        scene_collections(layer, false, visit, depth + 1)?;
    }
    Ok(())
}

fn scene_strips(parent: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    if depth >= MAX_DEPTH { return Err(Error::Invalid("packed scene sequences are too deeply nested")); }
    for strip in parent.list("seqbase") {
        fields(strip, &["scene", "scene_camera", "clip", "mask", "sound"], visit)?;
        props(strip, &["prop", "system_properties"], visit, depth)?;
        if let Some(effect) = strip.follow("effectdata") {
            match effect.ty() {
                "CompositorEffectVars" => {
                    visit(effect.ptr("node_group"))?;
                    props(effect, &["system_properties"], visit, depth)?;
                }
                _ => {}
            }
        }
        for modifier in strip.list("modifiers") {
            let base = modifier.field("modifier").unwrap_or(modifier);
            visit(base.ptr("mask_id"))?;
            if modifier.ty() == "SequencerCompositorModifierData" { visit(modifier.ptr("node_group"))?; }
            props(base, &["system_properties"], visit, depth)?;
        }
        if let Some(text) = strip.follow("effectdata").filter(|effect| effect.ty() == "TextVars") {
            visit(text.ptr("text_font"))?;
        }
        scene_strips(strip, visit, depth + 1)?;
    }
    Ok(())
}

fn scene(value: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    fields(value, &["camera", "world", "set", "clip", "gpd", "r.bake.cage_object", "compositing_node_group"], visit)?;
    for effect in value.list("compositor_effects") {
        visit(effect.ptr("node_group"))?;
        props(effect, &["system_properties"], visit, depth)?;
    }
    if let Some(tree) = value.follow("nodetree") { visit_id(tree, visit, depth + 1)?; }
    if let Some(editing) = value.follow("ed") { scene_strips(editing, visit, depth)?; }
    for set in value.list("keyingsets") {
        for path in set.list("paths") { visit(path.ptr("id"))?; }
    }
    if let Some(collection) = value.follow("master_collection") { visit_id(collection, visit, depth + 1)?; }
    for layer in value.list("view_layers") {
        fields(layer, &["mat_override", "world_override"], visit)?;
        props(layer, &["id_properties", "system_properties"], visit, depth)?;
        for base in layer.list("object_bases") { visit(base.ptr("object"))?; }
        scene_collections(layer, true, visit, depth)?;
        for module in layer.list("freestyle_config.modules") { visit(module.ptr("script"))?; }
        for line in layer.list("freestyle_config.linesets") { fields(line, &["group", "linestyle"], visit)?; }
    }
    for marker in value.list("markers") {
        visit(marker.ptr("camera"))?;
        props(marker, &["prop"], visit, depth)?;
    }
    if let Some(tools) = value.follow("toolsettings") {
        fields(tools, &["particle.scene", "particle.object", "particle.shape_object",
            "imapaint.paint.brush", "imapaint.paint.palette", "imapaint.stencil", "imapaint.clone", "imapaint.canvas",
            "anim_mirror_object", "anim_relative_object"], visit)?;
        for name in ["vpaint", "wpaint", "sculpt", "gp_paint", "gp_vertexpaint", "gp_sculptpaint", "gp_weightpaint", "curves_sculpt"] {
            if let Some(settings) = tools.follow(name) {
                fields(settings, &["paint.brush", "paint.palette"], visit)?;
                if name == "sculpt" { visit(settings.ptr("gravity_object"))?; }
            }
        }
        visit(tools.ptr("gp_sculpt.guide.reference_object"))?;
    }
    if let Some(body) = value.follow("rigidbody_world") {
        fields(body, &["group", "constraints"], visit)?;
        visit(body.follow("effector_weights").map_or(0, |weights| weights.ptr("group")))?;
        for object in body.pointers("objects").take(body.int("numbodies").max(0) as usize) { visit(object)?; }
    }
    Ok(())
}

fn visit_id(value: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    if depth >= MAX_DEPTH { return Err(Error::Invalid("embedded packed IDs are too deeply nested")); }
    let id = value.field("id").ok_or(Error::Invalid("packed data-block lacks an ID header"))?;
    if let Some(over) = id.follow("override_library") {
        visit(over.ptr("reference"))?;
        for prop in over.list("properties") {
            for op in prop.list("operations") { fields(op, &["subitem_reference_id", "subitem_local_id"], visit)?; }
        }
    }
    props(id, &["properties", "system_properties"], visit, depth)?;
    if let Some(animation) = value.follow("adt") {
        for curve in animation.list("drivers") { driver(curve, visit)?; }
        fields(animation, &["action", "tmpact"], visit)?;
        for track in animation.list("nla_tracks") { strips(track, visit, depth)?; }
    }
    match value.ty() {
        "bNodeTree" => node_tree(value, visit, depth)?,
        "Scene" => scene(value, visit, depth)?,
        "LightProbe" => visit(value.ptr("visibility_grp"))?,
        "Mask" => {
            for layer in value.list("masklayers") {
                for spline in layer.list("splines") {
                    visit(spline.ptr("parent.id"))?;
                    for point in spline.array("points") { visit(point.ptr("parent.id"))?; }
                }
            }
        }
        "Material" => {
            if let Some(tree) = value.follow("nodetree") { visit_id(tree, visit, depth + 1)?; }
            if let Some(slot) = value.follow("texpaintslot") { visit(slot.ptr("ima"))?; }
            if let Some(style) = value.follow("gp_style") { fields(style, &["sima", "ima"], visit)?; }
        }
        "World" | "Light" | "Lamp" => {
            if let Some(tree) = value.follow("nodetree") { visit_id(tree, visit, depth + 1)?; }
        }
        "Mesh" => { fields(value, &["texcomesh", "key"], visit)?; materials(value, visit)?; }
        "Curves" => { materials(value, visit)?; visit(value.ptr("surface"))?; }
        "Lattice" => visit(value.ptr("key"))?,
        "Speaker" => visit(value.ptr("sound"))?,
        "Volume" | "PointCloud" | "MetaBall" => materials(value, visit)?,
        "Camera" => {
            visit(value.ptr("dof.focus_object"))?;
            for bg in value.list("bg_images") { fields(bg, &["ima", "clip"], visit)?; }
        }
        "Collection" => {
            for link in value.list("gobject") { visit(link.ptr("ob"))?; }
            for child in value.list("children") { visit(child.ptr("collection"))?; }
        }
        "Object" => {
            let data = value.ptr("data");
            if data != 0 || value.int("type") == 0 { visit(data)?; }
            fields(value, &["parent", "track"], visit)?;
            materials(value, visit)?;
            visit(value.ptr("instance_collection"))?;
            if let Some(field) = value.follow("pd") { fields(field, &["tex", "f_source"], visit)?; }
            if let Some(pose) = value.follow("pose") {
                for channel in pose.list("chanbase") {
                    props(channel, &["prop", "system_properties"], visit, depth)?;
                    visit(channel.ptr("custom"))?;
                    constraints(channel, visit)?;
                }
            }
            if let Some(body) = value.follow("rigidbody_constraint") { fields(body, &["ob1", "ob2"], visit)?; }
            for modifier in value.list("modifiers") {
                let base = modifier.field("modifier").unwrap_or(modifier);
                props(base, &["system_properties"], visit, depth)?;
                deps::modifier(modifier, visit, depth)?;
            }
            for modifier in value.list("greasepencil_modifiers") { deps::legacy_grease(modifier, visit)?; }
            constraints(value, visit)?;
            for effect in value.list("shader_fx") { deps::shader_effect(effect, visit)?; }
            for system in value.list("particlesystem") { deps::particle_system(system, visit, depth)?; }
            if let Some(soft) = value.follow("soft") {
                visit(soft.ptr("collision_group"))?;
                if let Some(effector) = soft.follow("effector_weights") { visit(effector.ptr("group"))?; }
            }
            if let Some(linking) = value.follow("light_linking") { fields(linking, &["receiver_collection", "blocker_collection"], visit)?; }
        }
        "Curve" => {
            fields(value, &["bevobj", "taperobj", "textoncurve", "key"], visit)?;
            materials(value, visit)?;
            fields(value, &["vfont", "vfontb", "vfonti", "vfontbi"], visit)?;
        }
        "Tex" => {
            if let Some(tree) = value.follow("nodetree") { visit_id(tree, visit, depth + 1)?; }
            visit(value.ptr("ima"))?;
        }
        "Brush" => {
            visit(value.ptr("paint_curve"))?;
            if let Some(settings) = value.follow("gpencil_settings") {
                fields(settings, &["material", "material_alt"], visit)?;
            }
            fields(value, &["mtex.object", "mtex.tex", "mask_mtex.object", "mask_mtex.tex"], visit)?;
        }
        "bArmature" => {
            bones(value, "bonebase", visit, depth)?;
            for address in value.pointers("collection_array").take(value.int("collection_array_num").max(0) as usize) {
                if let Some(collection) = value.get(address) { props(collection, &["prop", "system_properties"], visit, depth)?; }
            }
        }
        "GreasePencil" => {
            for old in value.pointers("material_array").take(value.int("material_array_num").max(0) as usize) { visit(old)?; }
            for old in value.pointers("drawing_array").take(value.int("drawing_array_num").max(0) as usize) {
                if let Some(drawing) = value.get(old).filter(|drawing| drawing.ty() == "GreasePencilDrawingReference") {
                    visit(drawing.ptr("id_reference"))?;
                }
            }
            if let Some(group) = value.follow("root_group_ptr") { grease_layers(group, visit, depth)?; }
        }
        "bAction" => {
            for marker in value.list("markers") {
                visit(marker.ptr("camera"))?;
                props(marker, &["prop"], visit, depth)?;
            }
        }
        "ParticleSettings" => deps::particle_settings(value, visit)?,
        "bGPdata" => {
            materials(value, visit)?;
            for layer in value.list("layers") { visit(layer.ptr("parent"))?; }
        }
        "MovieClip" => {
            visit(value.ptr("gpd"))?;
            for tracked in value.list("tracking.objects") {
                for track in tracked.list("tracks") { visit(track.ptr("gpd"))?; }
                for plane in tracked.list("plane_tracks") { visit(plane.ptr("image"))?; }
            }
        }
        "FreestyleLineStyle" => {
            deps::texture_slots(value, visit)?;
            if let Some(tree) = value.follow("nodetree") { visit_id(tree, visit, depth + 1)?; }
            for list in ["color_modifiers", "alpha_modifiers", "thickness_modifiers"] {
                for modifier in value.list(list) {
                    if matches!(modifier.ty(), "LineStyleColorModifier_DistanceFromObject"
                        | "LineStyleAlphaModifier_DistanceFromObject" | "LineStyleThicknessModifier_DistanceFromObject")
                    { visit(modifier.ptr("target"))?; }
                }
            }
        }
        "WorkSpace" => {
            fields(value, &["pin_scene", "sequencer_scene"], visit)?;
            for layout in value.list("layouts") { visit(layout.ptr("screen"))?; }
            for elem in value.list("viewer_path.path") {
                match elem.ty() {
                    "IDViewerPathElem" => visit(elem.ptr("id"))?,
                    "EvaluateClosureNodeViewerPathElem" => visit(elem.ptr("source_node_tree"))?,
                    _ => {}
                }
            }
        }
        // The screen callback only visits pointers with DO_DEPRECATED_POINTERS
        // or INCLUDE_UI enabled, neither of which Blender's hash walk requests.
        "bScreen" | "Key" | "Image" | "Text" | "VFont" | "bSound" | "Palette" | "PaintCurve" | "CacheFile" => {}
        _ => return Err(Error::Invalid("packed ID dependency traversal is not supported for this data-block type")),
    }
    Ok(())
}
