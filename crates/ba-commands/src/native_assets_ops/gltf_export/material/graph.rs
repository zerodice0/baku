//! `blender/exp/material/search_node_tree.py`: walking a material's node trees.

use ba_core::dom::{Handle, NativeEngine};
use ba_protocol::CommandError;
use std::collections::{HashMap, HashSet};

pub(super) const VECTOR: i64 = 1;
pub(super) const RGBA: i64 = 2;
pub(super) const SHADER: i64 = 3;

const NODE_DO_OUTPUT: i64 = 1 << 6;
const NODE_MUTED: i64 = 1 << 9;
const LINK_MUTED: i64 = 1 << 4;

pub(super) struct GSocket {
    pub name: String,
    pub identifier: String,
    pub kind: i64,
    pub value: Option<Constant>,
}

/// The enum and string properties the exporter reads from nodes.
const PROPERTIES: [&str; 11] = [
    "operation",
    "blend_type",
    "data_type",
    "uv_map",
    "attribute_type",
    "attribute_name",
    "layer_name",
    "vector_type",
    "interpolation",
    "extension",
    "direction_type",
];

pub(super) struct GNode {
    pub idname: String,
    pub name: String,
    pub muted: bool,
    pub active_output: bool,
    /// The loaded tree of a group node.
    pub group: Option<usize>,
    pub image: Option<Handle>,
    properties: Vec<(&'static str, String)>,
    pub inputs: Vec<GSocket>,
    pub outputs: Vec<GSocket>,
}

pub(super) struct GTree {
    pub handle: Handle,
    pub name: String,
    pub nodes: Vec<GNode>,
    /// (node, input) to (node, output).
    links: HashMap<(usize, usize), (usize, usize)>,
}

/// A group path: the (tree, group node) pairs descended through.
pub(super) type Stack = Vec<(usize, usize)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Sock {
    pub tree: usize,
    pub node: usize,
    pub index: usize,
    pub output: bool,
    pub stack: Stack,
}

#[derive(Clone)]
pub(super) struct Nav {
    pub tree: usize,
    pub node: usize,
    pub input: Option<usize>,
    pub output: Option<usize>,
    pub stack: Stack,
    pub moved: bool,
}

/// An animatable value of a node tree.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PathRef {
    pub tree: Handle,
    pub path: String,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Constant {
    Color([f64; 3]),
    Scalar(f64),
}

impl Constant {
    pub(super) fn color(self) -> [f64; 3] {
        match self {
            Self::Color(c) => c,
            Self::Scalar(v) => [v; 3],
        }
    }
    pub(super) fn scalar(self) -> f64 {
        match self {
            Self::Color(c) => c[0],
            Self::Scalar(v) => v,
        }
    }
}

/// A link crossed on the way to an image: the node it leaves and by which output.
#[derive(Clone)]
pub(super) struct Step {
    pub idname: String,
    pub identifier: String,
    pub kind: i64,
}

#[derive(Clone)]
pub(super) struct Found {
    pub tree: usize,
    pub node: usize,
    pub stack: Stack,
    pub path: Vec<Step>,
}

#[derive(Default)]
pub(super) struct Graph {
    pub trees: Vec<GTree>,
    index: HashMap<u64, usize>,
}

fn default_value(engine: &NativeEngine, socket: Handle) -> Option<Constant> {
    match engine.get_json(socket, "default_value").ok()? {
        serde_json::Value::Array(list) => {
            let mut out = [0.0; 3];
            for (slot, item) in out.iter_mut().zip(&list) {
                *slot = item.as_f64()?;
            }
            Some(Constant::Color(out))
        }
        serde_json::Value::Bool(b) => Some(Constant::Scalar(f64::from(u8::from(b)))),
        other => other.as_f64().map(Constant::Scalar),
    }
}

impl Graph {
    /// Read a tree and the trees of its groups.
    pub(super) fn load(
        &mut self,
        engine: &NativeEngine,
        tree: Handle,
    ) -> Result<usize, CommandError> {
        if let Some(&found) = self.index.get(&tree.old()) {
            return Ok(found);
        }
        let at = self.trees.len();
        self.index.insert(tree.old(), at);
        let name = engine.value(tree)?.id_name().to_owned();
        self.trees.push(GTree {
            handle: tree,
            name,
            nodes: Vec::new(),
            links: HashMap::new(),
        });
        let mut nodes = Vec::new();
        let mut by_node = HashMap::new();
        let mut by_socket = HashMap::new();
        for handle in engine.nodes(tree)? {
            let value = engine.value(handle)?;
            let idname = value.string("idname").to_owned();
            let name = value.string("name").to_owned();
            let flag = value.int("flag");
            let group = if idname == "ShaderNodeGroup" {
                match engine.ptr(handle, "node_tree").ok().flatten() {
                    Some(group) => Some(self.load(engine, group)?),
                    None => None,
                }
            } else {
                None
            };
            let image = if idname == "ShaderNodeTexImage" {
                engine.ptr(handle, "image").ok().flatten()
            } else {
                None
            };
            let properties = PROPERTIES
                .into_iter()
                .filter_map(|key| {
                    let value = engine.get_json(handle, key).ok()?;
                    Some((key, value.as_str()?.to_owned()))
                })
                .collect();
            let mut sockets = [Vec::new(), Vec::new()];
            for (list, handles) in sockets
                .iter_mut()
                .zip([engine.inputs(handle)?, engine.outputs(handle)?])
            {
                for socket in handles {
                    let value = engine.value(socket)?;
                    by_socket.insert(socket.old(), list.len());
                    list.push(GSocket {
                        name: value.string("name").to_owned(),
                        identifier: value.string("identifier").to_owned(),
                        kind: value.int("type"),
                        value: default_value(engine, socket),
                    });
                }
            }
            let [inputs, outputs] = sockets;
            by_node.insert(handle.old(), nodes.len());
            nodes.push(GNode {
                idname,
                name,
                muted: flag & NODE_MUTED != 0,
                active_output: flag & NODE_DO_OUTPUT != 0,
                group,
                image,
                properties,
                inputs,
                outputs,
            });
        }
        let mut links = HashMap::new();
        for link in engine.links(tree)? {
            let value = engine.value(link)?;
            if value.int("flag") & LINK_MUTED != 0 {
                continue;
            }
            let found = (
                by_node.get(&value.ptr("fromnode")),
                by_socket.get(&value.ptr("fromsock")),
                by_node.get(&value.ptr("tonode")),
                by_socket.get(&value.ptr("tosock")),
            );
            if let (Some(&from), Some(&output), Some(&to), Some(&input)) = found {
                links.entry((to, input)).or_insert((from, output));
            }
        }
        self.trees[at].nodes = nodes;
        self.trees[at].links = links;
        Ok(at)
    }

    pub(super) fn node(&self, tree: usize, node: usize) -> &GNode {
        &self.trees[tree].nodes[node]
    }

    pub(super) fn socket(&self, s: &Sock) -> &GSocket {
        let node = self.node(s.tree, s.node);
        if s.output {
            &node.outputs[s.index]
        } else {
            &node.inputs[s.index]
        }
    }

    pub(super) fn link(&self, tree: usize, node: usize, input: usize) -> Option<(usize, usize)> {
        self.trees[tree].links.get(&(node, input)).copied()
    }

    pub(super) fn is_linked(&self, s: &Sock) -> bool {
        !s.output && self.link(s.tree, s.node, s.index).is_some()
    }

    /// The first (node, input) an output feeds, through reroutes.
    pub(super) fn consumer(&self, tree: usize, node: usize, output: usize) -> Option<(usize, usize)> {
        let mut from = (node, output);
        for _ in 0..self.trees[tree].nodes.len() {
            let to = self.trees[tree]
                .links
                .iter()
                .filter(|&(_, &source)| source == from)
                .map(|(&to, _)| to)
                .min()?;
            if self.node(tree, to.0).idname != "NodeReroute" {
                return Some(to);
            }
            from = (to.0, 0);
        }
        None
    }

    pub(super) fn input_named(&self, tree: usize, node: usize, name: &str) -> Option<usize> {
        self.node(tree, node).inputs.iter().position(|s| s.name == name)
    }

    pub(super) fn input_id(&self, tree: usize, node: usize, identifier: &str) -> Option<usize> {
        self.node(tree, node)
            .inputs
            .iter()
            .position(|s| s.identifier == identifier)
    }

    pub(super) fn string(&self, tree: usize, node: usize, key: &str) -> &str {
        self.node(tree, node)
            .properties
            .iter()
            .find(|(k, _)| *k == key)
            .map_or("", |(_, v)| v.as_str())
    }

    /// A socket's stored value.
    pub(super) fn value(&self, socket: &GSocket) -> Option<Constant> {
        socket.value
    }

    pub(super) fn path(&self, tree: usize, node: usize, output: bool, index: usize) -> PathRef {
        let name = self.node(tree, node).name.replace('\\', "\\\\").replace('"', "\\\"");
        let list = if output { "outputs" } else { "inputs" };
        PathRef {
            tree: self.trees[tree].handle,
            path: format!("nodes[\"{name}\"].{list}[{index}].default_value"),
        }
    }

    pub(super) fn path_of(&self, s: &Sock) -> PathRef {
        self.path(s.tree, s.node, s.output, s.index)
    }

    pub(super) fn nav(&self, s: &Sock) -> Nav {
        Nav {
            tree: s.tree,
            node: s.node,
            input: (!s.output).then_some(s.index),
            output: s.output.then_some(s.index),
            stack: s.stack.clone(),
            moved: false,
        }
    }

    pub(super) fn move_back(&self, nav: &mut Nav, input: Option<usize>, reset: bool) {
        self.walk_back(nav, input, reset, 0);
    }

    fn walk_back(&self, nav: &mut Nav, input: Option<usize>, reset: bool, depth: usize) {
        if reset {
            nav.moved = false;
        }
        if input.is_some() {
            nav.input = input;
        }
        let Some(at) = nav.input else { return };
        let Some((from, output)) = self.link(nav.tree, nav.node, at) else {
            return;
        };
        // A cycle of links ends the walk.
        if depth > 4096 {
            return;
        }
        nav.node = from;
        nav.output = Some(output);
        nav.input = None;
        nav.moved = true;
        let node = self.node(nav.tree, from);
        if node.muted {
            let kind = node.outputs[output].kind;
            let through = (0..node.inputs.len())
                .find(|&i| node.inputs[i].kind == kind && self.link(nav.tree, from, i).is_some());
            match through {
                Some(i) => self.walk_back(nav, Some(i), true, depth + 1),
                None => nav.moved = false,
            }
            return;
        }
        match node.idname.as_str() {
            "NodeReroute" => self.walk_back(nav, Some(0), true, depth + 1),
            "ShaderNodeGroup" => {
                if let Some(group) = node.group {
                    let identifier = &node.outputs[output].identifier;
                    if let Some(end) = self.group_end(group, "NodeGroupOutput") {
                        nav.stack.push((nav.tree, from));
                        nav.tree = group;
                        nav.node = end;
                        nav.input = self.input_id(group, end, identifier);
                        nav.output = None;
                        self.walk_back(nav, None, true, depth + 1);
                    }
                }
            }
            "NodeGroupInput" => {
                let identifier = node.outputs[output].identifier.clone();
                if let Some((tree, group)) = nav.stack.pop() {
                    nav.tree = tree;
                    nav.node = group;
                    nav.input = self.input_id(tree, group, &identifier);
                    nav.output = None;
                    self.walk_back(nav, None, false, depth + 1);
                }
            }
            _ => {}
        }
    }

    pub(super) fn group_end(&self, tree: usize, idname: &str) -> Option<usize> {
        let nodes = &self.trees[tree].nodes;
        nodes
            .iter()
            .position(|n| n.idname == idname && n.active_output)
            .or_else(|| nodes.iter().position(|n| n.idname == idname))
    }

    pub(super) fn peek_back(&self, nav: &Nav, input: Option<usize>) -> Nav {
        let mut next = nav.clone();
        if input.is_some() {
            next.input = input;
        }
        self.move_back(&mut next, None, true);
        next
    }

    pub(super) fn previous(&self, s: &Sock) -> Option<Nav> {
        let nav = self.peek_back(&self.nav(s), None);
        nav.moved.then_some(nav)
    }

    pub(super) fn previous_socket(&self, s: &Sock) -> Option<Sock> {
        let nav = self.previous(s)?;
        Some(Sock {
            tree: nav.tree,
            node: nav.node,
            index: nav.output?,
            output: true,
            stack: nav.stack,
        })
    }

    pub(super) fn input_of(&self, nav: &Nav, index: usize) -> Sock {
        Sock {
            tree: nav.tree,
            node: nav.node,
            index,
            output: false,
            stack: nav.stack.clone(),
        }
    }

    pub(super) fn named_input(&self, nav: &Nav, name: &str) -> Option<Sock> {
        let index = self.input_named(nav.tree, nav.node, name)?;
        Some(self.input_of(nav, index))
    }

    /// The type of the node a navigation stands on.
    pub(super) fn idname(&self, nav: &Nav) -> &str {
        &self.node(nav.tree, nav.node).idname
    }

    /// `NodeNav.get_constant`: the value feeding an input, when it is a constant.
    pub(super) fn constant(&self, nav: &Nav, input: Option<usize>) -> Option<(Constant, PathRef)> {
        let at = input.or(nav.input)?;
        let socket = self.node(nav.tree, nav.node).inputs.get(at)?;
        if self.link(nav.tree, nav.node, at).is_none() {
            return match socket.kind {
                SHADER => Some((Constant::Color([0.0; 3]), self.path(nav.tree, nav.node, false, at))),
                VECTOR => None,
                _ => Some((self.value(socket)?, self.path(nav.tree, nav.node, false, at))),
            };
        }
        let kind = socket.kind;
        let mut from = self.peek_back(nav, Some(at));
        loop {
            if !from.moved {
                return None;
            }
            let output = from.output?;
            let node = self.node(from.tree, from.node);
            match (kind, node.idname.as_str()) {
                (RGBA | SHADER, "ShaderNodeRGB") => {
                    return Some((
                        self.value(&node.outputs[output])?,
                        self.path(from.tree, from.node, true, output),
                    ));
                }
                (RGBA | SHADER, "ShaderNodeAmbientOcclusion") => {
                    let color = self.input_named(from.tree, from.node, "Color")?;
                    if self.link(from.tree, from.node, color).is_none() {
                        return Some((
                            self.value(&node.inputs[color])?,
                            self.path(from.tree, from.node, false, color),
                        ));
                    }
                    self.move_back(&mut from, Some(color), true);
                }
                (kind, "ShaderNodeValue") if !matches!(kind, RGBA | SHADER | VECTOR) => {
                    return Some((
                        self.value(&node.outputs[output])?,
                        self.path(from.tree, from.node, true, output),
                    ));
                }
                _ => return None,
            }
        }
    }

    fn is_multiply(&self, nav: &Nav) -> bool {
        self.idname(nav) == "ShaderNodeMix"
            && self.string(nav.tree, nav.node, "data_type") == "RGBA"
            && self.string(nav.tree, nav.node, "blend_type") == "MULTIPLY"
    }

    fn is_math(&self, nav: &Nav, operation: &str) -> bool {
        self.idname(nav) == "ShaderNodeMath"
            && self.string(nav.tree, nav.node, "operation") == operation
    }

    /// The two inputs of a multiplication feeding an input.
    fn factors(&self, nav: &Nav, kind_of: i64, strict: bool) -> Option<(Nav, Nav)> {
        let previous = self.peek_back(nav, None);
        if !previous.moved {
            return None;
        }
        let (a, b) = if kind_of == RGBA {
            if !self.is_multiply(&previous) {
                return None;
            }
            if strict {
                let factor = self.input_named(previous.tree, previous.node, "Factor")?;
                if self.constant(&previous, Some(factor))?.0.scalar() != 1.0 {
                    return None;
                }
            }
            (
                self.input_id(previous.tree, previous.node, "A_Color")?,
                self.input_id(previous.tree, previous.node, "B_Color")?,
            )
        } else if kind_of != VECTOR && kind_of != SHADER {
            if !self.is_math(&previous, "MULTIPLY") {
                return None;
            }
            (0, 1)
        } else {
            return None;
        };
        let mut first = previous.clone();
        first.input = Some(a);
        let mut second = previous;
        second.input = Some(b);
        Some((first, second))
    }

    fn kind_at(&self, nav: &Nav) -> Option<i64> {
        let at = nav.input?;
        self.node(nav.tree, nav.node).inputs.get(at).map(|s| s.kind)
    }

    /// `NodeNav.get_factor`: the constant an input's value is scaled by.
    pub(super) fn factor(&self, s: &Sock) -> Option<(Constant, PathRef)> {
        let nav = self.nav(s);
        if let Some(found) = self.constant(&nav, None) {
            return Some(found);
        }
        let (first, second) = self.factors(&nav, self.kind_at(&nav)?, false)?;
        match (self.constant(&first, None), self.constant(&second, None)) {
            (Some(x), None) | (None, Some(x)) => Some(x),
            _ => None,
        }
    }

    pub(super) fn multiply_by_constant(&self, nav: &mut Nav) -> Option<(Constant, PathRef)> {
        let (first, second) = self.factors(nav, self.kind_at(nav)?, true)?;
        if let Some(found) = self.constant(&first, None) {
            *nav = second;
            return Some(found);
        }
        if let Some(found) = self.constant(&second, None) {
            *nav = first;
            return Some(found);
        }
        None
    }

    /// The colour attribute feeding an input; `""` is the active one.
    pub(super) fn color_attribute(&self, nav: &Nav) -> Option<String> {
        let from = self.peek_back(nav, None);
        if !from.moved {
            return None;
        }
        match self.idname(&from) {
            "ShaderNodeVertexColor" => {
                Some(self.string(from.tree, from.node, "layer_name").to_owned())
            }
            "ShaderNodeAttribute"
                if self.string(from.tree, from.node, "attribute_type") == "GEOMETRY" =>
            {
                Some(self.string(from.tree, from.node, "attribute_name").to_owned())
            }
            _ => None,
        }
    }

    pub(super) fn multiply_by_color_attribute(&self, nav: &mut Nav) -> Option<String> {
        let (first, second) = self.factors(nav, self.kind_at(nav)?, true)?;
        if let Some(found) = self.color_attribute(&first) {
            *nav = second;
            return Some(found);
        }
        if let Some(found) = self.color_attribute(&second) {
            *nav = first;
            return Some(found);
        }
        None
    }

    /// Clipping built from math nodes; moves `nav` past it.
    pub(super) fn alpha_clip(&self, nav: &mut Nav) -> Option<(f64, Option<PathRef>)> {
        let mut from = self.peek_back(nav, None);
        if !from.moved {
            return None;
        }
        if self.is_math(&from, "ROUND") {
            from.input = Some(0);
            *nav = from;
            return Some((0.5, None));
        }
        if self.is_math(&from, "SUBTRACT")
            && self
                .constant(&from, Some(0))
                .is_some_and(|c| c.0.scalar() == 1.0)
        {
            let mut inner = self.peek_back(&from, Some(1));
            if inner.moved && self.idname(&inner) == "ShaderNodeMath" {
                let a = self.constant(&inner, Some(0));
                let b = self.constant(&inner, Some(1));
                if self.is_math(&inner, "LESS_THAN")
                    && a.is_none()
                    && let Some((value, path)) = b.clone()
                {
                    inner.input = Some(0);
                    *nav = inner;
                    return Some((value.scalar(), Some(path)));
                }
                if self.is_math(&inner, "GREATER_THAN")
                    && b.is_none()
                    && let Some((value, path)) = a
                {
                    inner.input = Some(1);
                    *nav = inner;
                    return Some((value.scalar(), Some(path)));
                }
            }
        }
        if self.is_math(&from, "GREATER_THAN")
            && let Some((value, path)) = self.constant(&from, Some(1))
        {
            from.input = Some(0);
            *nav = from;
            return Some((value.scalar(), Some(path)));
        }
        if self.is_math(&from, "LESS_THAN")
            && let Some((value, path)) = self.constant(&from, Some(0))
        {
            from.input = Some(1);
            *nav = from;
            return Some((value.scalar(), Some(path)));
        }
        None
    }

    /// The first image texture feeding a socket, with the links crossed.
    pub(super) fn image_node(&self, s: &Sock) -> Option<Found> {
        let found = if self.node(s.tree, s.node).idname == "ShaderNodeTexImage" {
            Some(Found {
                tree: s.tree,
                node: s.node,
                stack: s.stack.clone(),
                path: Vec::new(),
            })
        } else if s.output {
            None
        } else {
            let mut seen = HashSet::new();
            let mut stack = s.stack.clone();
            let mut path = Vec::new();
            self.search(s.tree, s.node, s.index, &mut stack, &mut path, &mut seen)
        }?;
        self.node(found.tree, found.node).image.map(|_| found)
    }

    fn search(
        &self,
        tree: usize,
        node: usize,
        input: usize,
        stack: &mut Stack,
        path: &mut Vec<Step>,
        seen: &mut HashSet<(usize, usize, usize, usize)>,
    ) -> Option<Found> {
        if !seen.insert((tree, node, input, stack.len())) {
            return None;
        }
        let (from, output) = self.link(tree, node, input)?;
        let n = self.node(tree, from);
        path.push(Step {
            idname: n.idname.clone(),
            identifier: n.outputs[output].identifier.clone(),
            kind: n.outputs[output].kind,
        });
        let result = match n.idname.as_str() {
            "ShaderNodeGroup" if !n.muted => n.group.and_then(|group| {
                let end = self.group_end(group, "NodeGroupOutput")?;
                let inner = self.input_id(group, end, &n.outputs[output].identifier)?;
                stack.push((tree, from));
                let found = self.search(group, end, inner, stack, path, seen);
                stack.pop();
                found
            }),
            "NodeGroupInput" => stack.pop().and_then(|(outer, group)| {
                let found = self
                    .input_id(outer, group, &n.outputs[output].identifier)
                    .and_then(|i| self.search(outer, group, i, stack, path, seen));
                stack.push((outer, group));
                found
            }),
            "ShaderNodeTexImage" if !n.muted => Some(Found {
                tree,
                node: from,
                stack: stack.clone(),
                path: path.clone(),
            }),
            _ => (0..n.inputs.len()).find_map(|i| self.search(tree, from, i, stack, path, seen)),
        };
        path.pop();
        result
    }
}
