//! RNA properties with computed values or writes affecting multiple fields.
use super::{Handle, Key, NativeEngine, Record, Result, ShimError, Value, json};
use std::{collections::{BTreeMap, HashMap, HashSet}, sync::LazyLock};

type TreeMetadata = (String, String, String, bool);
type NodeMetadata = (String, f64, f64);
type Metadata = (
    BTreeMap<String, TreeMetadata>,
    BTreeMap<String, NodeMetadata>,
    BTreeMap<String, String>,
);
static METADATA: LazyLock<Metadata> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../nested/node_metadata53.json"))
        .expect("generated Blender node metadata")
});

// Blender 5.3's unconnected geometry sockets, indexed by node class, direction and identifier.
// Single-valued declarations are omitted. Load this only for an inferred-structure query.
static SOCKET_STRUCTURE: LazyLock<BTreeMap<String, [BTreeMap<String, String>; 2]>> =
    LazyLock::new(|| {
        serde_json::from_str(include_str!("../nested/socket_structure53.json"))
            .expect("generated Blender socket structures")
    });

#[derive(Clone, Copy, PartialEq, Eq)]
enum Structure { Single, Dynamic, Field, Grid, List }

impl Structure {
    fn named(name: &str) -> Self {
        match name {
            "FIELD" => Self::Field,
            "GRID" => Self::Grid,
            "LIST" => Self::List,
            "DYNAMIC" => Self::Dynamic,
            _ => Self::Single,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Single => "SINGLE", Self::Dynamic => "DYNAMIC", Self::Field => "FIELD",
            Self::Grid => "GRID", Self::List => "LIST",
        }
    }

    fn stored(code: i64) -> Self {
        match code {
            1 => Self::Single, 3 => Self::Field, 4 => Self::Grid, 5 => Self::List,
            _ => Self::Dynamic,
        }
    }

    fn supported(self, socket: Record<'_>) -> Self {
        let ty = socket.int("type");
        match self {
            Self::Field if !matches!(ty, 0 | 1 | 2 | 4 | 6 | 7 | 14 | 15 | 16) => Self::Single,
            Self::Grid if !matches!(ty, 0 | 1 | 4 | 6) => Self::Single,
            _ => self,
        }
    }

    fn merge(self, rhs: Self) -> Self {
        use Structure::*;
        match (self, rhs) {
            (Dynamic, _) | (_, Dynamic) => Dynamic,
            (Single, v) | (v, Single) => v,
            (Field, Grid) | (Grid, Field) => Grid,
            (Field, List) | (List, Field) => List,
            _ => self,
        }
    }
}

fn declared_structure(node: Record<'_>, socket: Record<'_>, paired: Option<Record<'_>>) -> Structure {
    let output = socket.int("in_out") == 2;
    let id = socket.string("identifier");
    let node_type = node.string("idname");
    if id == "__extend__" || matches!(node_type, "NodeGroupInput" | "NodeGroupOutput" | "NodeReroute") {
        return Structure::Dynamic;
    }
    let list = match (node_type, output) {
        ("NodeCombineBundle", false) | ("NodeSeparateBundle", true) => Some("items"),
        ("NodeClosureOutput", false) | ("NodeEvaluateClosure", true) => Some("output_items.items"),
        ("NodeClosureInput", true) | ("NodeEvaluateClosure", false) => Some("input_items.items"),
        _ => None,
    };
    if let Some(list) = list
        && let Some(id) = id.strip_prefix("Item_").and_then(|id| id.parse::<i64>().ok())
        && let Some(storage) = (if node_type == "NodeClosureInput" { paired } else { Some(node) }).and_then(|n| n.follow("storage"))
        && let Some(item) = storage.array(list).find(|item| item.int("identifier") == id)
    {
        return Structure::stored(item.int("structure_type"));
    }
    SOCKET_STRUCTURE.get(node_type).and_then(|sides| sides[usize::from(output)].get(id))
        .map_or(Structure::Single, |name| Structure::named(name))
}

fn interface_structures(tree: Record<'_>) -> HashMap<(&str, bool), Structure> {
    let mut interfaces = HashMap::new();
    let Some(root) = tree.field("tree_interface.root_panel") else { return interfaces; };
    let children = |panel: Record<'_>| panel.pointers("items_array").take(panel.int("items_num").max(0) as usize).collect::<Vec<_>>();
    let mut pending = children(root);
    let mut seen = HashSet::new();
    while let Some(old) = pending.pop() {
        if !seen.insert(old) { continue; }
        let Some(item) = tree.get(old) else { continue; };
        match item.ty() {
            "bNodeTreeInterfacePanel" => pending.extend(children(item)),
            "bNodeTreeInterfaceSocket" => {
                let id = item.string("identifier");
                let structure = Structure::stored(item.int("structure_type"));
                if item.int("flag") & 1 != 0 { interfaces.insert((id, true), structure); }
                if item.int("flag") & 2 != 0 { interfaces.insert((id, false), structure); }
            }
            _ => (),
        }
    }
    interfaces
}

/// Dynamic outputs are either automatic (resolved from downstream demand) or
/// inherit the structure of the particular inputs named in their declaration.
enum StructureInputs { All, Only(&'static [&'static str]), SameItem, Switch }

fn structure_inputs(node: &str, output: &str) -> Option<StructureInputs> {
    use StructureInputs::*;
    Some(match node {
        "GeometryNodeIndexSwitch" | "GeometryNodeImageTexture" | "NodeEnableOutput" => All,
        "GeometryNodeMenuSwitch" if output == "Output" => All,
        "GeometryNodeMenuSwitch" => Only(&["Menu"]),
        "GeometryNodeSwitch" => Switch,
        "GeometryNodeBake" => SameItem,
        "GeometryNodeSampleCurve" => Only(&["Factor", "Length", "Curve Index"]),
        "GeometryNodeProximity" => Only(&["Source Position", "Sample Group ID"]),
        "GeometryNodeRaycast" => Only(&["Source Position", "Ray Direction", "Ray Length"]),
        "GeometryNodeSampleGrid" => Only(&["Position"]),
        "GeometryNodeSampleGridIndex" => Only(&["X", "Y", "Z"]),
        "GeometryNodeSampleIndex" => Only(&["Index"]),
        "GeometryNodeSampleNearest" => Only(&["Sample Position"]),
        "GeometryNodeSampleNearestSurface" => Only(&["Sample Position", "Sample Group ID"]),
        "GeometryNodeSampleUVSurface" => Only(&["Sample UV"]),
        _ => return None,
    })
}

fn has_implicit_field(node: &str, input: &str) -> bool {
    matches!((node, input),
        ("GeometryNodeClusterByConnected" | "GeometryNodeClusterByDistance" |
         "GeometryNodeIndexOfNearest" | "GeometryNodeInstancesToPoints" |
         "GeometryNodeMeshToPoints" | "GeometryNodeRasterizePoints" |
         "GeometryNodeSampleGrid" | "GeometryNodeSetPosition", "Position") |
        ("GeometryNodeCurveOfPoint" | "GeometryNodeOffsetPointInCurve", "Point Index") |
        ("GeometryNodePointsOfCurve", "Curve Index") |
        ("GeometryNodeExtrudeMesh", "Offset") |
        ("GeometryNodeImageTexture", "Vector") |
        ("GeometryNodeMergePoints", "Merge ID") |
        ("GeometryNodeCornersOfEdge", "Edge Index") |
        ("GeometryNodeCornersOfFace", "Face Index") |
        ("GeometryNodeCornersOfVertex" | "GeometryNodeEdgesOfVertex", "Vertex Index") |
        ("GeometryNodeEdgesOfCorner" | "GeometryNodeFaceOfCorner" |
         "GeometryNodeOffsetCornerInFace" | "GeometryNodeVertexOfCorner", "Corner Index") |
        ("GeometryNodeProximity" | "GeometryNodeRaycast", "Source Position") |
        ("GeometryNodeSampleNearest" | "GeometryNodeSampleNearestSurface", "Sample Position") |
        ("GeometryNodeScaleElements", "Center") |
        ("GeometryNodeSetInstanceTransform", "Transform") |
        ("GeometryNodeSetMeshNormal", "Custom Normal")
    )
}

fn matching_socket<'a>(node: Record<'a>, output: bool, identifier: &str) -> Option<Record<'a>> {
    node.list(if output { "outputs" } else { "inputs" })
        .find(|socket| socket.string("identifier") == identifier && socket.int("flag") & 8 == 0)
}

struct SocketInference<'a> {
    incoming: HashMap<u64, Vec<(Record<'a>, Record<'a>)>>,
    outgoing: HashMap<u64, Vec<(Record<'a>, Record<'a>)>>,
    resolved: HashMap<u64, Structure>,
    pairs: HashMap<u64, Record<'a>>,
    interface: HashMap<(&'a str, bool), Structure>,
    group_inputs: HashMap<&'a str, Structure>,
    ancestors: Vec<u64>,
}

impl<'a> SocketInference<'a> {
    fn new(tree: Record<'a>) -> Self {
        let nodes: HashMap<_, _> = tree.list("nodes").map(|node| (node.int("identifier"), node)).collect();
        let mut pairs = HashMap::new();
        for node in nodes.values() {
            if !matches!(node.string("idname"), "GeometryNodeSimulationInput" | "GeometryNodeRepeatInput" | "NodeClosureInput") { continue; }
            if let Some(output) = node.follow("storage").and_then(|storage| nodes.get(&storage.int("output_node_id"))) {
                pairs.insert(node.old(), *output);
                pairs.insert(output.old(), *node);
            }
        }
        let mut graph = Self {
            incoming: HashMap::new(), outgoing: HashMap::new(), resolved: HashMap::new(), pairs,
            interface: interface_structures(tree), group_inputs: HashMap::new(), ancestors: vec![tree.old()],
        };
        for link in tree.list("links").filter(|link| link.int("flag") & 18 == 2) {
            let (Some(source), Some(from), Some(target), Some(to)) =
                (link.follow("fromnode"), link.follow("fromsock"), link.follow("tonode"), link.follow("tosock"))
            else { continue; };
            if (from.int("flag") | to.int("flag")) & 8 != 0 { continue; }
            graph.incoming.entry(to.old()).or_default().push((source, from));
            graph.outgoing.entry(from.old()).or_default().push((target, to));
        }
        graph
    }

    fn declaration(&self, node: Record<'a>, socket: Record<'a>) -> Structure {
        let output = socket.int("in_out") == 2;
        let identifier = socket.string("identifier");
        let node_type = node.string("idname");
        if matches!(node_type, "NodeGroupInput" | "NodeGroupOutput") {
            return self.interface.get(&(identifier, output)).copied().unwrap_or(Structure::Dynamic);
        }
        declared_structure(node, socket, self.pairs.get(&node.old()).copied())
    }

    fn group_output(&mut self, node: Record<'a>, socket: Record<'a>, group: Record<'a>) -> Structure {
        if self.ancestors.contains(&group.old()) { return Structure::Dynamic; }
        let mut inner = Self::new(group);
        if let Some(&value) = inner.interface.get(&(socket.string("identifier"), false))
            && value != Structure::Dynamic
        { return value; }
        inner.ancestors.extend_from_slice(&self.ancestors);
        for input in node.list("inputs").filter(|input| input.int("flag") & 8 == 0) {
            inner.group_inputs.insert(input.string("identifier"), self.infer(node, input));
        }
        group.list("nodes").find(|output| output.string("idname") == "NodeGroupOutput" && output.int("flag") & 64 != 0)
            .and_then(|node| matching_socket(node, false, socket.string("identifier")).map(|input| inner.infer(node, input)))
            .unwrap_or(Structure::Dynamic)
    }

    fn zone_initializer(&self, node: Record<'a>, socket: Record<'a>) -> Option<(Record<'a>, Record<'a>)> {
        let id = socket.string("identifier");
        if !id.starts_with("Item_") { return None; }
        let node = match node.string("idname") {
            "GeometryNodeRepeatInput" | "GeometryNodeSimulationInput" => node,
            "GeometryNodeRepeatOutput" | "GeometryNodeSimulationOutput" => *self.pairs.get(&node.old())?,
            _ => return None,
        };
        matching_socket(node, false, id).map(|socket| (node, socket))
    }

    fn infer(&mut self, node: Record<'a>, socket: Record<'a>) -> Structure {
        if let Some(&value) = self.resolved.get(&socket.old()) { return value; }
        let output = socket.int("in_out") == 2;
        let declaration = self.declaration(node, socket);
        let initializer = output.then(|| self.zone_initializer(node, socket)).flatten();
        self.resolved.insert(socket.old(), Structure::Dynamic);
        let initial = initializer.map(|(owner, input)| self.infer(owner, input));
        if let Some(initial) = initial { self.resolved.insert(socket.old(), initial); }
        let value = if !output {
            let linked = self.incoming.get(&socket.old()).map_or(0, Vec::len);
            if linked == 0 {
                if has_implicit_field(node.string("idname"), socket.string("identifier")) {
                    Structure::Field
                } else {
                    Structure::Single
                }
            } else {
                let mut value: Option<Structure> = None;
                for i in 0..linked {
                    let (source, from) = self.incoming[&socket.old()][i];
                    let next = self.infer(source, from);
                    value = Some(value.map_or(next, |value| value.merge(next)));
                }
                value.unwrap_or(declaration)
            }
        } else if let Some(initial) = initial {
            let end = match node.string("idname") {
                "GeometryNodeRepeatOutput" | "GeometryNodeSimulationOutput" => Some(node),
                _ => self.pairs.get(&node.old()).copied(),
            };
            end.and_then(|end| matching_socket(end, false, socket.string("identifier"))
                .map(|feedback| initial.merge(self.infer(end, feedback)))).unwrap_or(initial)
        } else if node.string("idname") == "NodeReroute" {
            node.list("inputs").next().map_or(declaration, |input| self.infer(node, input))
        } else if node.string("idname") == "GeometryNodeGroup"
            && let Some(group) = node.follow("id")
        {
            self.group_output(node, socket, group)
        } else if node.string("idname") == "NodeGroupInput" && declaration == Structure::Dynamic
            && let Some(&value) = self.group_inputs.get(socket.string("identifier"))
        {
            value
        } else if let Some(dependency) = structure_inputs(node.string("idname"), socket.string("identifier"))
            && declaration == Structure::Dynamic
        {
            node.list("inputs").filter(|input| {
                let id = input.string("identifier");
                input.int("flag") & 8 == 0 && id != "__extend__" && match dependency {
                    StructureInputs::All => true,
                    StructureInputs::Only(inputs) => inputs.contains(&id),
                    StructureInputs::SameItem => id == socket.string("identifier"),
                    StructureInputs::Switch => id != "Switch" ||
                        matches!(socket.int("type"), 0 | 1 | 2 | 4 | 6 | 7 | 14 | 15 | 16),
                }
            }).map(|input| self.infer(node, input)).reduce(Structure::merge).unwrap_or(declaration)
        } else if declaration == Structure::Dynamic {
            let mut required = None;
            let mut conflict = false;
            for &(target, to) in self.outgoing.get(&socket.old()).into_iter().flatten() {
                let demand = self.declaration(target, to);
                if demand == Structure::Dynamic { continue; }
                required = Some(match (required, demand) {
                    (None, _) => demand,
                    (Some(prev), _) if prev == demand => prev,
                    (Some(Structure::Single), Structure::Field) | (Some(Structure::Field), Structure::Single) => Structure::Single,
                    (Some(prev), _) => { conflict = true; prev }
                });
            }
            if conflict { declaration } else { required.unwrap_or(declaration) }
        } else {
            declaration
        }.supported(socket);
        self.resolved.insert(socket.old(), value);
        value
    }
}

const PREVIEW: i64 = 1;

impl NativeEngine {
    pub fn editor_inferred_structures(
        &self, tree: Handle, node: Handle, input: bool,
    ) -> Result<HashMap<String, &'static str>> {
        let tree = self.value(tree)?;
        let node = self.value(node)?;
        let mut graph = SocketInference::new(tree);
        Ok(node.list(if input { "inputs" } else { "outputs" })
            .filter(|socket| socket.string("identifier") != "__extend__")
            .map(|socket| (socket.string("identifier").to_owned(), graph.infer(node, socket).name()))
            .collect())
    }

    pub fn clear_preview_range(&mut self, scene: Handle) -> Result<()> {
        self.writable(scene)?;
        let record = self.value(scene)?;
        if record.ty() != "Scene" {
            return Err(ShimError::value("expected a Scene"));
        }
        let flags = record.int("r.flag") & !PREVIEW;
        self.edit(|e| {
            e.int(scene.key, "r.flag", flags)?;
            e.int(scene.key, "r.psfra", 0)?;
            e.int(scene.key, "r.pefra", 0)
        })
    }
}
const AUDIO_MUTE: i64 = 1;
const AUDIO_SYNC: i64 = 2;
const FRAME_DROP: i64 = 1 << 3;
const FIXED_THREADS: i64 = 1 << 19;
const PROFILE_HANDLES: &[(&str, i64)] = &[("FREE", 0), ("AUTO", 1), ("VECTOR", 2), ("ALIGN", 3)];

fn flag(old: i64, mask: i64, enabled: bool) -> i64 {
    if enabled { old | mask } else { old & !mask }
}

impl NativeEngine {
    pub fn editor_node_wire_styles(&self,tree:Handle)->Result<Value> {
        let tree=self.value(tree)?;
        if tree.ty()!="bNodeTree"{return Err(ShimError::rna_type("expected a NodeTree"));}
        let mut inference=(tree.string("idname")=="GeometryNodeTree").then(||SocketInference::new(tree));
        let links=tree.list("links").map(|link|{
            let field=inference.as_mut().is_some_and(|g|{
                let (Some(node),Some(socket))=(link.follow("fromnode"),link.follow("fromsock"))else{return false;};
                matches!(socket.int("type"),0|1|2|4|6|7|14|15|16)
                    &&matches!(g.infer(node,socket),Structure::Dynamic|Structure::Field)
            });
            (link.int("flag"),field)
        }).collect::<Vec<_>>();
        let (curving,dash)=self.with_user_preferences(|u|{
            let Some(theme)=u.list(u.root(),"themes").next()else{return Ok((5,0.5));};
            Ok((u.int(theme,"space_node.noodle_curving").unwrap_or(5).clamp(0,10),
                u.float(theme,"space_node.dash_alpha").unwrap_or(0.5).clamp(0.,1.)))
        })?;
        Ok(json!({"curving":curving,"dash":dash,"links":links}))
    }
}

pub(super) fn get(
    engine: &NativeEngine,
    h: Handle,
    record: Record<'_>,
    path: &str,
) -> Option<Value> {
    if let Some(value) = super::colorspace::get(engine, record, path) {
        return Some(value);
    }
    Some(match (record.ty(), path) {
        ("Editing", "selected_retiming_keys") => {
            let list = record.follow("current_meta_strip")
                .or_else(|| record.follow("metastack.last").and_then(|meta| meta.follow("parseq")))
                .unwrap_or(record);
            json!(list.list("seqbase").any(|strip| {
                strip.array("retiming_keys").take(strip.int("retiming_keys_num").max(0) as usize)
                    .any(|key| key.int("flag") & (1 << 4) != 0)
            }))
        }
        ("Lamp", "temperature_color") => {
            let rgb = if record.int("mode") & (1 << 24) != 0 {
                crate::blend_bridge::light_temperature_rgb(record.float("temperature") as f32)
            } else {
                [1.0; 3]
            };
            json!(rgb)
        }
        ("Brush", "texture_slot.name" | "mask_texture_slot.name") => {
            let field = if path == "texture_slot.name" { "mtex.tex" } else { "mask_mtex.tex" };
            json!(record.follow(field).map_or("", |texture| texture.id_name()))
        }
        ("Brush", _) if path.contains("_capabilities.") => json!(brush_capability(record, h.owner(), path)?),
        ("Material", "is_grease_pencil") => json!(record.ptr("gp_style") != 0),
        ("Material", "blend_method") if record.field("surface_render_method").is_some() => {
            json!(if record.int("surface_render_method") == 1 { "BLEND" } else { "HASHED" })
        }
        ("Image", "is_multiview") => json!(
            record
                .list("views")
                .next()
                .is_some_and(|view| view.ptr("next") != 0 || !view.string("name").is_empty())
        ),
        ("Image", "is_stereo_3d") => {
            let mut left = false;
            let mut right = false;
            for view in record.list("views") {
                left |= view.string("name") == "left";
                right |= view.string("name") == "right";
            }
            json!(left && right)
        }
        ("ParticleSettings", "is_fluid") => json!((3..=12).contains(&record.int("type"))),
        ("ParticleSettings", "active_instanceweight_index") => json!(
            record
                .list("dupliweights")
                .position(|item| item.int("flag") & 1 != 0)
                .unwrap_or(0)
        ),
        ("ParticleSystem", "active_particle_target_index") => json!(
            record
                .list("targets")
                .position(|item| item.int("flag") & 1 != 0)
                .unwrap_or(0)
        ),
        ("ParticleSystem", "has_multiple_caches") => {
            json!(record.ptr("ptcaches.first") != record.ptr("ptcaches.last"))
        }
        ("ParticleSystem", "is_edited") => json!(
            record
                .follow("part")
                .is_some_and(|part| part.int("type") == 2)
                && record.int("flag") & (1 << 11) != 0
        ),
        ("ExplodeModifierData", "vertex_group") => {
            let name = record
                .int("vgroup")
                .checked_sub(1)
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| {
                    engine
                        .handle(Key::id(h.owner()))
                        .ok()
                        .and_then(|object| engine.collection_items(object, "vertex_groups").ok())
                        .and_then(|groups| {
                            groups
                                .get(index)
                                .and_then(|&group| engine.value(group).ok())
                        })
                });
            json!(name.map_or("", |group| group.string("name")))
        }
        ("GreasePencilTimeModifierData", "frame_start" | "frame_end") => {
            json!(record.int(if path == "frame_start" {
                "sfra"
            } else {
                "efra"
            }))
        }
        ("GreasePencilOpacityModifierData", "color_factor") => json!(record.float("color_factor")),
        ("GreasePencilBuildModifierData", "time_mode") => json!(match record.int("time_mode") {
            1 => "PERCENTAGE",
            2 => "DRAWSPEED",
            _ => "FRAMES",
        }),
        ("MeshDeformModifierData", "is_bound") => json!(record.ptr("bindcagecos") != 0),
        ("SurfaceDeformModifierData", "is_bound") => json!(record.ptr("verts") != 0),
        ("CorrectiveSmoothModifierData", "is_bind") => json!(record.ptr("bind_coords") != 0),
        ("LaplacianDeformModifierData", "is_bind") => {
            json!(record.int("flag") & 1 != 0 && record.ptr("vertexco") != 0)
        }
        ("Scene", "use_preview_range") => json!(record.int("r.flag") & PREVIEW != 0),
        ("Scene", "frame_preview_start") => json!(record.int("r.psfra")),
        ("Scene", "frame_preview_end") => json!(record.int("r.pefra")),
        ("Scene", "use_audio") => json!(record.int("audio.flag") & AUDIO_MUTE == 0),
        ("Scene", "sync_mode") => json!(if record.int("audio.flag") & AUDIO_SYNC != 0 {
            "AUDIO_SYNC"
        } else if record.int("flag") & FRAME_DROP != 0 {
            "FRAME_DROP"
        } else {
            "NONE"
        }),
        ("Scene", "render.threads") => json!(if record.int("r.mode") & FIXED_THREADS != 0 {
            record.int("r.threads").max(1)
        } else {
            std::thread::available_parallelism().map_or(1, |n| n.get() as i64)
        }),
        ("Scene", "render.threads_mode") => json!(if record.int("r.mode") & FIXED_THREADS != 0 {
            "FIXED"
        } else {
            "AUTO"
        }),
        ("Scene", "render.use_spherical_stereo") => json!(record.string("r.engine") == "CYCLES"),
        ("Scene", "render.views_format") => json!(if record.int("r.views_format") == 1 {
            "MULTIVIEW"
        } else {
            "STEREO_3D"
        }),
        ("Scene", "render.views.active_index") => json!(record.int("r.actview")),
        ("bNodeTree", "bl_label" | "bl_description" | "bl_icon" | "bl_use_group_interface") => {
            let tags = METADATA.0.get(record.string("idname"))?;
            match path {
                "bl_label" => json!(tags.0),
                "bl_description" => json!(tags.1),
                "bl_icon" => json!(tags.2),
                _ => json!(tags.3),
            }
        }
        ("bNode", "color_tag") => {
            let id = record.string("idname");
            match id {
                "ShaderNodeMapRange" | "ShaderNodeMix" => {
                    let tag =
                        match super::super::generated_rna::get(record, h.owner(), "data_type")?
                            .ok()?
                            .as_str()
                        {
                            Some("VECTOR" | "FLOAT_VECTOR") => "VECTOR",
                            Some("RGBA" | "COLOR") if id == "ShaderNodeMix" => "COLOR",
                            _ => "CONVERTER",
                        };
                    json!(tag)
                }
                "CompositorNodeGroup" | "GeometryNodeGroup" | "ShaderNodeGroup" => {
                    if let Some(tree) = record.follow("id") {
                        let tag = super::super::generated_rna::get(tree, tree.old(), "color_tag")?
                            .ok()?;
                        if tag == "NONE" { json!("GROUP") } else { tag }
                    } else {
                        json!("GROUP")
                    }
                }
                _ => json!(METADATA.1.get(id)?.0),
            }
        }
        ("bNode", "height") => json!(record.float("height")),
        ("bNodeSocket", "bl_subtype_label") => json!(METADATA.2.get(record.string("idname"))?),
        ("bNodeSocket", "link_limit") => {
            let id = record.string("idname");
            json!(if record.int("flag") & (1 << 11) != 0 || matches!(id, "NodeSocketVirtual" | "NodeSocketUndefined") {
                4095
            } else if record.int("type") >= 0 {
                if record.int("in_out") == 1 { 1 } else { 4095 }
            } else {
                record.int("limit")
            })
        }
        ("CurveProfilePoint", "location") => json!([record.float("x"), record.float("y")]),
        ("CurveProfilePoint", "handle_type_1" | "handle_type_2") => {
            let value = record.int(if path == "handle_type_1" { "h1" } else { "h2" });
            json!(PROFILE_HANDLES.iter().find(|&&(_, id)| id == value)?.0)
        }
        ("bNodeSocket", "inferred_structure_type" | "is_icon_visible" | "is_inactive") => {
            let owner = record.file().get(h.owner())?;
            let tree = if owner.ty() == "bNodeTree" {
                owner
            } else {
                owner.follow("nodetree").or_else(|| owner.follow("compositing_node_group"))?
            };
            if path == "inferred_structure_type" {
                match tree.string("idname") {
                    "GeometryNodeTree" => (),
                    "CompositorNodeTree" => return Some(json!("SINGLE")),
                    _ => return Some(json!("DYNAMIC")),
                }
            }
            let output = record.int("in_out") == 2;
            let socket_owner = tree.list("nodes").find(|node| {
                node.list(if output { "outputs" } else { "inputs" })
                    .any(|socket| socket.old() == h.old())
            })?;
            let flags = record.int("flag");
            if path == "is_inactive" {
                json!(!output && socket_owner.list("outputs").next().is_some()
                    && (flags & (1 << 3) != 0 || !switch_uses_input(tree, socket_owner, record, false)))
            } else if path == "is_icon_visible" {
                json!(
                    flags & ((1 << 1) | (1 << 3)) == 0
                        && (socket_owner.int("flag") & (1 << 3) != 0 || flags & (1 << 14) == 0)
                        && (output || switch_uses_input(tree, socket_owner, record, true))
                )
            } else {
                json!(SocketInference::new(tree).infer(socket_owner, record).name())
            }
        }
        ("bNode", "dimensions") => {
            // Blender computes this from the editor's runtime draw bounds, not the saved width.
            json!([0.0, 0.0])
        }
        (ty, "is_override_data") if ty.ends_with("ModifierData") => {
            json!(record.int("modifier.flag") & 1 == 0)
        }
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum SocketConstant {
    Integer(i64),
    Float(f32),
    Vector([f32; 3]),
}

impl SocketConstant {
    fn read(socket: Record<'_>) -> Option<Self> {
        let value = socket.follow("default_value")?;
        Some(match value.ty() {
            "bNodeSocketValueBoolean" | "bNodeSocketValueInt" | "bNodeSocketValueMenu" => Self::Integer(value.int("value")),
            "bNodeSocketValueFloat" => Self::Float(value.float("value")),
            "bNodeSocketValueVector" => Self::Vector(value.floats("value")),
            _ => return None,
        })
    }

    fn integer(self) -> Option<i64> {
        match self {
            Self::Integer(n) => Some(n),
            Self::Float(n) => n.is_finite().then_some(n as i64),
            Self::Vector(_) => None,
        }
    }

    fn boolean(self) -> Option<bool> {
        match self {
            Self::Integer(n) => Some(n != 0),
            Self::Float(n) => n.is_finite().then_some(n != 0.),
            Self::Vector(_) => None,
        }
    }

    fn factors(self) -> [f32; 3] {
        match self {
            Self::Integer(n) => [n as f32; 3],
            Self::Float(n) => [n; 3],
            Self::Vector(n) => n,
        }
    }
}

// Follow only provably constant values: runtime fields, animated inputs and
// kernels whose value cannot be inferred must leave every branch available.
fn socket_constant<'a>(
    tree: Record<'a>, input: Record<'a>, groups: &mut Vec<(Record<'a>, Record<'a>)>, depth: u16,
) -> Option<SocketConstant> {
    if depth >= 128 || input.int("flag") & 8 != 0 || tree.ptr("adt") != 0 {
        return None;
    }
    let Some(link) = tree.list("links").find(|link| {
        link.ptr("tosock") == input.old() && link.int("flag") & 18 == 2
            && link.follow("fromsock").is_some_and(|source| source.int("flag") & 8 == 0)
    }) else {
        return SocketConstant::read(input);
    };
    let source = link.follow("fromnode")?;
    let output = link.follow("fromsock")?;
    if source.int("flag") & (1 << 9) != 0 {
        return None;
    }
    match source.string("idname") {
        "ShaderNodeValue" | "CompositorNodeValue" => SocketConstant::read(output),
        "FunctionNodeInputBool" => Some(SocketConstant::Integer(source.follow("storage")?.int("boolean"))),
        "FunctionNodeInputInt" => Some(SocketConstant::Integer(source.follow("storage")?.int("integer"))),
        "FunctionNodeInputVector" => Some(SocketConstant::Vector(source.follow("storage")?.floats("vector"))),
        "NodeReroute" => socket_constant(tree, source.list("inputs").next()?, groups, depth + 1),
        "NodeGroupInput" => {
            let &(parent, call) = groups.last()?;
            let identifier = output.string("identifier");
            let input = call.list("inputs").find(|s| s.string("identifier") == identifier)?;
            groups.pop();
            let value = socket_constant(parent, input, groups, depth + 1);
            groups.push((parent, call));
            value
        }
        "GeometryNodeGroup" | "ShaderNodeGroup" | "CompositorNodeGroup" | "TextureNodeGroup" => {
            let child = source.follow("id")?;
            let group_output = child.list("nodes").find(|node| {
                node.string("idname") == "NodeGroupOutput" && node.int("flag") & (1 << 6) != 0
            })?;
            let identifier = output.string("identifier");
            let mapped = group_output.list("inputs").find(|s| s.string("identifier") == identifier)?;
            groups.push((tree, source));
            let value = socket_constant(child, mapped, groups, depth + 1);
            groups.pop();
            value
        }
        _ => None,
    }
}

fn switch_uses_input(tree: Record<'_>, node: Record<'_>, socket: Record<'_>, visibility: bool) -> bool {
    let idname = node.string("idname");
    if !matches!(idname, "GeometryNodeSwitch" | "GeometryNodeIndexSwitch" | "GeometryNodeMenuSwitch"
        | "ShaderNodeMix" | "ShaderNodeMixShader")
    {
        return true;
    }
    let Some(control) = node.list("inputs").find(|input| input.int("flag") & (1 << 3) == 0) else {
        return false;
    };
    if socket.old() == control.old() || visibility && idname != "GeometryNodeMenuSwitch" {
        return true;
    }
    if socket.string("idname") == "NodeSocketVirtual" {
        return false;
    }
    let Some(value) = socket_constant(tree, control, &mut Vec::new(), 0) else { return true; };
    let index = || node.list("inputs").position(|s| s.old() == socket.old());
    match idname {
        "GeometryNodeSwitch" => value.boolean().is_none_or(|value| index() == Some(if value { 2 } else { 1 })),
        "GeometryNodeIndexSwitch" => value.integer().is_none_or(|value| {
            index().and_then(|i| i.checked_sub(1)).is_some_and(|i| i as i64 == value)
        }),
        "GeometryNodeMenuSwitch" => {
            let Some(item) = index().and_then(|i| i.checked_sub(1))
                .and_then(|i| node.follow("storage")?.array("enum_definition.items_array").nth(i))
            else { return true; };
            value.integer().is_none_or(|value| value == item.int("identifier"))
        }
        "ShaderNodeMixShader" => match socket.string("identifier") {
            "Shader" => value.factors()[0] != 1.,
            "Shader_001" => value.factors()[0] != 0.,
            _ => true,
        },
        "ShaderNodeMix" => {
            let Some(storage) = node.follow("storage") else { return true; };
            if storage.int("data_type") == 2 && storage.int("blend_type") != 0 {
                return true;
            }
            let clamp = storage.int("clamp_factor") != 0;
            let only_a = |f| if clamp { f <= 0. } else { f == 0. };
            let only_b = |f| if clamp { f >= 1. } else { f == 1. };
            let factors = value.factors();
            match socket.string("name") {
                "A" => !factors.into_iter().all(only_b),
                "B" => !factors.into_iter().all(only_a),
                _ => true,
            }
        }
        _ => true,
    }
}

fn brush_capability(brush: Record<'_>, owner: u64, path: &str) -> Option<bool> {
    let (group, name) = path.split_once('.')?;
    let stroke = brush.int("stroke_method");
    let smooth = !matches!(stroke, 2 | 4 | 5 | 6);
    let spacing = matches!(stroke, 3 | 5 | 6);
    let mapping = brush.int("mtex.brush_map_mode");
    Some(match group {
        "brush_capabilities" => match name {
            "has_overlay" => matches!(mapping, 0 | 1 | 5),
            "has_random_texture_angle" | "has_spacing" => stroke != 2,
            "has_smooth_stroke" => smooth,
            _ => return None,
        },
        "image_paint_capabilities" => {
            let tool = brush.int("imagepaint_tool");
            match name {
                "has_accumulate" => !matches!(stroke, 1 | 2 | 4)
                    && !matches!(tool, 1 | 2 | 4)
                    && (brush.ptr("mtex.tex") == 0 || matches!(mapping, 1 | 2 | 5)),
                "has_radius" => tool != 4,
                "has_space_attenuation" => spacing && tool != 4,
                "has_color" => matches!(tool, 0 | 4),
                _ => return None,
            }
        }
        "vertex_paint_capabilities" if name == "has_color" => brush.int("vertexpaint_tool") == 0,
        "weight_paint_capabilities" if name == "has_weight" => brush.int("weightpaint_tool") == 0,
        "sculpt_capabilities" => {
            let tool = super::super::generated_rna::enum_identifier(brush, owner, "sculpt_brush_type")?;
            let paint = matches!(tool, "PAINT" | "SMEAR" | "BLUR");
            let grab = matches!(tool, "GRAB" | "SNAKE_HOOK" | "ELASTIC_DEFORM" | "POSE" | "BOUNDARY" | "THUMB" | "ROTATE")
                || tool == "CLOTH" && brush.int("cloth_deform_type") == 2;
            match name {
                "has_accumulate" => matches!(tool, "DRAW" | "DRAW_SHARP" | "TOPOLOGY" | "CREASE" | "BLOB" | "INFLATE"
                    | "CLAY" | "CLAY_STRIPS" | "CLAY_THUMB" | "ROTATE" | "PLANE" | "SCENE_PROJECT"),
                "has_auto_smooth" => !paint && !matches!(tool, "MASK" | "SMOOTH"),
                "has_normal_radius" | "has_hardness" => tool != "POSE",
                "has_tip_roundness" => matches!(tool, "CLAY_STRIPS" | "PAINT"),
                "has_topology_rake" => !matches!(tool, "GRAB" | "ROTATE" | "THUMB" | "DRAW_SHARP"
                    | "DISPLACEMENT_ERASER" | "TOPOLOGY" | "MASK"),
                "has_height" => tool == "LAYER",
                "has_plane_depth" | "has_plane_height" => tool == "PLANE",
                "has_jitter" => !grab && !matches!(stroke, 2 | 4),
                "has_normal_weight" => matches!(tool, "GRAB" | "SNAKE_HOOK" | "ELASTIC_DEFORM"),
                "has_rake_factor" => tool == "SNAKE_HOOK",
                "has_persistence" => matches!(tool, "LAYER" | "CLOTH"),
                "has_pinch_factor" => matches!(tool, "BLOB" | "CREASE" | "SNAKE_HOOK"),
                "has_plane_offset" => matches!(tool, "CLAY" | "CLAY_STRIPS" | "CLAY_THUMB" | "PLANE"),
                "has_random_texture_angle" | "has_strength_pressure" | "has_size_pressure"
                | "has_auto_smooth_pressure" | "has_hardness_pressure" => !grab,
                "has_sculpt_plane" => !matches!(tool, "MASK" | "SMOOTH" | "INFLATE" | "PINCH" | "POSE"),
                "has_color" => tool == "PAINT",
                "has_secondary_color" => matches!(tool, "BLOB" | "DRAW" | "DRAW_SHARP" | "INFLATE"
                    | "CLAY" | "CLAY_STRIPS" | "CLAY_THUMB" | "PINCH" | "CREASE" | "LAYER" | "MASK"),
                "has_smooth_stroke" => smooth && !grab,
                "has_space_attenuation" => spacing && !grab,
                "has_direction" => matches!(tool, "DRAW" | "DRAW_SHARP" | "CLAY" | "CLAY_STRIPS"
                    | "SMOOTH" | "LAYER" | "INFLATE" | "BLOB" | "CREASE" | "PLANE" | "PINCH" | "MASK" | "SCENE_PROJECT"),
                "has_gravity" => !paint && !matches!(tool, "MASK" | "DRAW_FACE_SETS" | "BOUNDARY"
                    | "SMOOTH" | "SIMPLIFY" | "DISPLACEMENT_SMEAR" | "DISPLACEMENT_ERASER"),
                "has_tilt" => matches!(tool, "DRAW" | "DRAW_SHARP" | "PLANE" | "CLAY_STRIPS"),
                "has_dyntopo" => !paint && !matches!(tool, "GRAB" | "ROTATE" | "CLOTH" | "THUMB" | "LAYER"
                    | "DISPLACEMENT_ERASER" | "DRAW_SHARP" | "TOPOLOGY" | "ELASTIC_DEFORM" | "BOUNDARY"
                    | "POSE" | "DRAW_FACE_SETS" | "SMOOTH" | "MASK"),
                _ => return None,
            }
        }
        _ => return None,
    })
}

pub(super) fn set_packed(
    engine: &mut NativeEngine,
    h: Handle,
    row: usize,
    path: &str,
    value: &Value,
    index: Option<i32>,
) -> Result<()> {
    use crate::dom::{generated_rna, nested};
    let record = engine.value(h)?;
    if record.ty() == "bNodePanelState" {
        return match path {
            "identifier" => Err(ShimError::read_only(path)),
            "is_collapsed" => {
                let value = value.as_bool().ok_or_else(|| ShimError::value("expected a boolean"))?;
                let flag = record.int("flag") as u8;
                let field = record.field("flag").ok_or_else(|| ShimError::missing("panel flags"))?;
                let next = (flag & !1) | u8::from(value);
                let offset = field.offset();
                if next != flag { engine.edit(|edit| edit.patch_data(h.key,offset,&[next]))?; }
                Ok(())
            }
            _ => Err(ShimError::missing(path)),
        };
    }
    if record.ty() == "CurveProfilePoint" {
        match path {
            "location" => {
                let point = super::vector(value, 2)?;
                if let Some(profile) = engine.curve_profile_of_point(h)? {
                    engine.preserve_curve_profile_samples(profile)?;
                }
                return engine.edit(|edit| {
                    let (offset, _, stride) = nested::geometry::field_layout(edit, "CurveProfilePoint", "x")?;
                    let endian = edit.file.header().endian;
                    let offset = row * stride + offset;
                    let bytes = edit.bytes_mut(h.key)?;
                    for (i, v) in point.into_iter().enumerate() {
                        super::super::animation::put_f32(bytes, offset + i * 4, v, endian)?;
                    }
                    Ok(())
                });
            }
            "handle_type_1" | "handle_type_2" => {
                let ty = PROFILE_HANDLES.iter().find(|&&(name, _)| value.as_str() == Some(name))
                    .ok_or_else(|| ShimError::value("unknown curve profile handle type"))?.1;
                return engine.curve_profile_selected_handle_set(h, ty);
            }
            _ => {}
        }
    }
    if index.is_some_and(|index| index != 0) {
        return Err(ShimError::range("expected a scalar packed property"));
    }
    let owner = engine.handle(Key::id(h.owner()))?;
    let segment_type = match engine.value(h)?.ty() {
        "GreasePencilDashModifierSegment" => Some("GreasePencilDashModifierSegment"),
        "GreasePencilTimeModifierSegment" => Some("GreasePencilTimeModifierSegment"),
        _ => None,
    };
    if segment_type.is_some() && path == "name" {
        let name = value
            .as_str()
            .filter(|s| !s.contains('\0'))
            .ok_or_else(|| ShimError::value("expected text without NUL"))?;
        let name = &name[..name.floor_char_boundary(name.len().min(63))];
        let object = engine.value(owner)?;
        let modifier = object
            .list("modifiers")
            .find(|item| item.ptr("segments_array") == h.old())
            .ok_or_else(|| ShimError::removed("missing modifier for segment"))?;
        let names = modifier
            .array("segments_array")
            .enumerate()
            .filter(|(i, _)| *i != row)
            .map(|(_, item)| item.string("name").to_owned())
            .collect::<Vec<_>>();
        let name = nested::unique_child_name(name, 63, &names);
        engine.edit(|edit| {
            let ty = edit.value(h.key)?.ty();
            let (offset, len, stride) = nested::geometry::field_layout(edit, ty, "name")?;
            let at = row * stride + offset;
            let bytes = &mut edit.bytes_mut(h.key)?[at..at + len];
            bytes.fill(0);
            bytes[..name.len()].copy_from_slice(name.as_bytes());
            Ok(())
        })?;
    } else {
        engine.edit(|edit| {
            let file = edit.file;
            let record = file
                .get(h.owner())
                .and_then(|owner| owner.owned_at(h.old(), row))
                .ok_or_else(|| ShimError::removed("missing packed row"))?;
            generated_rna::write_inline(edit, h.key, record.ty(), row, "", record, path, value)
        })?;
    }
    if let Some(ty) = segment_type {
        engine.note_animated_write(h, path, -1);
        engine.warn_stored_rna(owner, &format!("{ty}.{path}"))?;
    }
    Ok(())
}

pub(super) fn set(engine: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    if super::colorspace::set(engine, h, path, value)? {
        return Ok(true);
    }
    let record = engine.value(h)?;
    let boolean = || {
        value
            .as_bool()
            .ok_or_else(|| ShimError::value("expected a boolean"))
    };
    let integer = || {
        value
            .as_i64()
            .ok_or_else(|| ShimError::value("expected an integer"))
    };
    let key = h.key;
    match (record.ty(), path) {
        ("CurveProfile", "use_clip" | "use_sample_straight_edges" | "use_sample_even_lengths") => {
            let bit = match path {
                "use_clip" => 1,
                "use_sample_straight_edges" => 4,
                _ => 8,
            };
            let flag = flag(record.int("flag"), bit, boolean()?);
            engine.curve_profile_update(h, None, Some(flag), path == "use_clip", false)?;
        }
        ("MeshAutomaskingSettings", "use_automasking_cavity" | "use_automasking_cavity_inverted") => {
            let mask = if path == "use_automasking_cavity" { 1 << 4 } else { 1 << 5 };
            let old = record.int("flags");
            let updated = if boolean()? { (old & !(3 << 4)) | mask } else { old & !mask };
            engine.edit(|edit| edit.int(key, "flags", updated))?;
        }
        ("Object", "animation_visualization.motion_path.frame_start" | "animation_visualization.motion_path.frame_end") => {
            const MAX: i64 = 1_048_574 / 2;
            let frame = integer()?.clamp(-MAX, MAX);
            let (start, end) = if path.ends_with("frame_start") {
                let start = frame.min(MAX - 1);
                (start, record.int("avs.path_ef").clamp(start + 1, MAX))
            } else {
                (record.int("avs.path_sf").min(frame - 1), frame)
            };
            engine.edit(|edit| {
                edit.int(key, "avs.path_sf", start)?;
                edit.int(key, "avs.path_ef", end)
            })?;
        }
        ("bNode", "height") => {
            let (_, min, max) = METADATA
                .1
                .get(record.string("idname"))
                .ok_or_else(|| ShimError::missing("node height limits"))?;
            let height = value
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| ShimError::value("expected a finite height"))?
                .clamp(*min, *max);
            engine.edit(|edit| edit.floats(key, "height", &[height as f32]))?;
        }
        ("bNodeTree", "color_tag") => {
            let id = record.string("idname");
            let allowed = match value.as_str() {
                Some("ATTRIBUTE" | "GEOMETRY") => id == "GeometryNodeTree",
                Some("SHADER" | "SCRIPT") => id == "ShaderNodeTree",
                Some("DISTORT" | "FILTER" | "MATTE") => id == "CompositorNodeTree",
                Some("PATTERN" | "INTERFACE" | "GROUP") => false,
                _ => true,
            };
            if !allowed {
                return Err(ShimError::value(
                    "color tag is not available in this node tree type",
                ));
            }
            return Ok(false);
        }
        ("Scene", "use_preview_range") => {
            let enabled = boolean()?;
            let flags = flag(record.int("r.flag"), PREVIEW, enabled);
            let init = enabled && record.int("r.psfra") == 0 && record.int("r.pefra") == 0;
            let (start, end) = (record.int("r.sfra"), record.int("r.efra"));
            engine.edit(|edit| {
                if init {
                    edit.int(key, "r.psfra", start)?;
                    edit.int(key, "r.pefra", end)?;
                }
                edit.int(key, "r.flag", flags)
            })?;
        }
        ("Scene", "frame_preview_start" | "frame_preview_end") => {
            let frame = integer()?.clamp(-1_048_574, 1_048_574);
            let preview = record.int("r.flag") & PREVIEW != 0;
            let (start, end) = if path == "frame_preview_start" {
                (
                    frame,
                    record
                        .int(if preview { "r.pefra" } else { "r.efra" })
                        .max(frame),
                )
            } else {
                (
                    record
                        .int(if preview { "r.psfra" } else { "r.sfra" })
                        .min(frame),
                    frame,
                )
            };
            engine.edit(|edit| {
                edit.int(key, "r.psfra", start)?;
                edit.int(key, "r.pefra", end)
            })?;
        }
        ("Scene", "use_audio") => {
            let flags = flag(record.int("audio.flag"), AUDIO_MUTE, !boolean()?);
            engine.edit(|edit| edit.int(key, "audio.flag", flags))?;
        }
        ("Scene", "sync_mode") => {
            let (audio, drop) = match value.as_str() {
                Some("AUDIO_SYNC") => (true, record.int("flag") & FRAME_DROP != 0),
                Some("FRAME_DROP") => (false, true),
                Some("NONE") => (false, false),
                _ => return Err(ShimError::value("expected NONE, FRAME_DROP or AUDIO_SYNC")),
            };
            let audio = flag(record.int("audio.flag"), AUDIO_SYNC, audio);
            let flags = flag(record.int("flag"), FRAME_DROP, drop);
            engine.edit(|edit| {
                edit.int(key, "audio.flag", audio)?;
                edit.int(key, "flag", flags)
            })?;
        }
        ("Scene", "render.views_format") => {
            let format = match value.as_str() {
                Some("STEREO_3D") => 0,
                Some("MULTIVIEW") => 1,
                _ => return Err(ShimError::value("expected STEREO_3D or MULTIVIEW")),
            };
            let clamp =
                format == 0 && record.int("r.views_format") == 1 && record.int("r.actview") > 1;
            engine.edit(|edit| {
                if clamp {
                    edit.int(key, "r.actview", 1)?;
                }
                edit.int(key, "r.views_format", format)
            })?;
            engine.warn_stored_rna(h, path)?;
        }
        ("Scene", "render.views.active_index") => {
            let last = record.list("r.views").count().saturating_sub(1) as i64;
            let index = integer()?.clamp(0, last);
            engine.edit(|edit| edit.int(key, "r.actview", index))?;
        }
        ("SceneRenderView", "name") => {
            let name = value
                .as_str()
                .filter(|name| !name.contains('\0'))
                .ok_or_else(|| ShimError::value("expected a render view name"))?;
            let name = if name.is_empty() { "RenderView" } else { name };
            let name = &name[..name.floor_char_boundary(name.len().min(63))];
            let scene = engine.value(engine.handle(Key::id(h.owner()))?)?;
            let names = scene
                .list("r.views")
                .filter(|item| item.old() != h.old())
                .map(|item| item.string("name"))
                .collect();
            let name = super::super::ids::view_layers::unique_name(&names, name).into_owned();
            engine.edit(|edit| edit.string(key, "name", &name))?;
        }
        ("ParticleSettings", "active_instanceweight_index")
        | ("ParticleSystem", "active_particle_target_index") => {
            let field = if path == "active_instanceweight_index" {
                "dupliweights"
            } else {
                "targets"
            };
            let index =
                integer()?.clamp(0, record.list(field).count().saturating_sub(1) as i64) as usize;
            let flags = record
                .list(field)
                .enumerate()
                .map(|(slot, item)| {
                    (
                        Key::data(h.owner(), item.old()),
                        flag(item.int("flag"), 1, slot == index),
                    )
                })
                .collect::<Vec<_>>();
            engine.edit(|edit| {
                for (key, flags) in flags {
                    edit.int(key, "flag", flags)?;
                }
                Ok(())
            })?;
        }
        ("Material", "blend_method") if record.field("surface_render_method").is_some() => {
            let method = match value.as_str() {
                Some("OPAQUE" | "CLIP" | "HASHED") => 0,
                Some("BLEND") => 1,
                _ => return Err(ShimError::value("unknown material blend method")),
            };
            engine.edit(|edit| edit.int(key, "surface_render_method", method))?;
        }
        ("Material", "use_transparent_shadow") => {
            let enable = boolean()?;
            let flags = flag(record.int("blend_flag"), 1 << 6, enable);
            engine.edit(|edit| {
                edit.int(key, "blend_flag", flags)?;
                edit.int(key, "blend_shadow", if enable { 3 } else { 1 })
            })?;
            engine.warn_stored_rna(h, path)?;
        }
        ("ExplodeModifierData", "vertex_group") => {
            let name = value
                .as_str()
                .ok_or_else(|| ShimError::value("expected a group name"))?;
            let owner = engine.handle(Key::id(h.owner()))?;
            let index = engine
                .collection_items(owner, "vertex_groups")?
                .iter()
                .position(|&group| {
                    engine
                        .value(group)
                        .is_ok_and(|group| group.string("name") == name)
                })
                .map_or(0, |index| index as i64 + 1);
            engine.edit(|edit| edit.int(key, "vgroup", index))?;
            engine.warn_stored_rna(owner, "Explode.vertex_group")?;
        }
        ("GreasePencilTimeModifierData", "frame_start" | "frame_end") => {
            let frame = integer()?.clamp(-1048574, 1048574);
            let (start, end) = (record.int("sfra"), record.int("efra"));
            engine.edit(|edit| {
                if path == "frame_start" {
                    edit.int(key, "sfra", frame)?;
                    if frame >= end {
                        edit.int(key, "efra", frame)?;
                    }
                } else {
                    edit.int(key, "efra", frame)?;
                    if start >= frame {
                        edit.int(key, "sfra", frame.max(0))?;
                    }
                }
                Ok(())
            })?;
            engine.warn_stored_rna(engine.handle(Key::id(h.owner()))?, path)?;
        }
        ("GreasePencilOpacityModifierData", "color_factor") => {
            let max = if record.int("flag") & 2 != 0 { 1. } else { 2. };
            let factor = value
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| ShimError::value("expected a finite color factor"))?
                .clamp(0., max) as f32;
            engine.edit(|edit| edit.floats(key, "color_factor", &[factor]))?;
            engine.warn_stored_rna(engine.handle(Key::id(h.owner()))?, path)?;
        }
        ("GreasePencilBuildModifierData", "time_mode") => {
            let mode = match value.as_str() {
                Some("FRAMES") => 0,
                Some("PERCENTAGE") => 1,
                Some("DRAWSPEED") if record.int("mode") != 1 => 2,
                _ => return Err(ShimError::value("invalid Grease Pencil Build timing mode")),
            };
            engine.edit(|edit| edit.int(key, "time_mode", mode))?;
            engine.warn_stored_rna(engine.handle(Key::id(h.owner()))?, path)?;
        }
        (ty, "is_active") if ty.ends_with("ModifierData") => {
            if boolean()? {
                let owner = engine.handle(Key::id(h.owner()))?;
                engine.set_active_modifier(owner, Some(h))?;
            }
        }
        (ty, "use_pin_to_last") if ty.ends_with("ModifierData") => {
            engine.set_modifier_pin_last(h, boolean()?)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

impl NativeEngine {
    pub fn add_render_view(&mut self, scene: Handle, name: &str) -> Result<Handle> {
        self.create_render_view(scene, name, false)
    }

    pub fn add_active_render_view(&mut self, scene: Handle) -> Result<Handle> {
        self.create_render_view(scene, "RenderView", true)
    }

    fn create_render_view(&mut self, scene: Handle, name: &str, make_active: bool) -> Result<Handle> {
        self.writable(scene)?;
        if name.contains('\0') || self.value(scene)?.ty() != "Scene" {
            return Err(ShimError::value("expected a scene and render view name"));
        }
        let name = if name.is_empty() { "RenderView" } else { name };
        let name = &name[..name.floor_char_boundary(name.len().min(63))];
        let new = self.edit(|edit| {
            let record = edit.value(scene.key)?;
            let names: std::collections::HashSet<_> = record
                .list("r.views")
                .map(|view| view.string("name"))
                .collect();
            let index = names.len() as i64;
            let name = super::super::ids::view_layers::unique_name(&names, name).into_owned();
            let new = edit.add(scene.owner(), "SceneRenderView", 1)?;
            edit.string(new, "name", &name)?;
            edit.push(scene.key, "r.views", new)?;
            if make_active {
                edit.int(scene.key, "r.actview", index)?;
            }
            Ok(new)
        })?;
        self.handle(new)
    }

    pub fn active_removable_render_view(&self, scene: Handle) -> Result<Option<Handle>> {
        let record = self.value(scene)?;
        let index = record.int("r.actview");
        if index < 2 {
            return Ok(None);
        }
        record.list("r.views").nth(index as usize)
            .map(|v| self.handle(Key::data(scene.owner(), v.old())))
            .transpose()
    }

    pub fn remove_render_view(&mut self, scene: Handle, view: Handle) -> Result<()> {
        self.writable(scene)?;
        let record = self.value(scene)?;
        if record.ty() != "Scene"
            || view.owner() != scene.owner()
            || !record.list("r.views").any(|item| item.old() == view.old())
            || record.list("r.views").nth(1).is_none()
        {
            return Err(ShimError::value("cannot remove this render view"));
        }
        self.edit(|edit| {
            edit.unlink(scene.key, "r.views", view.key)?;
            edit.delete(view.key)?;
            edit.int(scene.key, "r.actview", 0)
        })
    }
}
