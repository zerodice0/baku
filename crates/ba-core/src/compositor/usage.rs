//! Which group inputs a node tree actually uses for given input values, as Blender's socket usage
//! inference decides: a switch makes the branch it does not select unused, and an input that only a
//! menu choice could make used is hidden rather than grayed out.

use ba_blend::Value;
use std::collections::{HashMap, HashSet};

const LINK_MUTED: i64 = 1 << 4;
const NODE_ACTIVE_OUTPUT: i64 = 1 << 6;
const NODE_MUTED: i64 = 1 << 9;
const SOCKET_UNAVAILABLE: i64 = 1 << 3;
const SOCK_FLOAT: i64 = 0;
const SOCK_VECTOR: i64 = 1;
const SOCK_RGBA: i64 = 2;
const SOCK_BOOLEAN: i64 = 4;
const SOCK_INT: i64 = 6;
const SOCK_MENU: i64 = 15;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Known {
    Unknown,
    Float(f32),
    Int(i64),
    Bool(bool),
    Vector([f32; 3]),
}

impl Known {
    fn convert(self, socket: i64) -> Self {
        let float = match self {
            Self::Unknown => return self,
            Self::Float(v) => v,
            Self::Int(v) => v as f32,
            Self::Bool(v) => f32::from(u8::from(v)),
            Self::Vector(v) => (v[0] + v[1] + v[2]) / 3.,
        };
        match socket {
            SOCK_FLOAT => Self::Float(float),
            SOCK_VECTOR => match self { Self::Vector(_) => self, _ => Self::Vector([float; 3]) },
            SOCK_BOOLEAN => Self::Bool(match self { Self::Vector(v) => v != [0.; 3], _ => float > 0. }),
            SOCK_INT | SOCK_MENU => match self { Self::Int(_) => self, _ => Self::Int(float as i64) },
            _ => Self::Unknown,
        }
    }

    fn default_of(socket: Value<'_>) -> Self {
        let Some(value) = socket.follow("default_value") else { return Self::Unknown; };
        match socket.int("type") {
            SOCK_FLOAT => Self::Float(value.float("value")),
            SOCK_VECTOR => Self::Vector(value.floats::<3>("value")),
            SOCK_BOOLEAN => Self::Bool(value.int("value") != 0),
            SOCK_INT | SOCK_MENU => Self::Int(value.int("value")),
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InputUsage {
    pub used: bool,
    pub visible: bool,
}

/// Usage of every input of `tree`'s interface by identifier. `value` gives the value each input
/// has, or `Known::Unknown` where it is not known.
pub fn group_input_usage<'a>(tree: Value<'a>, value: &dyn Fn(&str) -> Known) -> HashMap<String, InputUsage> {
    let sockets: Vec<(Value<'a>, &str)> = tree.list("nodes").filter(|n| n.string("idname") == "NodeGroupInput")
        .flat_map(|n| n.list("outputs"))
        .filter(|s| s.string("idname") != "NodeSocketVirtual")
        .map(|s| (s, s.string("identifier")))
        .collect();
    let mut usage = HashMap::<String, InputUsage>::new();
    let all = |_: i64, identifier: &str| value(identifier);
    let mut known = Inference::new(tree, &all);
    for &(socket, identifier) in &sockets {
        let used = known.output_used(0, socket.old());
        usage.entry(identifier.to_owned()).and_modify(|u| u.used |= used).or_insert(InputUsage { used, visible: true });
    }
    if !sockets.iter().any(|(s, _)| s.int("type") == SOCK_MENU) {
        return usage;
    }
    let controllers = |socket: i64, identifier: &str| if socket == SOCK_MENU { value(identifier) } else { Known::Unknown };
    let mut controlled = Inference::new(tree, &controllers);
    let nothing = |_: i64, _: &str| Known::Unknown;
    let mut unknown = Inference::new(tree, &nothing);
    let mut visible = HashSet::new();
    for &(socket, identifier) in &sockets {
        if usage[identifier].used || controlled.output_used(0, socket.old()) || !unknown.output_used(0, socket.old()) {
            visible.insert(identifier);
        }
    }
    for (identifier, row) in &mut usage {
        row.visible = visible.contains(identifier.as_str());
    }
    usage
}

struct Context<'a> {
    parent: Option<(usize, Value<'a>)>,
    nodes: HashMap<u64, Value<'a>>,
    incoming: HashMap<u64, Value<'a>>,
    outgoing: HashMap<u64, Vec<(u64, u64)>>,
}

struct Inference<'a, 'f> {
    contexts: Vec<Context<'a>>,
    children: HashMap<(usize, u64), Option<usize>>,
    used: HashMap<(usize, u64), bool>,
    visiting: HashSet<(usize, u64)>,
    evaluating: HashSet<(usize, u64)>,
    group_value: &'f dyn Fn(i64, &str) -> Known,
}

impl<'a, 'f> Inference<'a, 'f> {
    fn new(tree: Value<'a>, group_value: &'f dyn Fn(i64, &str) -> Known) -> Self {
        let mut this = Self {
            contexts: Vec::new(), children: HashMap::new(), used: HashMap::new(),
            visiting: HashSet::new(), evaluating: HashSet::new(), group_value,
        };
        this.push(tree, None);
        this
    }

    fn push(&mut self, tree: Value<'a>, parent: Option<(usize, Value<'a>)>) -> usize {
        let mut context = Context {
            parent,
            nodes: tree.list("nodes").map(|n| (n.old(), n)).collect(),
            incoming: HashMap::new(),
            outgoing: HashMap::new(),
        };
        for link in tree.list("links").filter(|l| l.int("flag") & LINK_MUTED == 0) {
            context.incoming.insert(link.ptr("tosock"), link);
            context.outgoing.entry(link.ptr("fromsock")).or_default().push((link.ptr("tosock"), link.ptr("tonode")));
        }
        self.contexts.push(context);
        self.contexts.len() - 1
    }

    fn child(&mut self, context: usize, node: Value<'a>) -> Option<usize> {
        if let Some(&child) = self.children.get(&(context, node.old())) { return child; }
        // A group that contains itself has no usable inputs.
        let tree = node.follow("id").filter(|t| t.ty() == "bNodeTree");
        let recursive = tree.is_some_and(|tree| {
            let mut at = self.contexts[context].parent;
            while let Some((index, outer)) = at {
                if outer.follow("id").is_some_and(|t| t.old() == tree.old()) { return true; }
                at = self.contexts[index].parent;
            }
            false
        });
        let child = tree.filter(|_| !recursive).map(|tree| self.push(tree, Some((context, node))));
        self.children.insert((context, node.old()), child);
        child
    }

    fn output_used(&mut self, context: usize, socket: u64) -> bool {
        let Some(links) = self.contexts[context].outgoing.get(&socket).cloned() else { return false; };
        links.into_iter().any(|(to, node)| {
            let Some(node) = self.contexts[context].nodes.get(&node).copied() else { return false; };
            node.list("inputs").find(|s| s.old() == to && s.int("flag") & SOCKET_UNAVAILABLE == 0)
                .is_some_and(|socket| self.input_used(context, node, socket))
        })
    }

    fn any_output_used(&mut self, context: usize, node: Value<'a>) -> bool {
        node.list("outputs").any(|s| self.output_used(context, s.old()))
    }

    fn input_used(&mut self, context: usize, node: Value<'a>, socket: Value<'a>) -> bool {
        let key = (context, socket.old());
        if let Some(&used) = self.used.get(&key) { return used; }
        // A link cycle makes nothing used.
        if !self.visiting.insert(key) { return false; }
        let used = self.input_used_uncached(context, node, socket);
        self.visiting.remove(&key);
        self.used.insert(key, used);
        used
    }

    fn input_used_uncached(&mut self, context: usize, node: Value<'a>, socket: Value<'a>) -> bool {
        if node.int("flag") & NODE_MUTED != 0 {
            let outputs: Vec<u64> = node.list("internal_links").filter(|l| l.ptr("fromsock") == socket.old())
                .map(|l| l.ptr("tosock")).collect();
            return outputs.into_iter().any(|s| self.output_used(context, s));
        }
        match node.string("idname") {
            "CompositorNodeGroup" | "GeometryNodeGroup" | "NodeGroup" => {
                let Some(child) = self.child(context, node) else { return false; };
                let identifier = socket.string("identifier");
                let inner: Vec<u64> = self.contexts[child].nodes.values().filter(|n| n.string("idname") == "NodeGroupInput")
                    .flat_map(|n| n.list("outputs")).filter(|s| s.string("identifier") == identifier)
                    .map(|s| s.old()).collect();
                inner.into_iter().any(|s| self.output_used(child, s))
            }
            "NodeGroupOutput" => {
                let Some((parent, group)) = self.contexts[context].parent else { return true; };
                let identifier = socket.string("identifier");
                group.list("outputs").find(|s| s.string("identifier") == identifier)
                    .is_some_and(|s| self.output_used(parent, s.old()))
            }
            "CompositorNodeOutputFile" => true,
            "CompositorNodeSwitch" | "GeometryNodeSwitch" => self.switch_used(context, node, socket, |index, _, condition| {
                match condition.convert(SOCK_BOOLEAN) {
                    Known::Bool(on) => index == if on { 2 } else { 1 },
                    _ => true,
                }
            }),
            "GeometryNodeIndexSwitch" => self.switch_used(context, node, socket, |index, _, condition| {
                match condition {
                    Known::Int(selected) => index as i64 == selected + 1,
                    _ => true,
                }
            }),
            "GeometryNodeMenuSwitch" if node.list("inputs").next().is_some_and(|s| s.old() != socket.old()) => {
                self.switch_used(context, node, socket, |index, _, condition| {
                    let Known::Int(selected) = condition else { return true; };
                    index.checked_sub(1).and_then(|at| node.follow("storage")?.array("enum_definition.items_array").nth(at))
                        .is_none_or(|item| item.int("identifier") == selected)
                })
            }
            "ShaderNodeMix" => self.switch_used(context, node, socket, |_, name, factor| {
                let Some(storage) = node.follow("storage") else { return true; };
                let data = storage.int("data_type");
                if data == SOCK_RGBA && storage.int("blend_type") != 0 { return true; }
                let clamp = storage.int("clamp_factor") != 0;
                let factor = match factor {
                    Known::Vector(v) if data == SOCK_VECTOR && storage.int("factor_mode") == 1 => v,
                    Known::Float(v) => [v; 3],
                    _ => return true,
                };
                let only_a = factor.iter().all(|&v| if clamp { v <= 0. } else { v == 0. });
                let only_b = factor.iter().all(|&v| if clamp { v >= 1. } else { v == 1. });
                !(only_a && name == "B" || only_b && name == "A")
            }),
            _ => self.any_output_used(context, node),
        }
    }

    /// The first available input selects which of the others reach the first available output.
    fn switch_used(&mut self, context: usize, node: Value<'a>, socket: Value<'a>,
        selected: impl Fn(usize, &str, Known) -> bool) -> bool
    {
        if socket.string("idname") == "NodeSocketVirtual" { return false; }
        let available = |s: &Value<'a>| s.int("flag") & SOCKET_UNAVAILABLE == 0;
        let Some(output) = node.list("outputs").find(available) else { return false; };
        if !self.output_used(context, output.old()) { return false; }
        let Some(condition) = node.list("inputs").find(available) else { return true; };
        if condition.old() == socket.old() { return true; }
        let value = self.input_value(context, condition);
        let index = node.list("inputs").position(|s| s.old() == socket.old()).unwrap_or_default();
        value == Known::Unknown || selected(index, socket.string("name"), value)
    }

    fn input_value(&mut self, context: usize, socket: Value<'a>) -> Known {
        let Some(link) = self.contexts[context].incoming.get(&socket.old()).copied() else { return Known::default_of(socket); };
        let Some(node) = self.contexts[context].nodes.get(&link.ptr("fromnode")).copied() else { return Known::Unknown; };
        let from = link.ptr("fromsock");
        let Some(output) = node.list("outputs").find(|s| s.old() == from) else { return Known::Unknown; };
        let key = (context, from);
        if !self.evaluating.insert(key) { return Known::Unknown; }
        let value = self.output_value(context, node, output);
        self.evaluating.remove(&key);
        value.convert(socket.int("type"))
    }

    fn output_value(&mut self, context: usize, node: Value<'a>, output: Value<'a>) -> Known {
        if node.int("flag") & NODE_MUTED != 0 {
            let input = node.list("internal_links").find(|l| l.ptr("tosock") == output.old())
                .and_then(|l| node.list("inputs").find(|s| s.old() == l.ptr("fromsock")));
            return input.map_or(Known::Unknown, |s| self.input_value(context, s));
        }
        let identifier = output.string("identifier");
        match node.string("idname") {
            "NodeReroute" => node.list("inputs").next().map_or(Known::Unknown, |s| self.input_value(context, s)),
            "NodeGroupInput" => match self.contexts[context].parent {
                None => (self.group_value)(output.int("type"), identifier),
                Some((parent, group)) => group.list("inputs").find(|s| s.string("identifier") == identifier)
                    .map_or(Known::Unknown, |s| self.input_value(parent, s)),
            },
            "CompositorNodeGroup" | "GeometryNodeGroup" | "NodeGroup" => {
                let Some(child) = self.child(context, node) else { return Known::Unknown; };
                let outputs: Vec<Value<'a>> = self.contexts[child].nodes.values().copied()
                    .filter(|n| n.string("idname") == "NodeGroupOutput").collect();
                let active = outputs.iter().find(|n| n.int("flag") & NODE_ACTIVE_OUTPUT != 0).or(outputs.first()).copied();
                active.and_then(|n| n.list("inputs").find(|s| s.string("identifier") == identifier))
                    .map_or(Known::Unknown, |s| self.input_value(child, s))
            }
            "CompositorNodeValue" | "ShaderNodeValue" => Known::default_of(output),
            "FunctionNodeInputBool" => node.follow("storage").map_or(Known::Unknown, |s| Known::Bool(s.int("boolean") != 0)),
            "FunctionNodeInputInt" => node.follow("storage").map_or(Known::Unknown, |s| Known::Int(s.int("integer"))),
            _ => Known::Unknown,
        }
    }
}
