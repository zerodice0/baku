//! One read of a shader node tree: nodes, their sockets and incoming links.
use ba_core::dom::{Handle, NativeEngine, Result as DomResult};
use serde_json::Value as Json;
use std::collections::{HashMap, HashSet};

/// `NODE_LINK_MUTED`: a link that carries nothing.
const LINK_MUTED: i64 = 1 << 4;

pub(super) struct Socket {
    pub handle: Handle,
    pub name: String,
    pub identifier: String,
}

pub(super) struct Node {
    pub handle: Handle,
    pub name: String,
    /// `idname`, e.g. `ShaderNodeTexImage`.
    pub kind: String,
    pub inputs: Vec<Socket>,
}

impl Node {
    pub fn input(&self, name: &str) -> Option<&Socket> {
        self.inputs
            .iter()
            .find(|s| s.identifier == name)
            .or_else(|| self.inputs.iter().find(|s| s.name == name))
    }
}

pub(super) struct Graph<'a> {
    pub engine: &'a NativeEngine,
    pub nodes: Vec<Node>,
    /// Target socket to source node and source socket identifier.
    links: HashMap<u64, (usize, String)>,
}

impl<'a> Graph<'a> {
    pub fn read(engine: &'a NativeEngine, tree: Handle) -> DomResult<Self> {
        let mut nodes = Vec::new();
        let mut by_address = HashMap::new();
        let mut outputs = HashMap::new();
        for handle in engine.nodes(tree)? {
            let value = engine.value(handle)?;
            let mut inputs = Vec::new();
            for socket in engine.inputs(handle)? {
                let v = engine.value(socket)?;
                inputs.push(Socket {
                    handle: socket,
                    name: v.string("name").to_owned(),
                    identifier: v.string("identifier").to_owned(),
                });
            }
            for socket in engine.outputs(handle)? {
                outputs.insert(socket.old(), engine.value(socket)?.string("identifier").to_owned());
            }
            by_address.insert(handle.old(), nodes.len());
            nodes.push(Node {
                handle,
                name: value.string("name").to_owned(),
                kind: value.string("idname").to_owned(),
                inputs,
            });
        }
        let mut links = HashMap::new();
        for link in engine.links(tree)? {
            let value = engine.value(link)?;
            if value.int("flag") & LINK_MUTED != 0 {
                continue;
            }
            if let (Some(&from), Some(socket)) = (by_address.get(&value.ptr("fromnode")), outputs.get(&value.ptr("fromsock"))) {
                links.insert(value.ptr("tosock"), (from, socket.clone()));
            }
        }
        Ok(Self { engine, nodes, links })
    }

    pub fn first(&self, kinds: &[&str]) -> Option<usize> {
        self.nodes.iter().position(|n| kinds.contains(&n.kind.as_str()))
    }

    pub fn link(&self, socket: &Socket) -> Option<(usize, &str)> {
        self.links.get(&socket.handle.old()).map(|(n, s)| (*n, s.as_str()))
    }

    /// The first link upstream of `socket`, depth first, from a node of `kind`.
    pub fn traverse(&self, socket: &Socket, kind: &str) -> Option<(usize, &str)> {
        let mut seen = HashSet::new();
        self.traverse_from(socket, kind, &mut seen)
    }

    fn traverse_from(&self, socket: &Socket, kind: &str, seen: &mut HashSet<usize>) -> Option<(usize, &str)> {
        let (node, output) = self.link(socket)?;
        if self.nodes[node].kind == kind {
            return Some((node, output));
        }
        if !seen.insert(node) {
            return None;
        }
        self.nodes[node]
            .inputs
            .iter()
            .find_map(|input| self.traverse_from(input, kind, seen))
    }

    pub fn default(&self, socket: &Socket) -> Option<Json> {
        self.engine.get_json(socket.handle, "default_value").ok()
    }

    pub fn float(&self, socket: &Socket) -> f32 {
        self.default(socket).and_then(|v| v.as_f64()).map_or(0., |v| v as f32)
    }

    pub fn vector(&self, socket: &Socket) -> [f32; 3] {
        let mut out = [0.; 3];
        if let Some(Json::Array(items)) = self.default(socket) {
            for (slot, item) in out.iter_mut().zip(&items) {
                *slot = item.as_f64().unwrap_or(0.) as f32;
            }
        }
        out
    }

    /// A node property as its enum identifier or string.
    pub fn text(&self, node: usize, key: &str) -> String {
        self.engine
            .get_json(self.nodes[node].handle, key)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    }
}
