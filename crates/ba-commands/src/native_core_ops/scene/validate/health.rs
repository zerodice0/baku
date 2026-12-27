//! Scene health facts read from the document: broken drivers on any datablock, dependency
//! loops between objects, zero-scale objects, missing image files, render-visible geometry
//! without a material and compositor trees a render skips.
//!
//! Nothing here evaluates the scene. Whether a driver can run is decided by the reader
//! scene.object_inspect lists drivers with; loops are searched in the relations parents,
//! constraints, modifiers and transform drivers put between objects.

use super::super::inspect::drivers::{self, Broken, Paths};
use super::{Enabled, push_issue, tree_holds};
use ba_blend::material::NodeTree;
use ba_blend::scene::Object;
use ba_blend::{Blend, Value as Record};
use ba_core::dom::NativeEngine;
use ba_scene_graph::Entity;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Every datablock of the file, in file order.
fn datablocks<'a>(file: &'a Blend<'a>) -> impl Iterator<Item = Record<'a>> {
    file.blocks()
        .iter()
        .filter(|block| block.old != 0 && block.code[2] == 0)
        .filter_map(|block| file.get(block.old))
        .filter(|id| id.field("id.name").is_some())
}

// ---------------------------------------------------------------------------
// Drivers
// ---------------------------------------------------------------------------

/// What an invalid driver target points at, e.g. `targets Crate["lfit"], which does not
/// resolve`.
fn target_text(variable: Record<'_>, target: Record<'_>) -> String {
    let Some(id) = target.follow("id").map(|id| id.id_name()) else {
        return "has no target datablock".to_string();
    };
    let path = target.string("rna_path");
    let bone = target.string("pchan_name");
    let by_path = !drivers::reads_transform(variable) && !path.is_empty();
    let shown = if by_path && path.starts_with('[') {
        format!("{id}{path}")
    } else if by_path {
        format!("{id}.{path}")
    } else if !bone.is_empty() {
        format!("{id} bone '{bone}'")
    } else {
        id.to_string()
    };
    format!("targets {shown}, which does not resolve")
}

/// One issue per broken driver of `owner`'s animation data. `shown` is the datablock the
/// issue names: the owner itself, or the material, world or light an embedded node tree
/// belongs to (its driver paths then start at `node_tree.`).
fn push_driver_issues<'a>(
    paths: &Paths<'a>,
    issues: &mut Vec<Value>,
    owner: Record<'a>,
    shown: Record<'a>,
) {
    let embedded = owner.old() != shown.old();
    let id = shown.id_name();
    let base = drivers::data_path(shown).map(|base| {
        if embedded {
            format!("{base}.node_tree")
        } else {
            base
        }
    });
    for (position, curve, driver) in drivers::drivers(owner) {
        let Some(Broken {
            reason,
            variable,
            target,
        }) = drivers::driver_error(paths, owner, base.as_deref(), curve, driver)
        else {
            continue;
        };
        let vars = drivers::variables(driver);
        let at_fault = variable.and_then(|index| vars.get(index).copied());
        let aimed = at_fault
            .zip(target)
            .and_then(|(var, at)| drivers::targets(var).get(at).copied());
        let path = format!(
            "{}{}",
            if embedded { "node_tree." } else { "" },
            curve.string("rna_path")
        );
        let index = curve.int("array_index");
        let named = match (at_fault, aimed) {
            (Some(var), Some(target)) => format!(
                ": variable '{}' {}",
                var.string("name"),
                target_text(var, target)
            ),
            (Some(var), None) => format!(" (variable '{}')", var.string("name")),
            _ => String::new(),
        };
        let expression = match driver.string("expression") {
            _ if !drivers::scripted(driver) => String::new(),
            // The expression buffer holds 255 characters: a full one means truncation.
            e if e.len() >= 255 => format!(
                ": {e:?} (expression is at Blender's 255-character limit, so it was probably \
                 truncated)"
            ),
            e => format!(": {e:?}"),
        };
        push_issue(
            issues,
            "error",
            "invalid_driver",
            Some(id),
            format!("Driver {id}.{path}[{index}] is invalid ({reason}{named}){expression}"),
        );
        let rna_path = base.as_ref().map(|base| {
            let mut path = format!("{base}.animation_data.drivers[{position}]");
            if let Some(variable) = variable {
                path.push_str(&format!(".driver.variables[{variable}]"));
                if let Some(target) = target {
                    path.push_str(&format!(".targets[{target}]"));
                }
            } else if !matches!(reason, "invalid_data_path" | "invalid_array_index") {
                path.push_str(".driver");
            }
            path
        });
        if let Some(issue) = issues.last_mut() {
            describe_repair(issue, reason, rna_path.as_deref());
        }
    }
}

/// How to repair a broken driver, given the path to the part at fault when the engine has
/// one.
fn describe_repair(issue: &mut Value, reason: &str, rna_path: Option<&str>) {
    // The engine has no Python interpreter. A blocked driver does not replace its channel.
    if reason == "python_blocked" {
        let driver = rna_path.map_or("the driver".to_string(), str::to_string);
        issue["fix_hint"] = json!(format!(
            "Rewrite {driver}'s expression using supported math, driver variables, and basic \
             scalar and collection expressions. This build does not execute Python, so the \
             unsupported expression leaves the channel unchanged. Then run scene.validate."
        ));
        issue["driver_blocked"] = json!({"reason": "python_blocked", "evaluated": false});
    } else if let Some(rna_path) = rna_path {
        issue["fix_hint"] = json!(format!(
            "Repair {rna_path} from script.run (the D/C binding), then run scene.validate."
        ));
    }
}

fn push_invalid_drivers<'a>(paths: &Paths<'a>, issues: &mut Vec<Value>) {
    let file = paths.engine.document();
    fn embedded_tree(owner: Record<'_>) -> Option<Record<'_>> {
        owner
            .follow("nodetree")
            .filter(|tree| tree.ty() == "bNodeTree")
    }
    // A node tree embedded in a material, world, light or scene reports its owner.
    let embedded: HashSet<u64> = datablocks(file)
        .filter_map(embedded_tree)
        .map(|tree| tree.old())
        .collect();
    for id in datablocks(file) {
        if embedded.contains(&id.old()) {
            continue;
        }
        push_driver_issues(paths, issues, id, id);
        if let Some(tree) = embedded_tree(id) {
            push_driver_issues(paths, issues, tree, id);
        }
    }
}

// ---------------------------------------------------------------------------
// Dependency loops
// ---------------------------------------------------------------------------

/// The parts of an object another object can depend on.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Transform,
    Geometry,
    Pose,
}

impl Part {
    fn label(self) -> &'static str {
        match self {
            Self::Transform => "TRANSFORM",
            Self::Geometry => "GEOMETRY",
            Self::Pose => "POSE",
        }
    }
}

/// Relations between object parts: `edges[from]` lists what depends on `from`, and why.
#[derive(Default)]
struct Relations {
    nodes: Vec<(String, Part)>,
    index: HashMap<(u64, Part), usize>,
    edges: Vec<Vec<(usize, String)>>,
    names: HashMap<u64, String>,
    kinds: HashMap<u64, String>,
}

impl Relations {
    fn node(&mut self, object: u64, part: Part) -> Option<usize> {
        if let Some(index) = self.index.get(&(object, part)) {
            return Some(*index);
        }
        let name = self.names.get(&object)?.clone();
        self.nodes.push((name, part));
        self.edges.push(Vec::new());
        self.index.insert((object, part), self.nodes.len() - 1);
        Some(self.nodes.len() - 1)
    }

    /// `to` reads `from`. A relation to an object the file does not hold is no relation.
    fn add(&mut self, from: (u64, Part), to: (u64, Part), relation: &str) {
        if let (Some(from), Some(to)) = (self.node(from.0, from.1), self.node(to.0, to.1)) {
            self.edges[from].push((to, relation.to_string()));
        }
    }

    /// What reading `target` means: its bone when one is named on an armature, else its
    /// transform.
    fn target(&self, target: u64, bone: &str) -> (u64, Part) {
        let rig = self
            .kinds
            .get(&target)
            .is_some_and(|kind| kind == "ARMATURE");
        if rig && !bone.is_empty() {
            (target, Part::Pose)
        } else {
            (target, Part::Transform)
        }
    }
}

/// Object pointers a modifier can hold, by their DNA names.
const MODIFIER_OBJECTS: [&str; 16] = [
    "object",
    "ob_arm",
    "mirror_ob",
    "curve_ob",
    "offset_ob",
    "start_cap",
    "end_cap",
    "target",
    "auxTarget",
    "origin",
    "map_object",
    "object_from",
    "object_to",
    "ob_source",
    "ob_axis",
    "objectcenter",
];

fn is_transform_path(path: &str) -> bool {
    let path = path.strip_prefix("delta_").unwrap_or(path);
    matches!(
        path,
        "location" | "rotation_euler" | "rotation_quaternion" | "rotation_axis_angle" | "scale"
    )
}

fn relations(file: &Blend<'_>) -> Relations {
    let objects: Vec<Object> = file.objects().collect();
    let mut graph = Relations {
        names: objects.iter().map(|o| (o.old, o.name.clone())).collect(),
        kinds: objects.iter().map(|o| (o.old, o.kind.clone())).collect(),
        ..Default::default()
    };
    for object in &objects {
        let Some(raw) = file.get(object.old) else {
            continue;
        };
        let me = object.old;
        let transform = (me, Part::Transform);
        if object.kind == "ARMATURE" {
            graph.add(transform, (me, Part::Pose), "Object Transform");
        }
        if let Some(parent) = object.parent {
            match raw.int("partype") & 15 {
                5 | 6 => {
                    graph.add((parent, Part::Geometry), transform, "Vertex Parent");
                    graph.add((parent, Part::Transform), transform, "Vertex Parent TFM");
                }
                7 if !raw.string("parsubstr").is_empty() => {
                    graph.add((parent, Part::Pose), transform, "Bone Parent");
                    graph.add((parent, Part::Transform), transform, "Armature Parent");
                }
                _ => graph.add((parent, Part::Transform), transform, "Parent"),
            }
        }
        for constraint in ba_blend::pose::constraints(raw).unwrap_or_default() {
            if constraint.target != 0 {
                let from = graph.target(constraint.target, &constraint.subtarget);
                graph.add(from, transform, &constraint.name);
            }
        }
        if let Ok(Some(pose)) = ba_blend::pose::pose(raw) {
            for constraint in pose.channels.iter().flat_map(|bone| &bone.constraints) {
                if constraint.target != 0 && constraint.target != me {
                    let from = graph.target(constraint.target, &constraint.subtarget);
                    graph.add(from, (me, Part::Pose), &constraint.name);
                }
            }
        }
        for modifier in raw.list("modifiers") {
            let name = modifier.string("modifier.name");
            for field in MODIFIER_OBJECTS {
                let other = modifier.ptr(field);
                if other == 0 || other == me || !graph.names.contains_key(&other) {
                    continue;
                }
                let geometry = (me, Part::Geometry);
                graph.add((other, Part::Transform), geometry, name);
                if graph.kinds.get(&other).is_some_and(|k| k == "ARMATURE") {
                    graph.add((other, Part::Pose), geometry, name);
                } else {
                    graph.add((other, Part::Geometry), geometry, name);
                }
            }
        }
        for (_, curve, driver) in drivers::drivers(raw) {
            if !is_transform_path(curve.string("rna_path")) {
                continue;
            }
            for var in drivers::variables(driver) {
                if !drivers::reads_transform(var) {
                    continue;
                }
                for target in drivers::targets(var) {
                    let other = target.ptr("id");
                    // Its own local channels are the properties the driver already owns.
                    if other == me && drivers::reads_local_space(target) {
                        continue;
                    }
                    let from = graph.target(other, target.string("pchan_name"));
                    graph.add(from, transform, "Driver");
                }
            }
        }
    }
    graph
}

/// One loop per group of parts that depend on each other in a circle: the parts in order and
/// the relation that closes the circle.
fn loops(graph: &Relations) -> Vec<(Vec<usize>, String)> {
    const NEW: u8 = 0;
    const OPEN: u8 = 1;
    const DONE: u8 = 2;
    let mut state = vec![NEW; graph.nodes.len()];
    let mut seen: BTreeSet<Vec<usize>> = BTreeSet::new();
    let mut found = Vec::new();
    for start in 0..graph.nodes.len() {
        if state[start] != NEW {
            continue;
        }
        // The path from `start`, each part with the next relation to follow.
        let mut path: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = OPEN;
        while let Some((node, next)) = path.last_mut() {
            let Some((to, relation)) = graph.edges[*node].get(*next) else {
                state[*node] = DONE;
                path.pop();
                continue;
            };
            *next += 1;
            match state[*to] {
                NEW => {
                    state[*to] = OPEN;
                    path.push((*to, 0));
                }
                OPEN => {
                    let from = path.iter().position(|(n, _)| n == to).unwrap_or(0);
                    let parts: Vec<usize> = path[from..].iter().map(|(n, _)| *n).collect();
                    let mut key = parts.clone();
                    key.sort_unstable();
                    if seen.insert(key) {
                        found.push((parts, relation.clone()));
                    }
                }
                _ => {}
            }
        }
    }
    found
}

fn push_cycles(file: &Blend<'_>, issues: &mut Vec<Value>) {
    let graph = relations(file);
    for (parts, relation) in loops(&graph) {
        let mut ids: Vec<&str> = Vec::new();
        for part in &parts {
            let name = graph.nodes[*part].0.as_str();
            if !ids.contains(&name) {
                ids.push(name);
            }
        }
        let operations: Vec<String> = parts
            .iter()
            .map(|part| format!("{}/{}", graph.nodes[*part].0, graph.nodes[*part].1.label()))
            .collect();
        push_issue(
            issues,
            "warning",
            "dependency_cycle",
            ids.first().copied(),
            format!(
                "Dependency cycle between {}; Blender ignores '{relation}' and evaluates the \
                 loop in an arbitrary order: {}",
                ids.join(", "),
                operations.join(" -> ")
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// Zero scale
// ---------------------------------------------------------------------------

/// At or under this an axis is zero.
const ZERO_SCALE: f32 = 1e-8;

fn scale_axis(path: &str, flag: i64, index: i64) -> u8 {
    if path == "scale"
        && flag & (drivers::FCURVE_MUTED | drivers::FCURVE_DISABLED) == 0
        && (0..3).contains(&index)
    {
        1 << index
    } else {
        0
    }
}

#[derive(Default)]
struct ActionScaleAxes {
    legacy: u8,
    slots: HashMap<i32, u8>,
}

impl ActionScaleAxes {
    fn read(action: Record<'_>) -> Self {
        let mut axes = Self::default();
        ba_blend::rig::visit_keyed_action_channels(action, |slot, path, flags, index| {
            let mask = scale_axis(path, flags, index);
            if mask != 0 {
                if let Some(slot) = slot {
                    *axes.slots.entry(slot).or_default() |= mask;
                } else {
                    axes.legacy |= mask;
                }
            }
        });
        axes
    }
}

/// Only live curves and drivers explain a zero scale intended to change.
fn animated_scale<'a>(
    paths: &Paths<'a>,
    object: Record<'a>,
    actions: &mut HashMap<u64, ActionScaleAxes>,
) -> u8 {
    let mut animated = 0;
    let mut base = None;
    for (_, curve, driver) in drivers::drivers(object) {
        let axis = scale_axis(curve.string("rna_path"), curve.int("flag"), curve.int("array_index"));
        if axis != 0 && drivers::driver_error(
            paths, object, base.get_or_insert_with(|| drivers::data_path(object)).as_deref(), curve, driver,
        ).is_none() {
            animated |= axis;
        }
    }
    if let Some(data) = object.follow("adt").filter(|data| data.ty() == "AnimData") {
        let action = data.ptr("action");
        if action != 0 {
            let slot_field = if data.field("slot_handle").is_some() { "slot_handle" } else { "action_slot_handle" };
            let slot = i32::try_from(data.int(slot_field)).unwrap_or(0);
            let axes = actions.entry(action).or_insert_with(|| {
                paths.engine.document().get(action)
                    .map_or_else(ActionScaleAxes::default, ActionScaleAxes::read)
            });
            animated |= axes.legacy | axes.slots.get(&slot).copied().unwrap_or(0);
        }
    }
    animated
}

fn push_zero_scales<'a>(paths: &Paths<'a>, issues: &mut Vec<Value>) {
    let file = paths.engine.document();
    let mut actions = HashMap::new();
    for (object, scale) in file.near_zero_scale_objects(ZERO_SCALE) {
        // A scale that is not a number is not a zero.
        let zero = |axis: usize| scale[axis].abs() <= ZERO_SCALE;
        let animated = animated_scale(paths, object, &mut actions);
        let axes: Vec<&str> = ["X", "Y", "Z"]
            .into_iter()
            .enumerate()
            .filter(|(axis, _)| zero(*axis) && animated & (1 << *axis) == 0)
            .map(|(_, axis)| axis)
            .collect();
        if axes.is_empty() {
            continue;
        }
        let name = object.id_name();
        push_issue(
            issues,
            "info",
            "zero_scale",
            Some(name),
            format!(
                "Object '{name}' has zero scale on axis {}. If that is meant to hide it, \
                 hide_render / hide_viewport hide it without changing its transform",
                axes.join(",")
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

/// File-backed images that cannot be opened as regular nonempty files.
fn push_missing_images(engine: &NativeEngine, issues: &mut Vec<Value>) {
    for entry in engine.missing_images(0) {
        push_issue(issues, "warning", "missing_image", Some(entry.name),
            format!("Image '{}' points to a missing file ({}): {}", entry.name, entry.reason, entry.path));
    }
}

// ---------------------------------------------------------------------------
// Materials
// ---------------------------------------------------------------------------

/// Whether an enabled Geometry Nodes modifier of the object assigns a material. `trees`
/// keeps the answer of each node tree, which many objects can share.
fn nodes_set_material(trees: &mut HashMap<u64, bool>, object: Record<'_>) -> bool {
    const RENDER: i64 = 1 << 1;
    object.list("modifiers").any(|modifier| {
        modifier.ty() == "NodesModifierData"
            && modifier.int("modifier.mode") & RENDER != 0
            && modifier.follow("node_group").is_some_and(|tree| {
                *trees
                    .entry(tree.old())
                    .or_insert_with(|| tree_holds(tree, &["GeometryNodeSetMaterial"]))
            })
    })
}

/// Objects that take part in renders, with surface geometry and no material on any slot:
/// they render with the engine's default material.
fn push_no_material(engine: &NativeEngine, enabled: &Enabled, issues: &mut Vec<Value>) {
    let file = engine.document();
    // What the scene evaluates to, with the triangle count of each object.
    let evaluated: HashMap<String, usize> = engine
        .evaluated_meshes()
        .unwrap_or_default()
        .into_iter()
        .filter(|mesh| mesh.flags & Entity::AUTHORED_HIDDEN == 0)
        .map(|mesh| (mesh.name, mesh.triangles.len()))
        .collect();
    let mut trees = HashMap::new();
    for object in file.objects() {
        let surface = matches!(
            object.kind.as_str(),
            "MESH" | "CURVE" | "SURFACE" | "FONT" | "META" | "CURVES" | "POINTCLOUD"
        );
        if !surface
            || object.hide_render
            || !enabled.render.contains(&object.old)
            || evaluated.get(&object.name).is_none_or(|faces| *faces == 0)
            || object.material_slots.iter().any(|slot| slot.material != 0)
            || file
                .get(object.old)
                .is_some_and(|raw| nodes_set_material(&mut trees, raw))
        {
            continue;
        }
        let name = &object.name;
        push_issue(
            issues,
            "info",
            "no_material",
            Some(name),
            format!(
                "Object '{name}' is visible in renders but has no material, so it renders \
                 with the default material"
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// Compositor
// ---------------------------------------------------------------------------

const COMPOSITOR_TREE: i64 = 1;
/// The scene's "use compositing" bit.
const DO_COMPOSITE: i64 = 1 << 6;
const NODE_MUTED: i32 = 1 << 9;

fn has_nodes(tree: Record<'_>) -> bool {
    tree.ptr("nodes.first") != 0
}

/// The node groups a scene's compositor runs, each once: its effects', and the tree a scene
/// built in memory can still bind without one.
fn effect_trees<'a>(scene: Record<'a>) -> Vec<Record<'a>> {
    let mut seen = HashSet::new();
    scene
        .list("compositor_effects")
        .filter_map(|effect| effect.follow("node_group"))
        .chain(scene.follow("compositing_node_group"))
        .filter(|tree| tree.ty() == "bNodeTree" && seen.insert(tree.old()))
        .collect()
}

fn push_compositor_fix(issues: &mut [Value], params: Value) {
    if let Some(issue) = issues.last_mut() {
        issue["fix_hint"] = json!(format!(
            "Set {params} on the scene from script.run (the D/C binding), then run \
             scene.validate."
        ));
    }
}

/// Coordinate and info nodes with no image linked while an output is used: their outputs are
/// flat constants. Nested groups are followed, each tree once.
fn push_unlinked_images(roots: Vec<Record<'_>>, issues: &mut Vec<Value>) {
    let mut visited = HashSet::new();
    let mut pending = roots;
    while let Some(tree) = pending.pop() {
        if !visited.insert(tree.old()) {
            continue;
        }
        let parsed = NodeTree::from_value(tree);
        let linked = |socket: u64| {
            parsed
                .links
                .iter()
                .any(|link| !link.muted && (link.from_socket == socket || link.to_socket == socket))
        };
        for node in parsed
            .nodes
            .iter()
            .filter(|node| node.flag & NODE_MUTED == 0)
        {
            if let Some(group) = tree
                .get(node.id)
                .filter(|group| node.id != 0 && group.ty() == "bNodeTree")
            {
                pending.push(group);
            }
            if !matches!(
                node.idname.as_str(),
                "CompositorNodeImageCoordinates" | "CompositorNodeImageInfo"
            ) {
                continue;
            }
            let image = node.inputs.iter().find(|socket| socket.name == "Image");
            if image.is_none_or(|socket| linked(socket.old))
                || !node.outputs.iter().any(|socket| linked(socket.old))
            {
                continue;
            }
            let (name, idname, owner) = (&node.name, &node.idname, tree.id_name());
            push_issue(
                issues,
                "warning",
                "compositor_unlinked_image_input",
                Some(name),
                format!(
                    "Compositor node '{name}' ({idname}) in tree '{owner}' has no Image input \
                     linked; outputs are flat constants"
                ),
            );
            if let Some(issue) = issues.last_mut() {
                issue["fix_hint"] = json!(
                    "Link Render Layers (or an Image) into the node's Image input in \
                     script.run, then run scene.validate."
                );
            }
        }
    }
}

/// Compositor node trees with nodes that renders skip: bound to no scene and used by no
/// group node, or bound to the active scene while compositing is off for renders.
fn push_compositor(file: &Blend<'_>, scene: Option<Record<'_>>, issues: &mut Vec<Value>) {
    let trees: Vec<Record<'_>> = file
        .ids("NT")
        .filter(|tree| tree.ty() == "bNodeTree")
        .collect();
    let known: HashSet<u64> = trees.iter().map(|tree| tree.old()).collect();
    let mut used: HashSet<u64> = file
        .ids("SC")
        .flat_map(|scene| effect_trees(scene))
        .map(|tree| tree.old())
        .collect();
    for tree in &trees {
        used.extend(
            tree.list("nodes")
                .map(|node| node.ptr("id"))
                .filter(|id| known.contains(id)),
        );
    }
    for tree in &trees {
        if tree.int("type") == COMPOSITOR_TREE && has_nodes(*tree) && !used.contains(&tree.old()) {
            let name = tree.id_name();
            push_issue(
                issues,
                "warning",
                "compositor_unbound",
                Some(name),
                format!(
                    "Compositor node tree '{name}' has nodes but no scene effect uses it, so \
                     renders skip it"
                ),
            );
            push_compositor_fix(issues, json!({"compositing_node_group": name}));
        }
    }
    let Some(scene) = scene else {
        return;
    };
    let effects = effect_trees(scene);
    if scene.int("r.scemode") & DO_COMPOSITE != 0 {
        push_unlinked_images(effects, issues);
        return;
    }
    for tree in effects.iter().filter(|tree| has_nodes(**tree)) {
        let name = tree.id_name();
        push_issue(
            issues,
            "warning",
            "compositor_disabled",
            Some(name),
            format!("Compositor node tree '{name}' is bound but compositing is off for renders"),
        );
        push_compositor_fix(issues, json!({"render.use_compositing": true}));
    }
}

pub(super) fn zero_scale_issues(engine: &NativeEngine, issues: &mut Vec<Value>) {
    push_zero_scales(&Paths::new(engine), issues);
}

/// The issues the health facts raise, in the order the checks run.
pub(super) fn push_issues(engine: &NativeEngine, enabled: &Enabled, issues: &mut Vec<Value>) {
    let file = engine.document();
    let paths = &Paths::new(engine);
    let scene = engine
        .active_scene()
        .ok()
        .and_then(|scene| engine.value(scene).ok());
    push_invalid_drivers(paths, issues);
    push_cycles(file, issues);
    push_missing_images(engine, issues);
    push_no_material(engine, enabled, issues);
    push_compositor(file, scene, issues);
    push_zero_scales(paths, issues);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transform_properties_feed_a_transform() {
        assert!(is_transform_path("location"));
        assert!(is_transform_path("delta_rotation_euler"));
        assert!(!is_transform_path("hide_render"));
        assert!(!is_transform_path("modifiers[\"Bend\"].angle"));
    }

    #[test]
    fn a_blocked_driver_says_so_with_or_without_a_path() {
        let issue = |reason: &str, path: Option<&str>| {
            let mut issue = json!({"code": "invalid_driver"});
            describe_repair(&mut issue, reason, path);
            issue
        };
        let blocked = json!({"reason": "python_blocked", "evaluated": false});
        let with = issue(
            "python_blocked",
            Some("objects[\"Cube\"].animation_data.drivers[0].driver"),
        );
        assert_eq!(with["driver_blocked"], blocked);
        assert!(with["fix_hint"].as_str().expect("hint").starts_with(
            "Rewrite objects[\"Cube\"].animation_data.drivers[0].driver's expression"
        ));
        // A datablock the engine has no path to still has a blocked driver.
        let without = issue("python_blocked", None);
        assert_eq!(without["driver_blocked"], blocked);
        assert!(
            without["fix_hint"]
                .as_str()
                .expect("hint")
                .starts_with("Rewrite the driver's expression")
        );
        let broken = issue(
            "invalid_target",
            Some("objects[\"Cube\"].animation_data.drivers[0]"),
        );
        assert!(broken.get("driver_blocked").is_none());
        assert_eq!(
            broken["fix_hint"],
            "Repair objects[\"Cube\"].animation_data.drivers[0] from script.run (the D/C \
             binding), then run scene.validate."
        );
        let unnamed = issue("invalid_target", None);
        assert!(unnamed.get("driver_blocked").is_none());
        assert!(unnamed.get("fix_hint").is_none());
    }
}
