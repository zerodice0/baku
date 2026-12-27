//! Resolve sockets that carry shader topology before sending ordinary shading nodes to a renderer.
use super::{BlenderNode, NodeTree, Socket, SocketValue, mute_priority};
use crate::blend_bridge::eval::nodes_mesh::{math, math_arity};
use ba_blend::{Value as Raw, material::{Link, Mix}};
use std::{collections::{HashMap, HashSet}, rc::Rc};

#[path = "shader_constants.rs"]
mod constants;

pub(crate) const BOOL_OPS: &[&str] = &["and","or","not","nand","nor","xnor","xor","imply","nimply"];
pub(crate) const INT_OPS: &[&str] = &["add","subtract","multiply","divide","multiply_add","power","floored_modulo",
    "absolute","minimum","maximum","gcd","lcm","negate","sign","divide_floor","divide_ceil","divide_round","modulo"];
pub(crate) const ROTATE_TYPES: &[&str] = &["axis","x_axis","y_axis","z_axis","euler_xyz"];

pub(super) struct Inlined {
    pub tree: NodeTree,
    pub original: HashMap<u64, u64>,
}

type FrameId = usize;
type Address = (u64, u64);

#[derive(Clone)]
enum Source<'a> {
    Empty,
    Literal(&'a Socket),
    Computed(Rc<SocketValue>),
    Int(i32),
    Float(f32),
    Node(FrameId, u64, &'a Socket),
    Generated(Address),
    Bundle(FrameId, u64),
    Closure(FrameId, u64),
}

enum Input<'a> {
    Loop { index: i32, values: Rc<[Source<'a>]> },
    Call { caller: FrameId, node: u64 },
}

struct Frame<'a> {
    outer: FrameId,
    end: u64,
    input: Input<'a>,
}

struct Inline<'a> {
    nodes: HashMap<u64, &'a BlenderNode>,
    incoming: HashMap<Address, Vec<&'a Link>>,
    zones: &'a HashMap<u64, u64>,
    storage: &'a dyn Fn(u64) -> Option<Raw<'a>>,
    members: HashMap<u64, HashSet<u64>>,
    frames: Vec<Frame<'a>>,
    memo: HashMap<(FrameId, Address), Source<'a>>,
    resolving: HashSet<(FrameId, Address)>,
    repeated: HashMap<(FrameId, u64), Rc<[Source<'a>]>>,
    calls: HashMap<(FrameId, u64), FrameId>,
    instances: HashMap<(FrameId, u64), u64>,
    queue: Vec<(FrameId, u64, u64)>,
    next: u64,
    out: Inlined,
}

fn special(id: &str) -> bool {
    matches!(id, "NodeCombineBundle" | "NodeSeparateBundle" | "NodeJoinBundle" |
        "NodeClosureInput" | "NodeClosureOutput" | "NodeEvaluateClosure" |
        "GeometryNodeRepeatInput" | "GeometryNodeRepeatOutput" | "GeometryNodeSwitch" |
        "GeometryNodeIndexSwitch" | "GeometryNodeMenuSwitch" | "NodeImplicitConversion" |
        "NodeEnableOutput" | "ShaderNodeFloatCurve") || constants::string_node(id)
}

fn available(socket: &Socket) -> bool {
    socket.flag & (1 << 3) == 0 && socket.identifier != "__extend__"
}

pub(super) fn needed(tree: &NodeTree) -> bool {
    tree.nodes.iter().any(|node| special(&node.idname))
}

pub(super) fn expand<'a>(tree: &'a NodeTree, root: u64, zones: &'a HashMap<u64, u64>,
    storage: &'a dyn Fn(u64) -> Option<Raw<'a>>) -> anyhow::Result<Inlined> {
    let nodes: HashMap<_, _> = tree.nodes.iter().map(|n| (n.old, n)).collect();
    let mut incoming: HashMap<Address, Vec<&Link>> = HashMap::new();
    let mut users: HashMap<u64, Vec<u64>> = HashMap::new();
    for link in tree.links.iter().filter(|l| !l.muted && l.flag & 2 != 0) {
        let valid = |node: u64, socket: u64, get: fn(&BlenderNode) -> &[Socket]| {
            nodes.get(&node).is_some_and(|node| get(node).iter().any(|s| s.old == socket && available(s)))
        };
        if valid(link.from_node, link.from_socket, |n| &n.outputs) &&
            valid(link.to_node, link.to_socket, |n| &n.inputs) {
            incoming.entry((link.to_node, link.to_socket)).or_default().push(link);
            if !zones.is_empty() {
                users.entry(link.from_node).or_default().push(link.to_node);
            }
        }
    }
    for links in incoming.values_mut() {
        links.sort_by_key(|link| std::cmp::Reverse(link.multi_input_index));
    }
    for (&end, &entry) in zones {
        users.entry(entry).or_default().push(end);
    }
    let members = zones.iter().map(|(&end, &entry)| {
        let mut inside = HashSet::new();
        let mut queue = vec![entry];
        while let Some(node) = queue.pop() {
            if inside.insert(node) && node != end && let Some(next) = users.get(&node) {
                queue.extend(next.iter().copied());
            }
        }
        (end, inside)
    }).collect();
    let mut inline = Inline {
        nodes, incoming, members, zones, storage, frames: Vec::new(), memo: HashMap::new(),
        resolving: HashSet::new(), repeated: HashMap::new(), calls: HashMap::new(),
        instances: HashMap::new(), queue: Vec::new(), next: tree.nodes.iter().map(|n| n.old).max().unwrap_or(0),
        out: Inlined {
            original: HashMap::new(),
            tree: NodeTree {
                old: tree.old, name: tree.name.clone(), idname: tree.idname.clone(), description: tree.description.clone(),
                tree_type: tree.tree_type, owner_id: tree.owner_id, nodes: Vec::new(), links: Vec::new(),
            },
        },
    };
    inline.queue.push((0, root, root));
    for node in tree.nodes.iter().filter(|n| n.idname == "ShaderNodeOutputAOV" && n.flag & 512 == 0) {
        inline.queue.push((0, node.old, node.old));
    }
    while let Some((frame, original, instance)) = inline.queue.pop() {
        let template = inline.nodes[&original];
        let mut node = template.clone();
        node.old = instance;
        for (input, socket) in template.inputs.iter().zip(&mut node.inputs) {
            if !available(input) || !inline.incoming.contains_key(&(original, input.old)) {
                continue;
            }
            let source = inline.input(frame, original, input)?;
            let address = inline.address(template,input,source)?;
            socket.linked = address.is_some();
            if let Some(address) = address {
                inline.out.tree.links.push(link(address, (instance, socket.old)));
            }
        }
        inline.out.tree.nodes.push(node);
    }
    Ok(inline.out)
}

fn link((from_node, from_socket): Address, (to_node, to_socket): Address) -> Link {
    Link { old: 0, from_node, to_node, from_socket, to_socket,
        from_node_name: String::new(), to_node_name: String::new(), from_socket_name: String::new(),
        to_socket_name: String::new(), from_socket_identifier: String::new(),
        to_socket_identifier: String::new(), flag: 2, multi_input_index: 0, muted: false }
}

impl<'a> Inline<'a> {
    fn next_id(&mut self) -> anyhow::Result<u64> {
        self.next = self.next.checked_add(1).ok_or_else(|| anyhow::anyhow!("shader node ID overflow"))?;
        Ok(self.next)
    }

    fn instance(&mut self, frame: FrameId, node: u64) -> anyhow::Result<u64> {
        if let Some(&id) = self.instances.get(&(frame, node)) {
            return Ok(id);
        }
        let id = if frame == 0 { node } else { self.next_id()? };
        self.instances.insert((frame, node), id);
        if id != node {
            self.out.original.insert(id, node);
        }
        self.queue.push((frame, node, id));
        Ok(id)
    }

    fn address(&mut self, template: &BlenderNode, input: &Socket, source: Source<'a>) -> anyhow::Result<Option<Address>> {
        match source {
            Source::Literal(value) => self.constant(template,value,value.default.clone()),
            Source::Computed(value) => self.constant(template,input,(*value).clone()),
            Source::Int(value) => self.constant(template,input,SocketValue::Int(value)),
            Source::Float(value) => self.constant(template,input,SocketValue::Float(value)),
            Source::Node(frame,original,output) => Ok(Some((self.instance(frame,original)?,output.old))),
            Source::Generated(address) => Ok(Some(address)),
            Source::Empty | Source::Bundle(..) | Source::Closure(..) => Ok(None),
        }
    }

    fn generate(&mut self, template: &BlenderNode, socket: &Socket, kind: &str,
        custom1: i16, mix_type: Option<i32>, ports: &[(usize,Source<'a>)], out: usize,
    ) -> anyhow::Result<Source<'a>> {
        let id = self.next_id()?;
        let len = ports.iter().map(|(i,_)| *i+1).max().unwrap_or(0);
        let make_socket = |i: usize, input: bool| Socket {
            old: i as u64 + 1, flag:0, linked:false, is_input:input, is_output:!input,
            default:SocketValue::None, ..socket.clone()
        };
        let mut node = BlenderNode {
            old:id,idname:kind.into(),name:template.name.clone(),id:0,flag:0,custom1,custom2:0,
            inputs:(0..len).map(|i| make_socket(i,true)).collect(),
            outputs:(0..=out).map(|i| make_socket(i,false)).collect(),
            mix:mix_type.map(|data_type| Box::new(Mix {
                old:id,name:template.name.clone(),data_type,factor_mode:0,
                clamp_factor:true,clamp_result:false,blend_type:0,factor:0.,factor_vector:[0.;3],
                a_float:0.,b_float:0.,a_vector:[0.;3],b_vector:[0.;3],a_color:[0.;4],b_color:[0.;4],
            })),
            ..template.clone()
        };
        for (index,source) in ports {
            let input = &mut node.inputs[*index];
            if kind == "ShaderNodeMixShader" {
                input.identifier = ["Fac","Shader","Shader_001"][*index].into();
                input.name = if *index == 0 { "Fac" } else { "Shader" }.into();
            }
            if let Some(address) = self.address(template,input,source.clone())? {
                input.linked = true;
                self.out.tree.links.push(link(address,(id,input.old)));
            }
        }
        if kind == "ShaderNodeMixShader" {
            node.outputs[0].identifier = "Shader".into();
            node.outputs[0].name = "Shader".into();
        }
        let result = (id,node.outputs[out].old);
        self.out.tree.nodes.push(node);
        Ok(Source::Generated(result))
    }

    fn boolean_factor(&mut self, node: &BlenderNode, socket: &Socket, source: Source<'a>) -> anyhow::Result<Source<'a>> {
        let factor = match source {
            Source::Node(_,_,output) if output.type_code == 4 => return Ok(source),
            Source::Node(_,_,output) if output.type_code == 1 =>
                self.generate(node,socket,"ShaderNodeVectorMath",9,None,&[(0,source)],1)?,
            _ => source,
        };
        self.generate(node,socket,"ShaderNodeMath",16,None,&[(0,factor),(1,Source::Float(0.))],0)
    }

    fn dynamic_mix(&mut self, node: &BlenderNode, socket: &Socket, factor: Source<'a>,
        a: Source<'a>, b: Source<'a>,
    ) -> anyhow::Result<Source<'a>> {
        let (data,first,result) = match socket.type_code {
            0 | 4 | 6 => (0,2,0), 1 => (1,4,1), 2 => (2,6,2),
            3 => return self.generate(node,socket,"ShaderNodeMixShader",0,None,&[(0,factor),(1,a),(2,b)],0),
            _ => return Ok(Source::Computed(Rc::new(constants::fallback(socket)))),
        };
        self.generate(node,socket,"ShaderNodeMix",0,Some(data),&[(0,factor),(first,a),(first+1,b)],result)
    }

    fn constant(&mut self, template: &BlenderNode, socket: &Socket, value: SocketValue) -> anyhow::Result<Option<Address>> {
        let idname = match value {
            SocketValue::Float(_) | SocketValue::Bool(_) | SocketValue::Int(_) | SocketValue::Menu(_) => "ShaderNodeValue",
            SocketValue::Color(_) | SocketValue::Vector(_) => "ShaderNodeRGB",
            _ => return Ok(None),
        };
        let id = self.next_id()?;
        let mut node = BlenderNode {
            old: id,
            idname: idname.into(),
            name: idname.into(),
            id: 0,
            flag: 0,
            inputs: Vec::new(),
            outputs: Vec::new(),
            ..template.clone()
        };
        let mut output = socket.clone();
        output.default = match value { SocketValue::Menu(v) => SocketValue::Int(v), value => value };
        output.is_input = false;
        output.is_output = true;
        output.linked = true;
        output.flag &= !(1 << 3);
        output.old = id;
        node.outputs.push(output);
        self.out.tree.nodes.push(node);
        Ok(Some((id, id)))
    }

    fn scope(&self, mut frame: FrameId, node: u64, output: bool) -> FrameId {
        while frame != 0 {
            let info = &self.frames[frame - 1];
            if (!output || node != info.end) && self.members[&info.end].contains(&node) {
                break;
            }
            frame = info.outer;
        }
        frame
    }

    fn input(&mut self, frame: FrameId, node: u64, socket: &'a Socket) -> anyhow::Result<Source<'a>> {
        let Some(link) = self.incoming.get(&(node, socket.old)).and_then(|links| links.first()).copied() else {
            return Ok(Source::Literal(socket));
        };
        self.from_link(frame, link)
    }

    fn from_link(&mut self, frame: FrameId, link: &Link) -> anyhow::Result<Source<'a>> {
        let frame = self.scope(frame, link.from_node, true);
        let socket = self.nodes[&link.from_node].outputs.iter().find(|s| s.old == link.from_socket).unwrap();
        self.resolve(frame, link.from_node, socket)
    }

    fn resolve(&mut self, frame: FrameId, old: u64, socket: &'a Socket) -> anyhow::Result<Source<'a>> {
        let key = (frame, (old, socket.old));
        if let Some(source) = self.memo.get(&key) {
            return Ok(source.clone());
        }
        anyhow::ensure!(self.resolving.insert(key), "shader socket dependency cycle");
        let result = self.resolve_output(frame, old, socket);
        self.resolving.remove(&key);
        let source = result?;
        self.memo.insert(key, source.clone());
        Ok(source)
    }

    fn resolve_output(&mut self, frame: FrameId, old: u64, socket: &'a Socket) -> anyhow::Result<Source<'a>> {
        let node = self.nodes[&old];
        let index = || node.outputs.iter().position(|s| s.old == socket.old).unwrap();
        let fallback = || Source::Literal(socket);
        let default = || Source::Computed(Rc::new(constants::fallback(socket)));
        if node.flag & 512 != 0 {
            return self.muted(frame, node, socket);
        }
        match node.idname.as_str() {
            "NodeReroute" | "NodeImplicitConversion" => {
                if let Some(input) = node.inputs.first() { self.input(frame, old, input) } else { Ok(fallback()) }
            }
            "NodeCombineBundle" | "NodeJoinBundle" => Ok(Source::Bundle(frame, old)),
            "NodeSeparateBundle" => {
                let Some(input) = node.inputs.first() else { return Ok(fallback()); };
                let bundle = self.input(frame, old, input)?;
                Ok(self.bundle_member(bundle, &socket.name)?.unwrap_or_else(fallback))
            }
            "NodeClosureOutput" => Ok(if self.zones.contains_key(&old) { Source::Closure(frame, old) } else { Source::Empty }),
            "NodeEvaluateClosure" => {
                let Some(input) = node.inputs.first() else { return Ok(fallback()); };
                let Source::Closure(parent, end) = self.input(frame, old, input)? else {
                    return self.muted(frame, node, socket);
                };
                let Some(output) = self.nodes[&end].inputs.iter().find(|s| available(s) && s.name == socket.name) else {
                    return Ok(fallback());
                };
                let child = if let Some(&known) = self.calls.get(&(frame, old)) {
                    known
                } else {
                    let mut ancestor = frame;
                    while let Some(info) = ancestor.checked_sub(1).and_then(|i| self.frames.get(i)) {
                        anyhow::ensure!(info.end != end || info.outer != parent, "recursive shader closure");
                        ancestor = match &info.input { Input::Call { caller, .. } => *caller, Input::Loop { .. } => info.outer };
                    }
                    self.frames.push(Frame { outer: parent, end, input: Input::Call { caller: frame, node: old } });
                    let child = self.frames.len();
                    self.calls.insert((frame, old), child);
                    child
                };
                self.input(child, end, output)
            }
            "NodeClosureInput" => {
                let Some(info) = frame.checked_sub(1).and_then(|i| self.frames.get(i)) else { return Ok(fallback()); };
                let Input::Call { caller, node: evaluation } = info.input else { return Ok(fallback()); };
                let input = self.nodes[&evaluation].inputs.iter().skip(1).find(|s| available(s) && s.name == socket.name);
                if let Some(input) = input { self.input(caller, evaluation, input) } else { Ok(fallback()) }
            }
            "GeometryNodeRepeatInput" => {
                let Some(info) = frame.checked_sub(1).and_then(|i| self.frames.get(i)) else { return Ok(fallback()); };
                let Input::Loop { index: iteration, ref values } = info.input else { return Ok(fallback()); };
                Ok(index().checked_sub(1).map_or_else(|| Source::Int(iteration), |i| values.get(i).cloned().unwrap_or_else(fallback)))
            }
            "GeometryNodeRepeatOutput" => {
                let values = self.repeat(frame, old)?;
                Ok(values.get(index()).cloned().unwrap_or_else(fallback))
            }
            "GeometryNodeMenuSwitch" => {
                let Some(menu) = node.inputs.first() else { return Ok(default()); };
                let source = self.input(frame,old,menu)?;
                let Some(option) = self.value(&source).as_deref().and_then(constants::integer) else { return Ok(default()); };
                let choice = (self.storage)(old).and_then(|storage| storage.field("enum_definition"))
                    .and_then(|definition| definition.array("items_array").position(|item| item.int("identifier") == i64::from(option)));
                if let Some(input) = choice.and_then(|i| node.inputs.get(i+1)).filter(|s| available(s)) {
                    self.input(frame,old,input)
                } else { Ok(default()) }
            }
            "FunctionNodeInputMenu" => {
                Ok((self.storage)(old).map_or_else(default,|data| Source::Computed(Rc::new(SocketValue::Menu(data.int("value") as i32)))))
            }
            "FunctionNodeInputString" => Ok((self.storage)(old).map_or_else(default,|data|
                Source::Computed(Rc::new(constants::input_string(data))))),
            id if constants::string_node(id) => {
                let inputs = node.inputs.iter().filter(|s| available(s))
                    .map(|socket| Ok((socket,self.input(frame,old,socket)?)))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                let Some(args) = inputs.iter().map(|(socket,source)| Some((*socket,self.value(source)?)))
                    .collect::<Option<Vec<_>>>() else { return Ok(default()); };
                let values = args.iter().map(|(socket,value)| (*socket,value.as_ref())).collect::<Vec<_>>();
                Ok(constants::string_op(node,socket,&values).map_or_else(default,|v| Source::Computed(Rc::new(v))))
            }
            "ShaderNodeFloatCurve" => {
                if let [fac,value,..] = node.inputs.as_slice() {
                    let fac = self.input(frame,old,fac)?;
                    let value = self.input(frame,old,value)?;
                    if let (Some(fac),Some(value),Some(map)) = (self.const_float(&fac)?,self.const_float(&value)?,(self.storage)(old))
                        && let Some(curve) = super::world_view::channel(map,0)
                    {
                        let mut mapped = curve.eval(value);
                        if map.int("flag") & 1 != 0 {
                            let low = map.float("clipr.ymin");
                            let high = map.float("clipr.ymax");
                            mapped = if mapped < low { low } else if mapped > high { high } else { mapped };
                        }
                        return Ok(Source::Float(if fac == 1. { mapped } else { (1.-fac)*value + fac*mapped }));
                    }
                }
                Ok(Source::Node(frame,old,socket))
            }
            "GeometryNodeSwitch" | "GeometryNodeIndexSwitch" => {
                let Some(selector) = node.inputs.first() else { return Ok(fallback()); };
                let choice = self.input(frame, old, selector)?;
                let value = self.value(&choice);
                let boolean = node.idname == "GeometryNodeSwitch";
                let value = if boolean {
                    value.as_deref().and_then(constants::boolean).map(i32::from)
                } else { value.as_deref().and_then(constants::integer) };
                let Some(selected) = value else {
                    if !matches!(socket.type_code,0..=4 | 6) { return Ok(default()); }
                    let mut inputs = node.inputs.iter().skip(1).filter(|s| available(s));
                    if boolean {
                        let a = inputs.next().map_or_else(|| Ok(default()),|s| self.input(frame,old,s))?;
                        let b = inputs.next().map_or_else(|| Ok(default()),|s| self.input(frame,old,s))?;
                        let factor = self.boolean_factor(node,selector,choice)?;
                        return self.dynamic_mix(node,socket,factor,a,b);
                    }
                    let index = self.generate(node,selector,"ShaderNodeMath",32,None,&[(0,choice)],0)?;
                    let mut previous = default();
                    for (i,input) in inputs.map(Some).chain(std::iter::once(None)).enumerate() {
                        let next = input.map_or_else(|| Ok(default()),|s| self.input(frame,old,s))?;
                        let factor = if i == 1 { index.clone() } else {
                            self.generate(node,selector,"ShaderNodeMath",0,None,
                                &[(0,index.clone()),(1,Source::Float(1. - i as f32))],0)?
                        };
                        previous = self.dynamic_mix(node,socket,factor,previous,next)?;
                    }
                    return Ok(previous);
                };
                let choice = selected;
                let i = if boolean { usize::from(choice != 0) }
                    else if choice >= 0 { choice as usize } else { return Ok(default()); };
                if let Some(input) = node.inputs.iter().skip(1).filter(|s| available(s)).nth(i) {
                    self.input(frame, old, input)
                } else { Ok(default()) }
            }
            "NodeEnableOutput" => {
                let Some(selector) = node.inputs.first() else { return Ok(fallback()); };
                let enabled = self.input(frame,old,selector)?;
                let Some(input) = node.inputs.get(1) else { return Ok(fallback()); };
                match self.value(&enabled).as_deref().and_then(constants::boolean) {
                    Some(false) => Ok(default()),
                    Some(true) => self.input(frame,old,input),
                    None => {
                        let value = self.input(frame,old,input)?;
                        let factor = self.boolean_factor(node,selector,enabled)?;
                        self.dynamic_mix(node,socket,factor,default(),value)
                    }
                }
            }
            "ShaderNodeMath" => {
                let op = i32::from(node.custom1);
                if let Some(arity) = math_arity(op) {
                    let mut args = [0.; 3];
                    for (i, input) in node.inputs.iter().take(arity).enumerate() {
                        let input = self.input(frame, old, input)?;
                        let Some(value) = self.const_float(&input)? else { return Ok(Source::Node(frame, old, socket)); };
                        args[i] = value;
                    }
                    if let Some(value) = math(op, args[0], args[1], args[2]) {
                        return Ok(Source::Float(if node.custom2 & 1 == 0 { value } else { value.clamp(0., 1.) }));
                    }
                }
                Ok(Source::Node(frame, old, socket))
            }
            _ => Ok(Source::Node(frame, old, socket)),
        }
    }

    fn muted(&mut self, frame: FrameId, node: &'a BlenderNode, socket: &'a Socket) -> anyhow::Result<Source<'a>> {
        let input = node.inputs.iter().filter(|s| available(s) && s.flag & (1 << 9) == 0)
            .filter_map(|s| Some(((mute_priority(s.type_code, socket.type_code)?,
                self.incoming.contains_key(&(node.old, s.old))), s)))
            .max_by_key(|(score, _)| *score);
        if let Some((_, input)) = input { self.input(frame, node.old, input) } else { Ok(Source::Empty) }
    }

    fn bundle_member(&mut self, bundle: Source<'a>, name: &str) -> anyhow::Result<Option<Source<'a>>> {
        let mut pending = vec![bundle];
        let mut seen = HashSet::new();
        while let Some(bundle) = pending.pop() {
            let Source::Bundle(frame, old) = bundle else { continue };
            if !seen.insert((frame, old)) {
                continue;
            }
            let node = self.nodes[&old];
            if node.idname == "NodeCombineBundle" {
                if let Some(input) = node.inputs.iter().find(|s| available(s) && s.name == name) {
                    return Ok(Some(self.input(frame, old, input)?));
                }
            } else if let Some(input) = node.inputs.first()
                && let Some(links) = self.incoming.get(&(old, input.old)).cloned()
            {
                for link in links.into_iter().rev() {
                    pending.push(self.from_link(frame, link)?);
                }
            }
        }
        Ok(None)
    }

    fn value<'b>(&self, source: &'b Source<'a>) -> Option<std::borrow::Cow<'b,SocketValue>> where 'a: 'b {
        use std::borrow::Cow::{Borrowed,Owned};
        Some(match source {
            Source::Int(v) => Owned(SocketValue::Int(*v)),
            Source::Float(v) => Owned(SocketValue::Float(*v)),
            Source::Literal(socket) => Borrowed(&socket.default),
            Source::Computed(v) => Borrowed(v),
            Source::Node(_,id,socket) => match self.nodes[id].idname.as_str() {
                "ShaderNodeValue" | "ShaderNodeRGB" => Borrowed(&socket.default),
                "FunctionNodeInputBool" => Owned(SocketValue::Bool((self.storage)(*id)?.int("boolean") != 0)),
                "FunctionNodeInputInt" => Owned(SocketValue::Int((self.storage)(*id)?.int("integer") as i32)),
                "FunctionNodeInputVector" => {
                    let [x,y,z] = (self.storage)(*id)?.floats("vector");
                    Owned(SocketValue::Vector([x,y,z,0.]))
                }
                _ => return None,
            },
            _ => return None,
        })
    }

    fn const_float(&self, source: &Source<'a>) -> anyhow::Result<Option<f32>> {
        Ok(self.value(source).as_deref().and_then(constants::number))
    }

    fn repeat(&mut self, frame: FrameId, end: u64) -> anyhow::Result<Rc<[Source<'a>]>> {
        if let Some(values) = self.repeated.get(&(frame, end)) {
            return Ok(values.clone());
        }
        let Some(&entry) = self.zones.get(&end) else { return Ok(Rc::from([])); };
        let nodes = (self.nodes[&entry], self.nodes[&end]);
        let Some(iterations) = nodes.0.inputs.first() else { return Ok(Rc::from([])); };
        let iterations = self.input(frame, entry, iterations)?;
        let iterations = match iterations {
            Source::Int(count) => count,
            Source::Literal(socket) if socket.type_code == 6 => socket.int() as i32,
            _ => self.const_float(&iterations)?.map_or(0, |value| value as i32),
        };
        let mut values: Rc<[Source<'a>]> = nodes.0.inputs.iter().skip(1).filter(|s| available(s))
            .map(|socket| self.input(frame, entry, socket)).collect::<anyhow::Result<Vec<_>>>()?.into();
        for index in 0..iterations {
            self.frames.push(Frame { outer: frame, end, input: Input::Loop { index, values } });
            let child = self.frames.len();
            values = nodes.1.inputs.iter().filter(|s| available(s))
                .map(|socket| self.input(child, end, socket)).collect::<anyhow::Result<Vec<_>>>()?.into();
        }
        self.repeated.insert((frame, end), values.clone());
        Ok(values)
    }
}
