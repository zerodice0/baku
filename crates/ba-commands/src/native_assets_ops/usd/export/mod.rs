//! `wm.usd_export` straight from the document: Blender's prim hierarchy, data
//! sampled per frame, then a crate, text or package file.

mod graph;
mod layer;
mod material;
mod mesh;
mod names;
mod options;
mod shapes;
mod skel;
mod usda;
mod usdc;

use crate::native_assets_ops::{
    NativeContext, elapsed_ms, failed,
    files::{Output, Payload, stage_beside},
    invalid,
    scene::{self, Selection},
};
use ba_blend::scene::InstanceMode;
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use ba_protocol::CommandError;
use glam::{DMat4, DQuat, DVec3, Mat4, Vec3};
use layer::{Layer, Prim, Property, Track, Value};
use names::Properties;
use options::{Options, XformMode};
use serde_json::{Value as Json, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

/// `eCollection_Flag`.
const COLLECTION_HIDE_VIEWPORT: i64 = 1 << 0;
const COLLECTION_HIDE_RENDER: i64 = 1 << 3;

/// One prim an exporter fills over the frames: its static parts are set once,
/// sampled attributes collect through sparse tracks.
pub(super) struct Out {
    pub prim: Prim<'static>,
    tracks: Vec<(Option<String>, String, Track<'static>)>,
}

impl Out {
    pub fn new(name: impl Into<String>, type_name: &'static str) -> Self {
        Self { prim: Prim::new(name, type_name), tracks: Vec::new() }
    }

    /// The child prim called `name`, created when new.
    pub fn child(&mut self, name: &str, type_name: &'static str) -> &mut Prim<'static> {
        let index = match self.prim.children.iter().position(|p| p.name == name) {
            Some(index) => index,
            None => {
                self.prim.children.push(Prim::new(name, type_name));
                self.prim.children.len() - 1
            }
        };
        &mut self.prim.children[index]
    }

    /// Write `value` of an attribute of this prim or of its child, as a default
    /// or at `time`. The result takes the attribute's metadata.
    pub fn attr(
        &mut self,
        child: Option<&str>,
        name: &str,
        type_name: &'static str,
        value: Value<'static>,
        time: Option<f64>,
    ) -> &mut layer::Attribute<'static> {
        if let Some(time) = time {
            let index = self
                .tracks
                .iter()
                .position(|(c, n, _)| n == name && c.as_deref() == child);
            let index = index.unwrap_or_else(|| {
                self.tracks.push((child.map(str::to_owned), name.to_owned(), Track::default()));
                self.tracks.len() - 1
            });
            self.tracks[index].2.push(time, value);
            self.target(child).attribute(name, type_name)
        } else {
            let attribute = self.target(child).attribute(name, type_name);
            attribute.value = Some(value);
            attribute
        }
    }

    /// A sparsely written schema attribute: values equal to `fallback` are
    /// left unauthored until they change.
    pub fn sparse(&mut self, name: &str, type_name: &'static str, value: Value<'static>, fallback: Value<'static>, time: Option<f64>) {
        match time {
            None if value == fallback => {}
            None => {
                self.attr(None, name, type_name, value, None);
            }
            Some(_) => {
                if !self.tracks.iter().any(|(c, n, _)| c.is_none() && n == name) {
                    let track = Track::with_fallback(fallback);
                    self.tracks.push((None, name.to_owned(), track));
                }
                self.attr(None, name, type_name, value, time);
            }
        }
    }

    fn target(&mut self, child: Option<&str>) -> &mut Prim<'static> {
        match child {
            Some(name) => self.child(name, ""),
            None => &mut self.prim,
        }
    }

    pub fn finish(mut self) -> Prim<'static> {
        for (child, name, track) in std::mem::take(&mut self.tracks) {
            let unwritten = track.fallback.is_some() && track.samples.is_empty();
            let prim = self.target(child.as_deref());
            if unwritten {
                prim.props.retain(|(n, _)| *n != name);
            } else if let Some(layer::Property::Attribute(attribute)) = prim.property_mut(&name) {
                attribute.value = track.default;
                attribute.samples = track.samples;
            }
        }
        self.prim
    }
}

/// What every writer shares.
pub(super) struct State {
    pub options: Options,
    pub warnings: Vec<String>,
    pub materials: material::Materials,
}

impl State {
    pub fn warn(&mut self, message: String) {
        if !self.warnings.iter().any(|w| *w == message) {
            self.warnings.push(message);
        }
    }

    pub fn safe(&self, name: &str) -> String {
        names::safe(name, self.options.unicode)
    }

    pub fn properties(&self) -> Properties<'_> {
        Properties {
            namespace: &self.options.namespace,
            blender_names: self.options.blender_names,
            custom: self.options.custom_properties,
        }
    }
}

enum DataKind {
    Mesh(mesh::MeshState),
    Curves,
    Camera,
    Light,
    Points,
    Volume,
    Armature(skel::ArmatureState),
}

struct Data {
    out: Out,
    kind: DataKind,
    animated: bool,
    /// Written onto the object's Xform (`merge_parent_xform`).
    merged: bool,
}

struct Node {
    object: Handle,
    parent: Option<usize>,
    children: Vec<usize>,
    /// Addresses from the instancer to the member, for a dupli.
    dupli: Option<Vec<u64>>,
    weak: bool,
    name: String,
    path: String,
    xform: Out,
    animated: bool,
    data: Option<Data>,
    hair: Vec<Out>,
    /// The prim this instance references under `use_instancing`.
    reference: Option<usize>,
}

/// One object of a collection instance.
struct Dupli {
    object: Handle,
    /// Instancer object, then the member of every nested instancer.
    path: Vec<u64>,
    indices: Vec<usize>,
    world: DMat4,
}

fn matrix_world(engine: &NativeEngine, object: Handle) -> DomResult<DMat4> {
    let cols = match engine.standalone_world_matrix(object)? {
        Some(world) => world,
        None => engine.object_world_matrix(object)?,
    };
    Ok(Mat4::from_cols_array(&cols).as_dmat4())
}

fn hide_flags(engine: &NativeEngine, object: Handle) -> i64 {
    engine.evaluated_value(object).map_or(0, |value| {
        let field = if value.field("visibility_flag").is_some() { "visibility_flag" } else { "restrictflag" };
        value.int(field)
    })
}

/// Blender's `BKE_object_moves_in_time`.
fn moves(engine: &NativeEngine, object: Handle, parents: bool) -> DomResult<bool> {
    let value = engine.value(object)?;
    let animated = value.follow("adt").is_some_and(|adt| {
        adt.ptr("action") != 0
            || adt.list("nla_tracks").next().is_some()
            || adt.list("drivers").next().is_some()
    });
    if animated || value.list("constraints").next().is_some() || value.ptr("rigidbody_object") != 0 {
        return Ok(true);
    }
    match engine.ptr(object, "parent")? {
        Some(parent) if parents => moves(engine, parent, parents),
        _ => Ok(false),
    }
}

/// Members of the collection instanced by `instancer`, recursively, in the
/// order of Blender's collection object cache.
fn duplis(
    engine: &NativeEngine,
    mode: InstanceMode,
    by_address: &HashMap<u64, Handle>,
    instancer: Handle,
    world: DMat4,
    path: &mut Vec<u64>,
    indices: &mut Vec<usize>,
    out: &mut Vec<Dupli>,
) -> DomResult<()> {
    let value = engine.value(instancer)?;
    if value.int("transflag") & (1 << 8) == 0 {
        return Ok(());
    }
    let Some(collection) = value.follow("instance_collection") else {
        return Ok(());
    };
    let (collection_hidden, object_hidden) = match mode {
        InstanceMode::Render => (COLLECTION_HIDE_RENDER, 4),
        InstanceMode::Viewport => (COLLECTION_HIDE_VIEWPORT, 1),
    };
    let offset = Vec3::from_array(collection.floats::<3>("instance_offset")).as_dvec3();
    let mut members = Vec::new();
    let mut seen = HashSet::new();
    let mut visited = HashSet::new();
    let mut pending = vec![collection];
    while let Some(collection) = pending.pop() {
        if !visited.insert(collection.old()) || collection.int("flag") & collection_hidden != 0 {
            continue;
        }
        for entry in collection.list("gobject") {
            let old = entry.ptr("ob");
            if old != 0 && seen.insert(old) {
                members.push(old);
            }
        }
        let children: Vec<_> = collection
            .list("children")
            .filter_map(|child| child.follow("collection"))
            .collect();
        pending.extend(children.into_iter().rev());
    }
    let base = world * DMat4::from_translation(-offset);
    for (index, old) in members.into_iter().enumerate() {
        let Some(&object) = by_address.get(&old) else {
            continue;
        };
        if hide_flags(engine, object) & object_hidden != 0 {
            continue;
        }
        let matrix = base * matrix_world(engine, object)?;
        path.push(old);
        indices.push(index);
        out.push(Dupli { object, path: path.clone(), indices: indices.clone(), world: matrix });
        if !path[..path.len() - 1].contains(&old) {
            duplis(engine, mode, by_address, object, matrix, path, indices, out)?;
        }
        path.pop();
        indices.pop();
    }
    Ok(())
}

fn all_duplis(
    engine: &NativeEngine,
    mode: InstanceMode,
    by_address: &HashMap<u64, Handle>,
    instancers: &[Handle],
) -> DomResult<Vec<Dupli>> {
    let mut out = Vec::new();
    for &instancer in instancers {
        let world = matrix_world(engine, instancer)?;
        let mut path = vec![instancer.old()];
        duplis(engine, mode, by_address, instancer, world, &mut path, &mut Vec::new(), &mut out)?;
    }
    Ok(out)
}

/// Make the document evaluate as `evaluation_mode` asks and write subdivision
/// surfaces as their control meshes. Returns the schemes of those objects.
fn prepare(engine: &mut NativeEngine, state: &mut State, objects: &[Handle]) -> DomResult<HashMap<Handle, mesh::Subdivision>> {
    let mut schemes = HashMap::new();
    let mut changed = false;
    let (render, subdivision) = (state.options.render, state.options.subdivision);
    for &object in objects {
        let is_mesh = engine.value(object)?.int("type") == 1;
        let modifiers = engine.modifiers(object)?;
        if render {
            for &modifier in &modifiers {
                let copy = |engine: &mut NativeEngine, src, dst| -> DomResult<bool> {
                    let value = engine.get_json(modifier, src)?;
                    if value == engine.get_json(modifier, dst)? {
                        return Ok(false);
                    }
                    engine.set_json(modifier, dst, value)?;
                    Ok(true)
                };
                let result = copy(engine, "show_render", "show_viewport").inspect(|&flag| changed |= flag);
                let result = if matches!(engine.modifier_kind(modifier)?, "SUBSURF" | "MULTIRES") {
                    result.and(copy(engine, "render_levels", "levels").inspect(|&flag| changed |= flag))
                } else {
                    result
                };
                if let Err(error) = result {
                    let name = engine.value(object)?.id_name().to_owned();
                    state.warn(format!("'{name}': its render modifier settings are driven, viewport ones are exported: {error}"));
                }
            }
        }
        if !is_mesh {
            continue;
        }
        if let Some(&last) = modifiers.last()
            && engine.modifier_kind(last)? == "SUBSURF"
            && engine.get_json(last, "show_viewport")?.as_bool() == Some(true)
            && subdivision != options::Subdivide::Tessellate
        {
            let simple = engine.get_json(last, "subdivision_type").ok().as_ref().and_then(Json::as_str) == Some("SIMPLE");
            if subdivision == options::Subdivide::Match {
                if simple {
                    let name = engine.value(object)?.id_name().to_owned();
                    state.warn(format!("'{name}': USD has no simple subdivision scheme, the control mesh is written as a polygon mesh"));
                } else {
                    schemes.insert(object, mesh::Subdivision::read(engine, last)?);
                }
            }
            engine.set_json(last, "show_viewport", json!(false))?;
            changed = true;
        }
    }
    if changed {
        engine.prepare_polygon_export()?;
    }
    Ok(schemes)
}

/// The objects of the view layer the export starts from, in collection order.
fn candidates(engine: &NativeEngine, options: &Options) -> DomResult<Vec<Handle>> {
    let layer = engine.view_layer()?;
    let by_address: HashMap<u64, Handle> = engine.items(Kind::Object).into_iter().map(|h| (h.old(), h)).collect();
    let bases: Vec<u64> = engine.value(layer)?.list("object_bases").map(|base| base.ptr("object")).collect();
    let mut hidden_from_render = HashSet::new();
    if options.visible_only && options.render {
        let scene = engine.active_scene()?;
        if let Some(root) = engine.value(scene)?.follow("master_collection") {
            let mut shown = HashSet::new();
            let mut all = HashSet::new();
            let mut pending = vec![(root, false)];
            while let Some((collection, hidden)) = pending.pop() {
                let hidden = hidden || collection.int("flag") & COLLECTION_HIDE_RENDER != 0;
                for entry in collection.list("gobject") {
                    all.insert(entry.ptr("ob"));
                    if !hidden {
                        shown.insert(entry.ptr("ob"));
                    }
                }
                pending.extend(collection.list("children").filter_map(|c| c.follow("collection")).map(|c| (c, hidden)));
            }
            hidden_from_render = all.difference(&shown).copied().collect();
        }
    }
    let mut out = Vec::with_capacity(bases.len());
    for old in bases {
        let Some(&object) = by_address.get(&old) else {
            continue;
        };
        if options.visible_only {
            let visible = if options.render {
                hide_flags(engine, object) & 4 == 0 && !hidden_from_render.contains(&old)
            } else {
                engine.api_object_visibility_get(object, None, "visible")?
            };
            if !visible {
                continue;
            }
        }
        out.push(object);
    }
    if !options.visible_only {
        // Objects outside the view layer are still exported when asked by name.
        let listed: HashSet<Handle> = out.iter().copied().collect();
        let scene = engine.active_scene()?;
        if let Some(root) = engine.value(scene)?.follow("master_collection") {
            let members = ba_core::dom::deformable::collection_objects(root);
            out.extend(
                engine.items(Kind::Object).into_iter().filter(|h| members.contains(&h.old()) && !listed.contains(h)),
            );
        }
    }
    Ok(out)
}

fn type_enabled(engine: &NativeEngine, options: &Options, object: Handle) -> DomResult<bool> {
    // Blender's `mark_as_weak_export`: other object types only hold children.
    Ok(match engine.value(object)?.int("type") {
        0 => true,
        1 | 3 | 4 | 5 => options.meshes,
        2 | 27 => options.curves,
        10 => options.lights,
        11 => options.cameras,
        25 => options.armatures,
        28 => options.points,
        29 => options.volumes,
        _ => false,
    })
}

struct Graph {
    nodes: Vec<Node>,
    roots: Vec<usize>,
    instancers: Vec<Handle>,
}

fn graph(
    engine: &mut NativeEngine,
    state: &mut State,
    wanted: Option<&HashSet<String>>,
    candidates: &[Handle],
    by_address: &HashMap<u64, Handle>,
    animate: bool,
) -> DomResult<Graph> {
    let options = &state.options;
    let members = match &options.collection {
        Some(name) => {
            let collection = engine.find(Kind::Collection, name)?;
            Some(ba_core::dom::deformable::collection_objects(engine.value(collection)?))
        }
        None => None,
    };
    let mut strong = HashSet::new();
    for &object in candidates {
        let name = engine.value(object)?.id_name();
        let chosen = wanted.is_none_or(|w| w.contains(name)) && members.as_ref().is_none_or(|m| m.contains(&object.old()));
        if chosen && type_enabled(engine, options, object)? {
            strong.insert(object);
        }
    }
    // Strong objects pull their parents in, weakly when not chosen themselves.
    let mut order = Vec::new();
    let mut placed = HashMap::<Handle, usize>::new();
    let mut nodes = Vec::<Node>::new();
    for &object in candidates {
        if !strong.contains(&object) {
            continue;
        }
        let mut chain = Vec::new();
        let mut next = Some(object);
        while let Some(h) = next {
            if placed.contains_key(&h) || chain.contains(&h) {
                break;
            }
            chain.push(h);
            next = engine.ptr(h, "parent")?;
        }
        while let Some(h) = chain.pop() {
            let parent = engine.ptr(h, "parent")?.and_then(|p| placed.get(&p).copied());
            placed.insert(h, nodes.len());
            order.push(nodes.len());
            nodes.push(Node::new(h, parent, None, !strong.contains(&h)));
        }
    }
    let instancers: Vec<Handle> = order
        .iter()
        .map(|&i| &nodes[i])
        .filter(|n| !n.weak)
        .map(|n| n.object)
        .filter(|&o| engine.value(o).is_ok_and(|v| v.int("transflag") & (1 << 8) != 0 && v.follow("instance_collection").is_some()))
        .collect();
    let mode = if state.options.render { InstanceMode::Render } else { InstanceMode::Viewport };
    let found = all_duplis(engine, mode, by_address, &instancers)?;
    let mut dupli_nodes = HashMap::<Vec<u64>, usize>::new();
    let mut suffixes = Vec::new();
    for dupli in &found {
        let parent_path = &dupli.path[..dupli.path.len() - 1];
        let instancer = if parent_path.len() == 1 {
            by_address.get(&parent_path[0]).and_then(|h| placed.get(h).copied())
        } else {
            dupli_nodes.get(parent_path).copied()
        };
        // A member parented to another member of the same instance nests under it.
        let sibling = engine.ptr(dupli.object, "parent")?.and_then(|p| {
            let mut path = parent_path.to_vec();
            path.push(p.old());
            dupli_nodes.get(&path).copied()
        });
        // Each instance gets a transform writer even if its data writer is disabled.
        dupli_nodes.insert(dupli.path.clone(), nodes.len());
        let suffix: Vec<String> = dupli.indices.iter().map(usize::to_string).collect();
        suffixes.push((nodes.len(), suffix.join("-")));
        nodes.push(Node::new(dupli.object, sibling.or(instancer), Some(dupli.path.clone()), false));
    }
    // Prune weak subtrees without anything strong below.
    let mut keep = vec![false; nodes.len()];
    for i in 0..nodes.len() {
        if !nodes[i].weak {
            let mut next = Some(i);
            while let Some(n) = next {
                if keep[n] {
                    break;
                }
                keep[n] = true;
                next = nodes[n].parent;
            }
        }
    }
    let mut roots = Vec::new();
    for i in 0..nodes.len() {
        if !keep[i] {
            continue;
        }
        match nodes[i].parent {
            Some(p) => nodes[p].children.push(i),
            None => roots.push(i),
        }
    }
    let suffixes: HashMap<usize, String> = suffixes.into_iter().collect();
    name_nodes(engine, state, &mut nodes, &roots, &suffixes, "")?;
    for node in &mut nodes {
        let value = engine.value(node.object)?;
        let include_parent = value.ptr("parent") != 0 && matches!(value.int("partype"), 6 | 7);
        node.animated = animate && (node.dupli.is_some() || moves(engine, node.object, include_parent)?);
    }
    Ok(Graph { nodes, roots, instancers })
}

impl Node {
    fn new(object: Handle, parent: Option<usize>, dupli: Option<Vec<u64>>, weak: bool) -> Self {
        Self {
            object,
            parent,
            children: Vec::new(),
            dupli,
            weak,
            name: String::new(),
            path: String::new(),
            xform: Out::new("", "Xform"),
            animated: false,
            data: None,
            hair: Vec::new(),
            reference: None,
        }
    }
}

fn name_nodes(
    engine: &NativeEngine,
    state: &State,
    nodes: &mut [Node],
    roots: &[usize],
    suffixes: &HashMap<usize, String>,
    parent_path: &str,
) -> DomResult<()> {
    let prefix = if parent_path.is_empty() { state.options.root.as_str() } else { parent_path };
    let mut used = HashSet::new();
    if parent_path.is_empty() {
        used.insert(material::SCOPE.to_owned());
    }
    for &i in roots {
        let value = engine.value(nodes[i].object)?;
        let name = match suffixes.get(&i) {
            Some(suffix) => format!("{}-{suffix}", value.id_name()),
            None => value.id_name().to_owned(),
        };
        let name = names::unique(state.safe(&name), &mut used);
        let path = format!("{prefix}/{name}");
        nodes[i].xform.prim.name.clone_from(&name);
        nodes[i].name = name;
        nodes[i].path = path.clone();
        let children = nodes[i].children.clone();
        name_nodes(engine, state, nodes, &children, suffixes, &path)?;
    }
    Ok(())
}

/// Decide each node's data writer.
fn assign_data(
    engine: &NativeEngine,
    state: &mut State,
    graph: &mut Graph,
    schemes: &HashMap<Handle, mesh::Subdivision>,
    animate: bool,
) -> DomResult<()> {
    let mut originals = HashMap::<Handle, usize>::new();
    if state.options.instancing {
        for (i, node) in graph.nodes.iter().enumerate() {
            if node.dupli.is_none() && !node.weak {
                originals.insert(node.object, i);
            }
        }
    }
    for i in 0..graph.nodes.len() {
        let (object, weak, is_dupli, has_children) = {
            let n = &graph.nodes[i];
            (n.object, n.weak, n.dupli.is_some(), !n.children.is_empty())
        };
        if state.options.instancing && is_dupli && !weak {
            match originals.get(&object) {
                Some(&original) => {
                    graph.nodes[i].reference = Some(original);
                    continue;
                }
                None => {
                    originals.insert(object, i);
                }
            }
        }
        let value = engine.value(object)?;
        let ty = value.int("type");
        if weak || !type_enabled(engine, &state.options, object)? {
            continue;
        }
        // A duplicator hidden in the final render only places its copies.
        let transflag = value.int("transflag");
        if transflag & ((1 << 4) | (1 << 8) | (1 << 9) | (1 << 11)) != 0
            && value.field("duplicator_visibility_flag").is_some()
            && value.int("duplicator_visibility_flag") & if state.options.render { 2 } else { 1 } == 0
        {
            continue;
        }
        let Some(data) = engine.ptr(object, "data")? else {
            continue;
        };
        let data_value = engine.value(data)?;
        let data_name = data_value.id_name().to_owned();
        let data_adt = data_value.follow("adt").is_some_and(|adt| {
            adt.ptr("action") != 0 || adt.list("nla_tracks").next().is_some() || adt.list("drivers").next().is_some()
        });
        let key_adt = data_value.follow("key").and_then(|k| k.follow("adt")).is_some_and(|adt| {
            adt.ptr("action") != 0 || adt.list("nla_tracks").next().is_some() || adt.list("drivers").next().is_some()
        });
        // Active rigid bodies with deforming collision, or a modifier that may
        // depend on time.
        let deforming = value
            .follow("rigidbody_object")
            .is_some_and(|body| body.int("type") == 0 && body.int("flag") & (1 << 7) != 0)
            || engine.modifiers(object)?.iter().try_fold(false, |any, &m| {
                DomResult::Ok(any || engine.modifier_kind(m)? != "SUBSURF")
            })?;
        let animated = if ty == 25 {
            animate && value.follow("adt").is_some()
        } else {
            animate && (data_adt || key_adt || deforming)
        };
        let (type_name, kind) = match ty {
            1 | 3 | 4 | 5 => {
                let scheme = schemes.get(&object).copied();
                ("Mesh", DataKind::Mesh(mesh::MeshState::new(scheme)))
            }
            2 | 27 => ("BasisCurves", DataKind::Curves),
            10 => ("", DataKind::Light),
            11 => ("Camera", DataKind::Camera),
            25 => ("Skeleton", DataKind::Armature(skel::ArmatureState::default())),
            28 => ("Points", DataKind::Points),
            29 => ("Volume", DataKind::Volume),
            _ => continue,
        };
        let shape_keys = ty == 1 && state.options.shapekeys && data_value.ptr("key") != 0;
        let merged = state.options.merge_xform
            && ty != 25
            && !shape_keys
            && !has_children
            && !(state.options.instancing && is_dupli);
        let out = Out::new(state.safe(&data_name), type_name);
        graph.nodes[i].data = Some(Data { out, kind, animated, merged });
    }
    Ok(())
}

/// Blender's `mat4_decompose`: a mirrored matrix negates every scale axis.
fn decompose(m: DMat4) -> (DVec3, DQuat, DVec3) {
    let mut basis = glam::DMat3::from_mat4(m);
    let mut scale = DVec3::new(basis.x_axis.length(), basis.y_axis.length(), basis.z_axis.length());
    basis.x_axis = basis.x_axis.normalize_or_zero();
    basis.y_axis = basis.y_axis.normalize_or_zero();
    basis.z_axis = basis.z_axis.normalize_or_zero();
    if basis.determinant() < 0. {
        basis = -basis;
        scale = -scale;
    }
    let rotation = DQuat::from_mat3(&basis).normalize();
    (m.w_axis.truncate(), rotation, scale)
}

/// Blender's XYZ Euler angles: of the two solutions, the smaller one.
fn euler_xyz(q: DQuat) -> [f64; 3] {
    let (z, y, x) = q.to_euler(glam::EulerRot::ZYX);
    let wrap = |a: f64| {
        let a = a.rem_euclid(std::f64::consts::TAU);
        if a > std::f64::consts::PI { a - std::f64::consts::TAU } else { a }
    };
    let other = [wrap(x + std::f64::consts::PI), wrap(std::f64::consts::PI - y), wrap(z + std::f64::consts::PI)];
    let first = [x, y, z];
    let sum = |v: &[f64; 3]| v.iter().map(|a| a.abs()).sum::<f64>();
    if sum(&other) < sum(&first) { other } else { first }
}

fn write_xform(out: &mut Out, mode: XformMode, local: DMat4, time: Option<f64>) {
    let identity = local.abs_diff_eq(DMat4::IDENTITY, 1e-9);
    if time.is_none() && identity {
        return;
    }
    let order: &[&str] = match mode {
        XformMode::Matrix => {
            let value = Value::Matrix(Box::new(local.to_cols_array()));
            out.attr(None, "xformOp:transform", "matrix4d", value, time);
            &["xformOp:transform"]
        }
        XformMode::Trs | XformMode::Tos => {
            let (t, r, s) = decompose(local);
            out.attr(None, "xformOp:translate", "double3", Value::Double3(t.to_array()), time);
            let rotation = if mode == XformMode::Trs {
                let e = euler_xyz(r).map(|a| a.to_degrees() as f32);
                out.attr(None, "xformOp:rotateXYZ", "float3", Value::Float3(e), time);
                "xformOp:rotateXYZ"
            } else {
                let q = if r.w < 0. { -r } else { r };
                let q = [q.w as f32, q.x as f32, q.y as f32, q.z as f32];
                out.attr(None, "xformOp:orient", "quatf", Value::Quatf(q), time);
                "xformOp:orient"
            };
            out.attr(None, "xformOp:scale", "float3", Value::Float3(s.as_vec3().to_array()), time);
            &["xformOp:translate", rotation, "xformOp:scale"]
        }
    };
    let order = Value::Tokens(order.iter().map(|&s| s.to_owned()).collect());
    out.prim.uniform("xformOpOrder", "token[]", order);
}

/// Scale to stage units, then turn Blender's Z up onto the chosen axes.
fn root_matrix(options: &Options) -> DMat4 {
    let scale = DMat4::from_scale(DVec3::splat(1. / options.meters_per_unit));
    match options.axes {
        Some((forward, up)) => DMat4::from_mat3(glam::DMat3::from_cols(forward.cross(up), forward, up)) * scale,
        None => scale,
    }
}

fn frame_times(animation: Option<(i64, i64)>) -> Vec<Option<i64>> {
    match animation {
        Some((start, end)) => (start..=end).map(Some).collect(),
        None => vec![None],
    }
}

fn seek(engine: &mut NativeEngine, frame: i32) -> DomResult<()> {
    if engine.frame() != frame || engine.subframe() != 0. {
        engine.frame_set(frame)?;
        engine.prepare_polygon_export()?;
    }
    Ok(())
}

fn sample_frame(
    engine: &mut NativeEngine,
    state: &mut State,
    graph: &mut Graph,
    by_address: &HashMap<u64, Handle>,
    frame: Option<i64>,
    first: bool,
) -> DomResult<()> {
    if let Some(frame) = frame {
        let frame = i32::try_from(frame).map_err(|_| ShimError::range("frame outside scene limits"))?;
        seek(engine, frame)?;
    }
    let time = frame.map(|f| f as f64);
    let mode = if state.options.render { InstanceMode::Render } else { InstanceMode::Viewport };
    let dupli_worlds: HashMap<Vec<u64>, DMat4> = all_duplis(engine, mode, by_address, &graph.instancers)?
        .into_iter()
        .map(|d| (d.path, d.world))
        .collect();
    let root = if state.options.root.is_empty() { root_matrix(&state.options) } else { DMat4::IDENTITY };
    let mut worlds = Vec::with_capacity(graph.nodes.len());
    for node in &graph.nodes {
        worlds.push(match &node.dupli {
            Some(path) => dupli_worlds.get(path).copied().unwrap_or(DMat4::IDENTITY),
            None => matrix_world(engine, node.object)?,
        });
    }
    for i in 0..graph.nodes.len() {
        let node = &graph.nodes[i];
        if node.path.is_empty() {
            continue;
        }
        if first || node.animated {
            let local = match node.parent {
                Some(p) => {
                    if worlds[p].determinant().abs() < 1e-20 {
                        state.warn(format!("'{}': its parent's transform is singular", node.name));
                        DMat4::IDENTITY
                    } else {
                        worlds[p].inverse() * worlds[i]
                    }
                }
                None => root * worlds[i],
            };
            let time = if node.animated { time } else { None };
            let mode = state.options.xform;
            write_xform(&mut graph.nodes[i].xform, mode, local, time);
        }
        let Node { object, path, data, hair, .. } = &mut graph.nodes[i];
        let object = *object;
        let Some(data) = data else {
            continue;
        };
        if !first && !data.animated {
            continue;
        }
        let time = if data.animated { time } else { None };
        let data_path = if data.merged { path.clone() } else { format!("{path}/{}", data.out.prim.name) };
        match &mut data.kind {
            DataKind::Mesh(mesh_state) => {
                mesh::write(engine, state, object, &data_path, &mut data.out, mesh_state, time, frame, worlds[i])?;
                if first && state.options.hair {
                    *hair = shapes::hair(engine, state, object)?;
                }
            }
            DataKind::Curves => shapes::curves(engine, state, object, &mut data.out, time)?,
            DataKind::Camera => shapes::camera(engine, state, object, &mut data.out, time)?,
            DataKind::Light => shapes::light(engine, state, object, &mut data.out, time)?,
            DataKind::Points => shapes::points(engine, state, object, &mut data.out, time)?,
            DataKind::Volume => shapes::volume(engine, state, object, &data_path, &mut data.out, time)?,
            DataKind::Armature(armature) => skel::sample(engine, state, object, &data_path, &mut data.out, armature, time)?,
        }
    }
    Ok(())
}

/// Common Blender parts of an object's and its data's prims.
fn describe(engine: &NativeEngine, state: &State, node: &mut Node) -> DomResult<()> {
    let properties = state.properties();
    let name = engine.value(node.object)?.id_name().to_owned();
    properties.blender_name(&mut node.xform.prim, "object_name", &name);
    properties.write(engine, node.object, &mut node.xform.prim, None)?;
    if let Some(data) = &mut node.data
        && let Some(id) = engine.ptr(node.object, "data")?
    {
        let name = engine.value(id)?.id_name().to_owned();
        properties.blender_name(&mut data.out.prim, "data_name", &name);
        // The no-main mesh Blender builds from BMesh retains geometry
        // attributes, not the original mesh ID's custom properties.
        if !state.options.triangulate || !matches!(data.kind, DataKind::Mesh(_)) {
            properties.write(engine, id, &mut data.out.prim, None)?;
        }
    }
    Ok(())
}

fn prototype_materials(data: &mut Prim<'static>, path: &str) -> Prim<'static> {
    fn remap(prim: &mut Prim<'static>, scope: &mut Prim<'static>, path: &str) {
        for (property, value) in &mut prim.props {
            if (property == "material:binding" || property.starts_with("material:binding:"))
                && let Property::Relationship { targets, .. } = value
            {
                for target in targets {
                    let Some((_, name)) = target.rsplit_once('/') else { continue };
                    if !scope.children.iter().any(|mat| mat.name == name) {
                        let mut material = Prim::new(name, "Material");
                        material.references.push(target.clone());
                        scope.children.push(material);
                    }
                    *target = format!("{path}/{}/{name}", material::SCOPE);
                }
            }
        }
        for child in &mut prim.children {
            remap(child, scope, path);
        }
    }

    let mut scope = Prim::new(material::SCOPE, "Scope");
    remap(data, &mut scope, path);
    scope
}

fn assemble(
    nodes: &mut [Option<Node>], paths: &[String], prototypes: &HashSet<usize>, i: usize,
) -> Option<Prim<'static>> {
    let node = nodes[i].take()?;
    let mut prim = node.xform.finish();
    if let Some(original) = node.reference {
        prim.references = vec![paths[original].clone()];
        prim.instanceable = true;
        return Some(prim);
    }
    if let Some(data) = node.data {
        let merged = data.merged;
        let mut data = data.out.finish();
        let scope = prototypes.contains(&i).then(|| prototype_materials(&mut data, &paths[i]));
        if merged {
            if !data.type_name.is_empty() {
                prim.type_name = data.type_name;
            }
            for api in data.apis {
                prim.api(api);
            }
            prim.active = data.active;
            for (name, property) in data.props {
                prim.set_property(name, property);
            }
            prim.children.extend(data.children);
        } else {
            prim.children.push(data);
        }
        if let Some(scope) = scope.filter(|scope| !scope.children.is_empty()) {
            prim.children.push(scope);
        }
    }
    prim.children.extend(node.hair.into_iter().map(Out::finish));
    for child in node.children {
        if let Some(child) = assemble(nodes, paths, prototypes, child) {
            prim.children.push(child);
        }
    }
    Some(prim)
}

fn build(
    engine: &mut NativeEngine,
    state: &mut State,
    wanted: Option<&HashSet<String>>,
    animation: Option<(i64, i64)>,
) -> DomResult<(Layer<'static>, Vec<String>)> {
    let candidates = candidates(engine, &state.options)?;
    let by_address: HashMap<u64, Handle> = engine.items(Kind::Object).into_iter().map(|h| (h.old(), h)).collect();
    let schemes = prepare(engine, state, &candidates)?;
    let frames = frame_times(animation);
    if let Some(Some(first)) = frames.first() {
        let first = i32::try_from(*first).map_err(|_| ShimError::range("frame outside scene limits"))?;
        // Authored transforms can have changed since this frame was evaluated.
        engine.frame_set(first)?;
        engine.prepare_polygon_export()?;
    }
    let animate = animation.is_some();
    let mut graph = graph(engine, state, wanted, &candidates, &by_address, animate)?;
    assign_data(engine, state, &mut graph, &schemes, animate)?;
    for (index, &frame) in frames.iter().enumerate() {
        sample_frame(engine, state, &mut graph, &by_address, frame, index == 0)?;
    }
    for node in &mut graph.nodes {
        if !node.path.is_empty() {
            describe(engine, state, node)?;
        }
    }
    let objects = graph
        .nodes
        .iter()
        .filter(|n| !n.weak && n.dupli.is_none())
        .map(|n| engine.value(n.object).map(|v| v.id_name().to_owned()))
        .collect::<DomResult<Vec<_>>>()?;
    skel::bind(engine, state, &mut graph_skin(&mut graph))?;

    let mut prototypes = HashSet::new();
    if state.options.instancing {
        for (index, node) in graph.nodes.iter().enumerate() {
            if let Some(original) = node.reference {
                prototypes.insert(original);
            } else if node.dupli.is_some() {
                prototypes.insert(index);
            }
        }
    }
    let paths: Vec<String> = graph.nodes.iter().map(|n| n.path.clone()).collect();
    let mut nodes: Vec<Option<Node>> = graph.nodes.into_iter().map(Some).collect();
    let mut prims = Vec::new();
    for &root in &graph.roots {
        if let Some(prim) = assemble(&mut nodes, &paths, &prototypes, root) {
            prims.push(prim);
        }
    }
    if state.options.convert_world && state.options.lights {
        let mut used = prims.iter().map(|p| p.name.clone()).collect();
        prims.extend(material::dome(engine, state, &mut used)?);
    }
    let material_time = frames.first().copied().flatten().map(|frame| frame as f64);
    if let Some(scope) = state.materials.scope(engine, &mut state.warnings, &state.options, material_time)? {
        prims.push(scope);
    }
    let mut layer = Layer {
        documentation: "Blender v5.3.1".to_owned(),
        meters_per_unit: state.options.meters_per_unit,
        up_axis: state.options.up_token,
        ..Default::default()
    };
    if animation.is_some() {
        let scene = engine.active_scene()?;
        let number = |key: &str, fallback: f64| {
            engine.get_json(scene, key).ok().and_then(|v| v.as_f64()).unwrap_or(fallback)
        };
        let fps = number("render.fps", 24.) / number("render.fps_base", 1.);
        let (start, end) = animation.unwrap_or((1, 250));
        layer.timing = Some((fps, start as f64, end as f64));
    }
    layer.prims = nest_root(state, prims);
    layer.default_prim = layer.prims.first().map(|p| p.name.clone()).unwrap_or_default();
    skel::promote_roots(&mut layer);
    if let Some(prim) = layer.prims.first_mut()
        && (!state.options.label.is_empty() || !state.options.description.is_empty())
    {
        prim.api("AccessibilityAPI:default");
        if !state.options.label.is_empty() {
            prim.set(
                "accessibility:default:label",
                "string",
                Value::String(Cow::Owned(state.options.label.clone())),
            );
        }
        if !state.options.description.is_empty() {
            prim.set(
                "accessibility:default:description",
                "string",
                Value::String(Cow::Owned(state.options.description.clone())),
            );
        }
    }
    Ok((layer, objects))
}

/// Skinned meshes and the armatures they follow, for the skeleton binding.
fn graph_skin(graph: &mut Graph) -> Vec<skel::Member<'_>> {
    let mut out = Vec::new();
    for node in &mut graph.nodes {
        let Some(data) = &mut node.data else {
            continue;
        };
        let part = match &mut data.kind {
            DataKind::Mesh(mesh) => skel::Part::Mesh(mesh),
            DataKind::Armature(armature) => skel::Part::Armature(armature),
            _ => continue,
        };
        out.push(skel::Member {
            object: node.object,
            path: &node.path,
            out: &mut data.out,
            part,
            xform: &mut node.xform,
            merged: data.merged,
        });
    }
    out
}

/// Put the prims under the generated Xforms of `root_prim_path`.
fn nest_root(state: &State, mut prims: Vec<Prim<'static>>) -> Vec<Prim<'static>> {
    let parts: Vec<&str> = state.options.root.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return prims;
    }
    let mut inner: Option<Prim<'static>> = None;
    for (depth, part) in parts.iter().enumerate().rev() {
        let mut prim = Prim::new(*part, "Xform");
        prim.generated = true;
        match inner.take() {
            Some(child) => prim.children.push(child),
            None => prim.children = std::mem::take(&mut prims),
        }
        // The full root path carries the conversion and the colour space.
        if depth + 1 == parts.len() {
            prim.api("ColorSpaceAPI");
            prim.uniform("colorSpace:name", "token", Value::Token("lin_rec709_scene".into()));
            root_ops(&state.options, &mut prim);
        }
        inner = Some(prim);
    }
    inner.into_iter().collect()
}

/// `UsdGeomXformCommonAPI` on the root prim: rotation, then scale.
fn root_ops(options: &Options, prim: &mut Prim<'static>) {
    let mut order = Vec::new();
    if let Some((forward, up)) = options.axes {
        let turn = glam::DMat3::from_cols(forward.cross(up), forward, up);
        let angles = euler_xyz(DQuat::from_mat3(&turn)).map(|a| a.to_degrees() as f32);
        prim.set("xformOp:rotateXYZ", "float3", Value::Float3(angles));
        order.push("xformOp:rotateXYZ".to_owned());
    }
    if options.meters_per_unit != 1. {
        let s = (1. / options.meters_per_unit) as f32;
        prim.set("xformOp:scale", "float3", Value::Float3([s; 3]));
        order.push("xformOp:scale".to_owned());
    }
    if !order.is_empty() {
        prim.uniform("xformOpOrder", "token[]", Value::Tokens(order));
    }
}

fn stage(path: &std::path::Path, layer: &Layer<'_>, text: bool) -> Result<(Output, u64), CommandError> {
    let io = |e: std::io::Error| failed(format!("Cannot write '{}': {e}", path.display()));
    let staged = stage_beside(path)?;
    let mut out = std::io::BufWriter::with_capacity(128 * 1024, std::fs::File::create(&staged).map_err(io)?);
    if text {
        usda::write(layer, &mut out).map_err(io)?;
    } else {
        usdc::write(layer, &mut out).map_err(io)?;
    }
    out.flush().map_err(io)?;
    let len = out.get_ref().metadata().map_err(io)?.len();
    Ok((Output { path: path.to_owned(), data: Payload::Staged(staged) }, len))
}

/// A `.usdz` package: the crate first, then its textures.
fn package(path: &std::path::Path, layer: &Layer<'_>, textures: Vec<(String, Vec<u8>)>) -> Result<(Output, u64), CommandError> {
    let io = |e: std::io::Error| failed(format!("Cannot write '{}': {e}", path.display()));
    let package_error = |e: &dyn std::fmt::Display| failed(format!("Cannot package '{}': {e}", path.display()));
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("stage");
    let mut root = std::io::Cursor::new(Vec::new());
    usdc::write(layer, &mut root).map_err(io)?;
    let staged = stage_beside(path)?;
    let out = std::io::BufWriter::with_capacity(128 * 1024, std::fs::File::create(&staged).map_err(io)?);
    let mut archive = openusd::usdz::ArchiveWriter::new(out);
    archive.add_layer(&format!("{stem}.usdc"), root.get_ref()).map_err(|e| package_error(&e))?;
    for (name, bytes) in textures {
        archive.add_layer(&name, &bytes).map_err(|e| package_error(&e))?;
    }
    let mut out = archive.finish().map_err(|e| package_error(&e))?;
    out.flush().map_err(io)?;
    let len = out.get_ref().metadata().map_err(io)?.len();
    Ok((Output { path: path.to_owned(), data: Payload::Staged(staged) }, len))
}

pub(in super::super) fn export(
    ctx: &mut NativeContext<'_>,
    path: PathBuf,
    params: &Json,
    selection: &Selection,
    animation: Option<(i64, i64)>,
    warnings: Vec<String>,
) -> Result<Json, CommandError> {
    let started = Instant::now();
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    let package_output = extension == "usdz";
    let mut options = Options::read(params)?;
    options.animation = animation.is_some();
    let wanted = scene::wanted(ctx.engine, selection)?;
    let mut state = State {
        materials: material::Materials::new(&path, package_output),
        options,
        warnings,
    };
    let extract = ba_core::dom::file_phase("usd.extract");
    ctx.engine.prepare_polygon_export()?;
    let checkpoint = ctx.engine.checkpoint();
    let built = build(ctx.engine, &mut state, wanted.as_ref(), animation);
    let textures = match &built {
        Ok(_) => state.materials.textures(ctx, &mut state.warnings, &state.options),
        Err(_) => Ok(Vec::new()),
    };
    let restored = if ctx.engine.changed_since(&checkpoint) {
        ctx.engine.restore(&checkpoint)
    } else {
        Ok(())
    };
    let (layer, objects) = built?;
    restored?;
    let textures = textures?;
    drop(extract);
    if layer.prims.is_empty() {
        return Err(invalid("Nothing to export: no selected USD prims", "Select an object or omit 'objects'."));
    }
    let encode = ba_core::dom::file_phase("usd.encode");
    let mut outputs = Vec::new();
    let bytes = if package_output {
        let (output, len) = package(&path, &layer, textures)?;
        outputs.push(output);
        len
    } else {
        let (output, len) = stage(&path, &layer, extension == "usda")?;
        outputs.push(output);
        let dir = path.parent().unwrap_or(std::path::Path::new("."));
        for (name, data) in textures {
            outputs.push(Output::bytes(ctx.files.destination(&dir.join(name))?, data));
        }
        len
    };
    drop(layer);
    drop(encode);
    let publish = ba_core::dom::file_phase("usd.publish");
    ctx.files.publish(outputs)?;
    drop(publish);
    let mut warnings = std::mem::take(&mut state.warnings);
    scene::append_warnings(&mut warnings, ctx.engine.cached_evaluation_warnings());
    let mut result = json!({
        "path": path,
        "format": "usd",
        "bytes": bytes,
        "objects": objects,
        "apply_modifiers": true,
        "elapsed_ms": elapsed_ms(started),
    });
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_files_usdc_large_columns_use_composed_geometry() {
        let points: Vec<_> = (0..90_000)
            .map(|i| [(i / 3) as f32, f32::from(u8::from(i % 3 == 1)), f32::from(u8::from(i % 3 == 2))])
            .collect();
        let mut static_mesh = Prim::new("Static", "Mesh");
        static_mesh.token("subdivisionScheme", "none");
        static_mesh.set("points", "point3f[]", Value::Float3s(Cow::Borrowed(&points)));
        static_mesh.set("faceVertexCounts", "int[]", Value::Ints(Cow::Borrowed(&[3; 16])));
        static_mesh.set("faceVertexIndices", "int[]", Value::Ints(Cow::Owned((0..48).collect())));
        let rest = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
        let moved = [[0., 0., 1.], [1., 0., 1.], [0., 1., 1.]];
        let mut sampled = Prim::new("Sampled", "Mesh");
        sampled.token("subdivisionScheme", "none");
        sampled.set("points", "point3f[]", Value::Float3s(Cow::Borrowed(&rest)))
            .samples.push((0., Value::Float3s(Cow::Borrowed(&moved))));
        sampled.set("faceVertexCounts", "int[]", Value::Ints(Cow::Borrowed(&[3])));
        sampled.set("faceVertexIndices", "int[]", Value::Ints(Cow::Borrowed(&[0, 1, 2])));
        let layer = Layer {
            meters_per_unit: 1.,
            up_axis: "Z",
            prims: vec![static_mesh, sampled],
            ..Default::default()
        };
        let mut output = std::io::Cursor::new(Vec::new());
        usdc::write(&layer, &mut output).unwrap();
        assert!(output.get_ref().len() >= 1 << 20);
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("columns.usdc");
        std::fs::write(&source, output.into_inner()).unwrap();
        let mut engine = NativeEngine::new().unwrap();
        let mut files = crate::native_assets_ops::files::DirectFiles;
        let mut ctx = NativeContext { engine: &mut engine, files: &mut files };
        crate::native_assets_ops::import::asset_import(&mut ctx, &json!({"path": source})).unwrap();

        let mesh = engine.find(Kind::Mesh, "Static").unwrap();
        let read = engine.mesh_read(mesh).unwrap();
        assert_eq!(read.positions, points);
        assert_eq!(read.face_offsets, (0..=48).step_by(3).collect::<Vec<i32>>());
        assert_eq!(read.corner_verts, (0..48).collect::<Vec<i32>>());
        let mesh = engine.find(Kind::Mesh, "Sampled").unwrap();
        let read = engine.mesh_read(mesh).unwrap();
        assert_eq!(read.positions, moved);
        assert_eq!(read.corner_verts, [0, 1, 2]);
    }
}
