//! Compile the active compositor output before requesting render passes.

mod cryptomatte;
mod denoise;
mod effects;
pub(super) mod pixels;
mod point;
pub(super) use point::Curve;
mod smaa;
mod spatial;

use std::collections::{BTreeSet, HashMap, HashSet};

use ba_blend::Value as Record;
use ba_core::dom::{Kind, NativeEngine};
use ba_protocol::{CommandError, ErrorCode};
use pixels::{Data, Pixel, Shape, ValueType};

use super::compositor_io::Sink;

pub struct FloatImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<Pixel>,
}

/// Top-down image planes, with a scalar in R or a premultiplied color in RGBA.
pub trait PassSource {
    fn pass(&self, layer: &str, pass: &str) -> Option<&[[f32; 4]]>;
}

pub struct Plan {
    steps: Vec<Step>,
    output: Option<usize>,
    sinks: Vec<(Sink, Vec<(usize, usize)>)>,
    warnings: Vec<String>,
    passes: BTreeSet<(String, String)>,
}

pub(super) struct Products {
    pub composite: Option<FloatImage>,
    pub warnings: Vec<String>,
}

enum Step {
    Constant(Pixel),
    Cast(usize, ValueType, ValueType),
    Pass {
        layer: String,
        pass: String,
    },
    Image(Data<'static>),
    Node {
        label: String,
        kind: Kernel,
        args: Vec<usize>,
    },
}

#[derive(Clone)]
enum Kernel {
    Point(point::Op),
    Spatial(spatial::Op),
    Glare(effects::Output),
    Cryptomatte(cryptomatte::Output, Box<[u32]>),
    Denoise(i64),
    ImageDomain(pixels::ImageDomainOutput),
}

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::InvalidState, message)
}

impl Step {
    fn dependencies(&self) -> &[usize] {
        match self {
            Step::Cast(i, ..) => std::slice::from_ref(i),
            Step::Node { args, .. } => args,
            _ => &[],
        }
    }
}

impl Plan {
    pub fn required_passes(&self) -> &BTreeSet<(String, String)> {
        &self.passes
    }

    pub fn apply(&self, inputs: &dyn PassSource, width: u32, height: u32) -> Result<FloatImage, CommandError> {
        let frame = Shape::new(width, height)?;
        let output = self.output.ok_or_else(|| invalid("missing compositor output"))?;
        let mut cache = self.evaluate(inputs, frame, std::iter::once(output));
        let data = drop_or_share(&mut cache, output, true).map_err(|err| invalid(err.as_ref()))?;
        Ok(realize(data, frame))
    }

    pub(super) fn apply_all(
        &self, inputs: &dyn PassSource, width: u32, height: u32,
        view: impl FnOnce() -> ba_imaging::view::DisplayView,
    ) -> Result<Products, CommandError> {
        let frame = Shape::new(width, height)?;
        let mut cache = self.evaluate(inputs, frame, self.roots());
        let mut outputs = vec![0usize; self.steps.len()];
        for i in self.roots() { outputs[i] += 1; }
        let mut warnings = self.warnings.clone();
        let mut used = HashSet::new();
        let mut extract = |slot: usize| {
            outputs[slot] -= 1;
            match drop_or_share(&mut cache, slot, outputs[slot] == 0) {
                Ok(data) => Some(data),
                Err(err) => {
                    warnings.push(err.to_string());
                    None
                }
            }
        };
        let composite = self.output.and_then(&mut extract).map(|data| realize(data, frame));
        let mut view = Some(view);
        let mut display = None;
        let mut sink_warnings = Vec::new();
        for (sink, slots) in &self.sinks {
            let data: Vec<_> = slots.iter().filter_map(|&(slot, i)| extract(i).map(|data| (slot, data))).collect();
            let canvas = if sink.multilayer() {
                let Some(shape) = data.iter().find_map(|(_, data)| data.shape()) else { continue; };
                if shape.w == 1 && shape.h == 1 { continue; }
                Some(shape)
            } else { None };
            let images: Vec<_> = data.into_iter().filter_map(|(slot, data)| {
                let shape = canvas.or_else(|| data.shape())?;
                Some((slot, realize(data, shape)))
            }).collect();
            if !images.is_empty() {
                let view = display.get_or_insert_with(|| view.take().expect("one display view")());
                sink_warnings.extend(sink.write(&images, view, &mut used));
            }
        }
        warnings.extend(sink_warnings);
        Ok(Products { composite, warnings })
    }

    fn roots(&self) -> impl Iterator<Item = usize> + '_ {
        self.output.into_iter().chain(
            self.sinks.iter().flat_map(|(_, slots)| slots.iter().map(|&(_, i)| i))
        )
    }

    fn evaluate<'a>(&self, inputs: &'a dyn PassSource, frame: Shape, roots: impl Iterator<Item = usize>) -> Vec<Option<Evaluated<'a>>> {
        let mut uses = dependencies(&self.steps, roots);
        let mut cache = Vec::with_capacity(self.steps.len());
        for (index, step) in self.steps.iter().enumerate() {
            if uses[index] == 0 {
                cache.push(None);
                continue;
            }
            let mut take = |i: usize| {
                uses[i] -= 1;
                drop_or_share(&mut cache, i, uses[i] == 0)
            };
            let data = match step {
                Step::Constant(v) => Ok(Data::Constant(*v)),
                Step::Cast(i, from, to) => take(*i).map(|image| image.map_domain(|p| from.convert(*to, p))),
                Step::Image(img) => Ok(img.clone()),
                Step::Pass { layer, pass } => match inputs.pass(layer, pass) {
                    Some(plane) if plane.len() == frame.len() => Ok(Data::Borrowed(frame, plane)),
                    Some(_) => Err(format!("render pass {layer:?}/{pass:?} has the wrong size").into()),
                    None => Err(format!("render pass {layer:?}/{pass:?} is unavailable").into()),
                },
                Step::Node { label, kind, args } => {
                    let mut values = Vec::with_capacity(args.len());
                    let mut error = None;
                    for &i in args {
                        match take(i) {
                            Ok(data) => values.push(data),
                            Err(err) => { error.get_or_insert(err); }
                        }
                    }
                    if let Some(error) = error {
                        Err(error)
                    } else {
                        let result = match kind {
                            Kernel::Point(op) => op.apply(&values),
                            Kernel::Spatial(op) => op.apply(&values, frame),
                            Kernel::Glare(output) => effects::glare(&values, *output),
                            Kernel::Cryptomatte(output, selected) => cryptomatte::apply(&values, selected, *output),
                            Kernel::Denoise(quality) => denoise::apply(&values, *quality),
                            Kernel::ImageDomain(output) => Ok(values[0].image_domain(*output)),
                        };
                        result.map_err(|err| format!("{label}: {err}").into())
                    }
                }
            };
            cache.push(Some(data));
        }
        cache
    }
}

type Evaluated<'a> = Result<Data<'a>, std::sync::Arc<str>>;

fn dependencies(steps: &[Step], roots: impl Iterator<Item = usize>) -> Vec<usize> {
    let mut remaining = vec![0usize; steps.len()];
    for i in roots { remaining[i] += 1; }
    for (i, step) in steps.iter().enumerate().rev() {
        if remaining[i] != 0 {
            for &dep in step.dependencies() { remaining[dep] += 1; }
        }
    }
    remaining
}

fn drop_or_share<'a>(cache: &mut [Option<Evaluated<'a>>], i: usize, last: bool) -> Evaluated<'a> {
    if last { cache[i].take().expect("compiled dependency") }
    else { cache[i].as_ref().expect("compiled dependency").clone() }
}

fn realize(data: Data<'_>, shape: Shape) -> FloatImage {
    FloatImage { width: shape.w as u32, height: shape.h as u32, pixels: data.into_frame(shape) }
}

const NODE_ACTIVE_OUTPUT: i64 = 1 << 6;
const NODE_MUTED: i64 = 1 << 9;
const LINK_MUTED: i64 = 1 << 4;
const SOCKET_UNAVAILABLE: i64 = 1 << 3;

pub fn plan(eng: &NativeEngine) -> Result<Option<Plan>, CommandError> {
    scene_plan(eng, false)
}

/// Compile the active Viewer for a preview consumer, with no File Output writes.
pub fn plan_viewer(eng: &NativeEngine) -> Result<Option<Plan>, CommandError> {
    scene_plan(eng, true)
}

fn scene_plan(eng: &NativeEngine, preview: bool) -> Result<Option<Plan>, CommandError> {
    let scene = eng
        .active_scene()
        .and_then(|h| eng.value(h))
        .map_err(super::render_err)?;
    let mut compiler = Compiler::new(eng, scene, None);
    let mut previous = None;
    let mut roots = Vec::new();
    for tree in ba_core::compositor::scene_trees(scene) {
        let scope = compiler.scopes.len();
        compiler.scopes.push(Scope::new(tree, None));
        compiler.previous.insert(scope, previous);
        roots.push(scope);
        // Blender uses the first output interface socket as the final result.
        if let Some(node) = group_output(tree).or_else(|| active_output(tree, "CompositorNodeComposite"))
            && let Some(socket) = node.list("inputs").find(|s| s.string("idname") != "NodeSocketVirtual")
        {
            previous = match compiler.main_output(scope, node, socket) {
                Ok(output) => Some(output),
                Err(error) => { compiler.warnings.push(error.message); None }
            };
        }
    }
    if roots.is_empty() { return Ok(None); }
    let mut viewer = None;
    let mut sinks = Vec::new();
    let path = eng.file_path();
    for scope in roots {
        compiler.side_outputs(scope, preview, &path, &mut viewer, &mut sinks);
    }
    let output = if preview { viewer } else { previous };
    if output.is_none() && sinks.is_empty() {
        if !compiler.warnings.is_empty() { return Err(invalid(compiler.warnings.join("; "))); }
        return Ok(None);
    }
    Ok(Some(compiler.finish(output, sinks)))
}

/// Evaluate sequencer compositor groups with their strip images and effect fader as inputs.
pub(super) fn strip_group(
    eng: &NativeEngine,
    scene: Record<'_>,
    tree: Record<'_>,
    width: u32,
    height: u32,
    images: [Option<&[Pixel]>; 2],
    factor: Option<f32>,
) -> Result<FloatImage, CommandError> {
    let socket = group_output(tree)
        .and_then(|out| {
            out.list("inputs")
                .find(|s| s.string("idname") != "NodeSocketVirtual")
        })
        .ok_or_else(|| invalid("missing compositor group output"))?;
    let input_count = images
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |i| i + 1);
    let plan = compile(eng, scene, tree, socket, Some((input_count, factor)))?;
    struct Inputs<'a>([Option<&'a [Pixel]>; 2]);
    impl PassSource for Inputs<'_> {
        fn pass(&self, layer: &str, pass: &str) -> Option<&[[f32; 4]]> {
            if layer != "\0strip" {
                return None;
            }
            self.0[usize::from(pass == "2")]
        }
    }
    plan.apply(&Inputs(images), width, height)
}

fn compile<'a>(
    eng: &'a NativeEngine,
    scene: Record<'a>,
    tree: Record<'a>,
    socket: Record<'a>,
    strip: Option<(usize, Option<f32>)>,
) -> Result<Plan, CommandError> {
    let mut compiler = Compiler::new(eng, scene, strip);
    compiler.scopes.push(Scope::new(tree, None));
    let output = compiler.input(0, socket, ValueType::Color)?;
    Ok(compiler.finish(Some(output), Vec::new()))
}

fn active_output<'a>(tree: Record<'a>, kind: &str) -> Option<Record<'a>> {
    let mut nodes = tree.list("nodes").filter(|n| n.string("idname") == kind);
    let first = nodes.next()?;
    if first.int("flag") & NODE_ACTIVE_OUTPUT != 0 {
        Some(first)
    } else {
        nodes
            .find(|n| n.int("flag") & NODE_ACTIVE_OUTPUT != 0)
            .or(Some(first))
    }
}

fn group_output(tree: Record<'_>) -> Option<Record<'_>> {
    active_output(tree, "NodeGroupOutput")
}

struct Scope<'a> {
    tree: Record<'a>,
    parent: Option<(usize, Record<'a>)>,
    incoming: HashMap<u64, Record<'a>>,
}

impl<'a> Scope<'a> {
    fn new(tree: Record<'a>, parent: Option<(usize, Record<'a>)>) -> Self {
        let incoming = tree
            .list("links")
            .filter(|l| l.int("flag") & LINK_MUTED == 0)
            .map(|l| (l.ptr("tosock"), l))
            .collect();
        Self {
            tree,
            parent,
            incoming,
        }
    }
}

struct Compiler<'a> {
    eng: &'a NativeEngine,
    scene: Record<'a>,
    strip: Option<(usize, Option<f32>)>,
    scopes: Vec<Scope<'a>>,
    children: HashMap<(usize, u64), usize>,
    memo: HashMap<(usize, u64), usize>,
    visiting: HashSet<(usize, u64)>,
    previous: HashMap<usize, Option<usize>>,
    warnings: Vec<String>,
    pass_steps: HashMap<(String, String), usize>,
    image_steps: HashMap<u64, usize>,
    steps: Vec<Step>,
}

fn label(node: Record<'_>) -> String {
    format!("node {:?} ({})", node.string("name"), node.string("idname"))
}

fn node_error(node: Record<'_>, explanation: &str) -> CommandError {
    invalid(format!("{}: {explanation}", label(node)))
}

#[derive(Clone, Copy)]
struct Arg {
    ids: &'static str,
    ty: ValueType,
    default: Pixel,
}

impl Arg {
    const fn float(ids: &'static str, v: f32) -> Self {
        Self {
            ids,
            ty: ValueType::Float,
            default: [v, 0., 0., 0.],
        }
    }
    const fn color(ids: &'static str, v: Pixel) -> Self {
        Self {
            ids,
            ty: ValueType::Color,
            default: v,
        }
    }
    const fn vector(ids: &'static str, x: f32, y: f32) -> Self {
        Self {
            ids,
            ty: ValueType::Vector2,
            default: [x, y, 0., 0.],
        }
    }
    const fn vector3(ids: &'static str, [x, y, z]: [f32; 3]) -> Self {
        Self {
            ids,
            ty: ValueType::Vector,
            default: [x, y, z, 0.],
        }
    }
    const fn menu(ids: &'static str, v: i32) -> Self {
        Self {
            ids,
            ty: ValueType::Menu,
            default: [v as f32, 0., 0., 0.],
        }
    }
}

const WHITE: Pixel = [1.; 4];
const BLACK: Pixel = [0., 0., 0., 1.];

impl<'a> Compiler<'a> {
    fn new(eng: &'a NativeEngine, scene: Record<'a>, strip: Option<(usize, Option<f32>)>) -> Self {
        Self {
            eng, scene, strip, scopes: Vec::new(), children: HashMap::new(),
            memo: HashMap::new(), visiting: HashSet::new(), pass_steps: HashMap::new(),
            image_steps: HashMap::new(), steps: Vec::new(), previous: HashMap::new(), warnings: Vec::new(),
        }
    }

    fn finish(self, output: Option<usize>, sinks: Vec<(Sink, Vec<(usize, usize)>)>) -> Plan {
        let mut plan = Plan { steps: self.steps, output, sinks, warnings: self.warnings, passes: BTreeSet::new() };
        let used = dependencies(&plan.steps, plan.roots());
        plan.passes = plan.steps.iter().zip(used).filter_map(|(step, count)| {
            match (step, count) {
                (Step::Pass { layer, pass }, 1..) => Some((layer.clone(), pass.clone())),
                _ => None,
            }
        }).collect();
        plan
    }

    fn main_output(&mut self, scope: usize, node: Record<'a>, socket: Record<'a>) -> Result<usize, CommandError> {
        let image = self.input(scope, socket, ValueType::Color)?;
        if node.string("idname") != "CompositorNodeComposite" { return Ok(image); }
        let alpha = if node.int("custom2") & 1 != 0 {
            self.push(Step::Constant(pixels::scalar(1.)))
        } else if let Some(alpha) = node.list("inputs").find(|s| s.string("identifier") == "Alpha")
            && self.scopes[scope].incoming.contains_key(&alpha.old())
        {
            self.input(scope, alpha, ValueType::Float)?
        } else {
            return Ok(image);
        };
        let mode = self.push(Step::Constant(pixels::scalar(1.)));
        Ok(self.push(Step::Node {
            label: label(node), kind: Kernel::Point(point::Op::SetAlpha), args: vec![image, alpha, mode],
        }))
    }

    fn child(&mut self, scope: usize, node: Record<'a>) -> Result<usize, CommandError> {
        if let Some(&i) = self.children.get(&(scope, node.old())) { return Ok(i); }
        let tree = node.follow("id").filter(|t| t.ty() == "bNodeTree" && t.int("type") == 1)
            .ok_or_else(|| node_error(node, "missing compositor group"))?;
        let mut ancestor = Some(scope);
        while let Some(i) = ancestor {
            if self.scopes[i].tree.old() == tree.old() { return Err(node_error(node, "recursive node group")); }
            ancestor = self.scopes[i].parent.map(|(i, _)| i);
        }
        let i = self.scopes.len();
        if i >= 65_536 { return Err(node_error(node, "too many compositor group instances")); }
        self.scopes.push(Scope::new(tree, Some((scope, node))));
        self.children.insert((scope, node.old()), i);
        Ok(i)
    }

    fn side_outputs(&mut self, scope: usize, preview: bool, blend_path: &str, viewer: &mut Option<usize>, sinks: &mut Vec<(Sink, Vec<(usize, usize)>)>) {
        let mut pending = vec![scope];
        while let Some(scope) = pending.pop() {
            let tree = self.scopes[scope].tree;
            for node in tree.list("nodes").filter(|n| n.int("flag") & NODE_MUTED == 0) {
                match node.string("idname") {
                    "CompositorNodeGroup" => {
                        if let Ok(child) = self.child(scope, node) { pending.push(child); }
                    }
                    "CompositorNodeViewer" if preview && node.int("flag") & NODE_ACTIVE_OUTPUT != 0 => {
                        if let Some(socket) = node.list("inputs").find(|s| s.string("identifier") == "Image")
                            && self.scopes[scope].incoming.contains_key(&socket.old())
                        {
                            match self.input(scope, socket, ValueType::Color) {
                                Ok(output) => *viewer = Some(output),
                                Err(error) => self.warnings.push(error.message),
                            }
                        }
                    }
                    "CompositorNodeOutputFile" if !preview => {
                        if !node.list("inputs").any(|s| self.scopes[scope].incoming.contains_key(&s.old())) { continue; }
                        let sink = match Sink::read(self.scene, tree, node, blend_path) {
                            Ok(sink) => sink,
                            Err(err) => { self.warnings.push(format!("{}: {err}", label(node))); continue; }
                        };
                        let mut slots = Vec::new();
                        for (i, slot) in sink.slots.iter().enumerate() {
                            if let Some(socket) = node.list("inputs").find(|s| s.string("identifier") == slot.socket)
                                && self.scopes[scope].incoming.contains_key(&socket.old())
                            {
                                match self.input(scope, socket, slot.kind) {
                                    Ok(output) => slots.push((i, output)),
                                    Err(error) => self.warnings.push(error.message),
                                }
                            }
                        }
                        if !slots.is_empty() { sinks.push((sink, slots)); }
                    }
                    _ => {}
                }
            }
        }
    }

    fn push(&mut self, step: Step) -> usize {
        let i = self.steps.len();
        self.steps.push(step);
        i
    }

    fn cast(&mut self, i: usize, from: ValueType, to: ValueType) -> usize {
        if from == to {
            return i;
        }
        if let Step::Constant(v) = self.steps[i] {
            return self.push(Step::Constant(from.convert(to, v)));
        }
        self.push(Step::Cast(i, from, to))
    }

    fn source(
        &mut self,
        scope: usize,
        socket: Record<'a>,
    ) -> Result<Option<(usize, ValueType)>, CommandError> {
        if let Some(link) = self.scopes[scope].incoming.get(&socket.old()).copied()
            && socket.int("flag") & SOCKET_UNAVAILABLE == 0
        {
            let node = link
                .follow("fromnode")
                .ok_or_else(|| invalid("invalid source node"))?;
            let from = link
                .follow("fromsock")
                .ok_or_else(|| node_error(node, "invalid source socket"))?;
            if from.int("flag") & SOCKET_UNAVAILABLE != 0 {
                return Err(node_error(node, "linked output socket is unavailable"));
            }
            Ok(Some((
                self.output(scope, node, from)?,
                ValueType::from_socket(from),
            )))
        } else {
            Ok(None)
        }
    }

    fn input(
        &mut self,
        scope: usize,
        socket: Record<'a>,
        wanted: ValueType,
    ) -> Result<usize, CommandError> {
        let ty = ValueType::from_socket(socket);
        if let Some((src, from)) = self.source(scope, socket)? {
            let converted = self.cast(src, from, ty);
            Ok(self.cast(converted, ty, wanted))
        } else {
            Ok(self.push(Step::Constant(ty.convert(wanted, ty.default_value(socket)))))
        }
    }

    fn arg(&mut self, scope: usize, node: Record<'a>, arg: Arg) -> Result<usize, CommandError> {
        let socket = arg.ids.split('|').find_map(|name| {
            node.list("inputs").find(|s| {
                s.string("identifier") == name && s.int("flag") & SOCKET_UNAVAILABLE == 0
            })
        });
        match socket {
            Some(socket) => self.input(scope, socket, arg.ty),
            None => Ok(self.push(Step::Constant(arg.default))),
        }
    }

    fn output(
        &mut self,
        scope: usize,
        node: Record<'a>,
        socket: Record<'a>,
    ) -> Result<usize, CommandError> {
        let key = (scope, socket.old());
        if let Some(&result) = self.memo.get(&key) {
            return Ok(result);
        }
        if self.visiting.len() >= 1024 || !self.visiting.insert(key) {
            return Err(node_error(node, "cycle or excessive graph depth"));
        }
        let result = self.lower(scope, node, socket);
        self.visiting.remove(&key);
        let result = result?;
        self.memo.insert(key, result);
        Ok(result)
    }

    fn lower(
        &mut self,
        scope: usize,
        node: Record<'a>,
        socket: Record<'a>,
    ) -> Result<usize, CommandError> {
        let idname = node.string("idname");
        let oid = socket.string("identifier");
        let ty = ValueType::from_socket(socket);
        if node.int("flag") & NODE_MUTED != 0 || idname == "NodeReroute" {
            // Older files can have serialized internal links; 5.3 rebuilds these from sockets.
            let source = node
                .list("internal_links")
                .find(|l| l.ptr("tosock") == socket.old())
                .and_then(|l| l.follow("fromsock"))
                .or_else(|| {
                    let mut selected = None;
                    let mut priority = -1;
                    let mut linked = false;
                    for input in node.list("inputs") {
                        if input.int("flag") & (SOCKET_UNAVAILABLE | (1 << 9)) != 0 {
                            continue;
                        }
                        let rank = match (socket.int("type"), input.int("type")) {
                            (1, 1) | (2, 2) => 4,
                            (1 | 2, 0) => 3,
                            (1 | 2, 6) => 2,
                            (1 | 2, 4) => 1,
                            (0, 0) | (6, 6) | (4, 4) => 5,
                            (0, 6) | (6, 0) | (4, 6) => 4,
                            (0 | 6, 4) | (4, 0) => 3,
                            (0 | 6 | 4, 2) => 2,
                            (0 | 6 | 4, 1) => 1,
                            (o, i)
                                if o == i
                                    && (o != -1
                                        || socket.string("idname") == input.string("idname")) =>
                            {
                                1
                            }
                            _ => continue,
                        };
                        let has_link = self.scopes[scope].incoming.contains_key(&input.old());
                        if rank > priority || (has_link && !linked) {
                            selected = Some(input);
                            priority = rank;
                            linked = has_link;
                        }
                    }
                    selected
                });
            return match source {
                Some(input) => self.input(scope, input, ty),
                None => Ok(self.push(Step::Constant(ty.default_value(socket)))),
            };
        }
        match idname {
            "NodeGroupInput" => {
                let Some((parent, group)) = self.scopes[scope].parent else {
                    if let Some((count, factor)) = self.strip {
                        let outputs = || {
                            node.list("outputs")
                                .filter(|s| s.string("idname") != "NodeSocketVirtual")
                        };
                        let ordinal = outputs().position(|s| s.old() == socket.old());
                        if let Some(factor) = factor {
                            if outputs()
                                .find(|s| s.string("idname") == "NodeSocketFloat")
                                .is_some_and(|s| s.old() == socket.old())
                            {
                                return Ok(self.push(Step::Constant([factor, 0., 0., 0.])));
                            }
                        }
                        if ty == ValueType::Color {
                            let index = if factor.is_some() {
                                outputs()
                                    .filter(|s| ValueType::from_socket(*s) == ValueType::Color)
                                    .position(|s| s.old() == socket.old())
                            } else {
                                ordinal
                            };
                            if let Some(index) = index.filter(|i| *i < count) {
                                return Ok(self.push(Step::Pass {
                                    layer: "\0strip".to_owned(),
                                    pass: if index == 0 { "1" } else { "2" }.to_owned(),
                                }));
                            }
                        }
                    }
                    if ty == ValueType::Color && let Some(Some(input)) = self.previous.get(&scope) {
                        return Ok(*input);
                    }
                    return Ok(self.push(Step::Constant(ty.default_value(socket))));
                };
                let si = group
                    .list("inputs")
                    .find(|s| s.string("identifier") == oid)
                    .ok_or_else(|| node_error(group, "missing group input socket"))?;
                return self.input(parent, si, ty);
            }
            "CompositorNodeGroup" => {
                let child = self.child(scope, node)?;
                let si = group_output(self.scopes[child].tree)
                    .and_then(|out| out.list("inputs").find(|s| s.string("identifier") == oid))
                    .ok_or_else(|| node_error(node, "missing active group output socket"))?;
                return self.input(child, si, ty);
            }
            "CompositorNodeRGB" | "ShaderNodeRGB" | "CompositorNodeValue" | "ShaderNodeValue" => {
                return Ok(self.push(Step::Constant(ty.default_value(socket))));
            }
            "CompositorNodeNormal" if oid == "Normal" => {
                return Ok(self.push(Step::Constant(ty.default_value(socket))));
            }
            "CompositorNodeSceneTime" => {
                let frame = (self.scene.int("r.cfra") as f32) + self.scene.float("r.subframe");
                let value = match oid {
                    "Frame" => frame,
                    "Seconds" => {
                        let base = self.scene.float("r.frs_sec_base");
                        frame * if base > 0. { base } else { 1. }
                            / self.scene.int("r.frs_sec").max(1) as f32
                    }
                    _ => return Err(node_error(node, "unknown Scene Time output")),
                };
                return Ok(self.push(Step::Constant(pixels::scalar(value))));
            }
            "CompositorNodeSwitch" => {
                let test = self.arg(scope, node, Arg::float("Switch", (node.int("custom1") != 0) as u8 as f32))?;
                let off = Arg::color("Off|Image", [0.; 4]);
                let on = Arg::color("On|Image_001", [0.; 4]);
                if let Step::Constant(value) = self.steps[test] {
                    return self.arg(scope, node, if value[0] == 0. { off } else { on });
                }
                let off = self.arg(scope, node, off)?;
                let on = self.arg(scope, node, on)?;
                return Ok(self.push(Step::Node {
                    label: label(node),
                    kind: Kernel::Point(point::Op::Switch),
                    args: vec![test, off, on],
                }));
            }
            "CompositorNodeRLayers" => return self.render_pass(node, oid),
            "CompositorNodeCryptomatteV2" | "CompositorNodeCryptomatte" =>
                return self.cryptomatte(scope, node, oid),
            "CompositorNodeImage" => return self.image(node, oid),
            "CompositorNodeImageCoordinates" | "CompositorNodeImageInfo" => {
                use pixels::ImageDomainOutput::*;
                let output = match (idname, oid) {
                    ("CompositorNodeImageCoordinates", "Uniform") => Uniform,
                    ("CompositorNodeImageCoordinates", "Normalized") => Normalized,
                    ("CompositorNodeImageCoordinates", "Pixel") => Pixel,
                    ("CompositorNodeImageInfo", "Dimensions") => Dimensions,
                    ("CompositorNodeImageInfo", "Resolution") => Resolution,
                    ("CompositorNodeImageInfo", "Location") => Location,
                    ("CompositorNodeImageInfo", "Rotation") => Rotation,
                    ("CompositorNodeImageInfo", "Scale") => Scale,
                    _ => return Err(node_error(node, "unknown image domain output")),
                };
                let input = node
                    .list("inputs")
                    .find(|s| s.string("identifier") == "Image")
                    .ok_or_else(|| node_error(node, "missing Image input"))?;
                let Some((source, _)) = self.source(scope, input)? else {
                    return Ok(self.push(Step::Constant([0.; 4])));
                };
                return Ok(self.push(Step::Node {
                    label: label(node),
                    kind: Kernel::ImageDomain(output),
                    args: vec![source],
                }));
            }
            "CompositorNodeViewer" => return self.arg(scope, node, Arg::color("Image", BLACK)),
            _ => (),
        }
        let (kind, args) = if let Some((op, a)) = point::operation(node, oid)? {
            (Kernel::Point(op), a)
        } else if let Some((op, a)) =
            spatial::operation(node, oid, self.scene.int("r.size") as f32 * 0.01)?
        {
            (Kernel::Spatial(op), a)
        } else if idname == "CompositorNodeDenoise" {
            let st = node.follow("storage").filter(|s| s.ty() == "NodeDenoise");
            let legacy = |field, default| st.and_then(|s| s.field(field)).map_or(default, |v| v.int(""));
            (Kernel::Denoise(self.scene.int("r.compositor_denoise_final_quality")), vec![
                Arg::color("Image", WHITE), Arg::color("Albedo", WHITE),
                Arg::vector3("Normal", [0.; 3]),
                Arg::float("HDR", legacy("hdr", 1) as f32),
                Arg::menu("Prefilter", legacy("prefilter", 2) as i32),
                Arg::menu("Quality", legacy("quality", 0) as i32),
            ])
        } else if idname == "CompositorNodeDefocus" {
            let params = self.defocus(node)?;
            (Kernel::Spatial(spatial::Op::Defocus(params)), vec![
                Arg::color("Image", WHITE), Arg::float("Z|Depth", 1.),
            ])
        } else if idname == "CompositorNodeGlare" {
            let (op, a) = effects::operation(node, oid, self.scene)?;
            (Kernel::Glare(op), a)
        } else {
            return Err(node_error(
                node,
                "unsupported node type; final composite skipped",
            ));
        };
        let args = args
            .into_iter()
            .map(|a| self.arg(scope, node, a))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self.push(Step::Node {
            label: label(node),
            kind,
            args,
        }))
    }

    fn pass(&mut self, layer: String, pass: String) -> usize {
        let key = (layer, pass);
        if let Some(&i) = self.pass_steps.get(&key) {
            i
        } else {
            let i = self.push(Step::Pass {
                layer: key.0.clone(),
                pass: key.1.clone(),
            });
            self.pass_steps.insert(key, i);
            i
        }
    }

    fn extract_alpha(&mut self, node: Record<'a>, input: usize) -> usize {
        self.push(Step::Node {
            label: label(node),
            kind: Kernel::Point(point::Op::Alpha),
            args: vec![input],
        })
    }

    fn cryptomatte(&mut self, scope: usize, node: Record<'a>, oid: &str) -> Result<usize, CommandError> {
        use cryptomatte::Output;
        let output = match oid {
            "Image" => Output::Image,
            "Matte" => Output::Matte,
            "Pick" => Output::Pick,
            _ => return Err(node_error(node, "unknown Cryptomatte output")),
        };
        let st = node.follow("storage").ok_or_else(|| node_error(node, "missing Cryptomatte settings"))?;
        let image = if output == Output::Image {
            self.arg(scope, node, Arg::color("Image", [0.; 4]))?
        } else { self.push(Step::Constant([0.; 4])) };
        let mut args = vec![image];
        if node.string("idname") == "CompositorNodeCryptomatte" {
            for socket in node.list("inputs").filter(|s| s.string("identifier").starts_with("Crypto")) {
                if let Some((src, ty)) = self.source(scope, socket)? {
                    args.push(self.cast(src, ty, ValueType::Color));
                    if output == Output::Pick { break; }
                }
            }
        } else {
            if node.int("custom1") != 0 {
                return Err(node_error(node, "Cryptomatte multilayer Image source is unsupported"));
            }
            if node.ptr("id") != 0 && node.ptr("id") != self.scene.old() {
                return Err(node_error(node, "Cryptomatte from another scene is unsupported"));
            }
            let mut layers = self.scene.list("view_layers").flat_map(|layer| {
                ["CryptoObject", "CryptoMaterial", "CryptoAsset"].into_iter().enumerate()
                    .filter(move |(i, _)| layer.int("cryptomatte_flag") & (1 << i) != 0)
                    .map(move |(_, kind)| (layer, kind))
            });
            let requested = st.string("layer_name");
            let (layer, kind) = if requested.is_empty() {
                layers.next()
            } else {
                layers.find(|(layer, kind)| requested.rsplit_once('.') == Some((layer.string("name"), *kind)))
            }.ok_or_else(|| node_error(node, "selected Cryptomatte view layer and pass do not exist"))?;
            let count = if output == Output::Pick { 1 }
                else { (layer.int("cryptomatte_levels").clamp(0, 16) as usize).div_ceil(2) };
            for i in 0..count {
                args.push(self.pass(layer.string("name").to_owned(), format!("{kind}{i:02}")));
            }
        }
        if args.len() == 1 { return Err(node_error(node, "no Cryptomatte rank passes connected")); }
        let selected = if output == Output::Pick { Box::default() }
            else { cryptomatte::selection(st).into_boxed_slice() };
        Ok(self.push(Step::Node { label: label(node), kind: Kernel::Cryptomatte(output, selected), args }))
    }

    fn defocus(&self, node: Record<'a>) -> Result<spatial::Defocus, CommandError> {
        let st = node.follow("storage").ok_or_else(|| node_error(node, "missing Defocus settings"))?;
        let scene = node.follow("id").filter(|s| s.ty() == "Scene").unwrap_or(self.scene);
        let frame = self.scene.int("r.cfra");
        let camera = scene.list("markers")
            .filter(|marker| marker.int("frame") <= frame && marker.ptr("camera") != 0)
            .max_by_key(|marker| marker.int("frame"))
            .and_then(|marker| marker.follow("camera")).or_else(|| scene.follow("camera"));
        let data = camera.and_then(|c| c.follow("data")).filter(|c| c.ty() == "Camera");
        let mut distance = data.map_or(10., |c| c.float("dof.focus_distance"));
        let matrix = |object: Record<'_>| {
            let handle = self.eng.find(Kind::Object, object.id_name()).ok()?;
            let values = self.eng.get_json(handle, "matrix_world").ok()?;
            let array: [f32; 16] = serde_json::from_value(values).ok()?;
            Some(glam::Mat4::from_cols_array(&array))
        };
        if st.int("no_zbuf") == 0
            && let Some(camera_data) = data
            && let Some(focus) = camera_data.follow("dof.focus_object")
        {
            let transform = camera.and_then(matrix)
                .ok_or_else(|| node_error(node, "could not evaluate the Defocus camera"))?;
            let mut target = matrix(focus)
                .ok_or_else(|| node_error(node, "could not evaluate the Defocus focus target"))?;
            let subtarget = camera_data.string("dof.focus_subtarget");
            if !subtarget.is_empty()
                && let Some(bone) = focus.follow("pose").and_then(|pose|
                    pose.list("chanbase").find(|bone| bone.string("name") == subtarget))
            {
                target *= glam::Mat4::from_cols_array(&bone.floats::<16>("pose_mat"));
            }
            distance = transform.z_axis.truncate().normalize_or_zero()
                .dot(target.w_axis.truncate() - transform.w_axis.truncate()).abs();
        }
        Ok(spatial::Defocus {
            focal: data.map_or(0.05, |c| c.float("lens") / 1000.),
            sensor: data.map_or([0.036, 0.024], |c| [c.float("sensor_x") / 1000., c.float("sensor_y") / 1000.]),
            sensor_fit: data.map_or(1, |c| c.int("sensor_fit")),
            distance,
            blades: st.int("bktype") as i32,
            rotation: st.float("rotation"),
            fstop: st.float("fstop"),
            max: st.float("maxblur"),
            depth: st.int("no_zbuf") == 0,
            scale: st.float("scale"),
        })
    }

    fn render_pass(&mut self, node: Record<'a>, oid: &str) -> Result<usize, CommandError> {
        if node.ptr("id") != 0 && node.ptr("id") != self.scene.old() {
            return Err(node_error(node, "rendering another scene is unsupported"));
        }
        let layer = usize::try_from(node.int("custom1"))
            .ok()
            .and_then(|i| self.scene.list("view_layers").nth(i))
            .ok_or_else(|| node_error(node, "selected render layer does not exist"))?
            .string("name")
            .to_owned();
        if oid.is_empty() {
            return Err(node_error(node, "invalid render pass socket"));
        }
        let pass = match oid {
            "Alpha" | "Image" => "Combined",
            "Z" => "Depth",
            "Speed" => "Vector",
            "DiffDir" => "Diffuse Direct",
            "DiffInd" => "Diffuse Indirect",
            "DiffCol" => "Diffuse Color",
            "GlossDir" => "Glossy Direct",
            "GlossInd" => "Glossy Indirect",
            "GlossCol" => "Glossy Color",
            "TransDir" => "Transmission Direct",
            "TransInd" => "Transmission Indirect",
            "TransCol" => "Transmission Color",
            "Emit" => "Emission",
            "Env" => "Environment",
            "AO" => "Ambient Occlusion",
            "IndexOB" => "Object Index",
            "IndexMA" => "Material Index",
            _ => oid,
        };
        let i = self.pass(layer, pass.to_owned());
        Ok(if oid == "Alpha" {
            self.extract_alpha(node, i)
        } else {
            i
        })
    }

    fn image(&mut self, node: Record<'a>, oid: &str) -> Result<usize, CommandError> {
        if !matches!(oid, "Image" | "Alpha") {
            return Err(node_error(node, "unsupported Image layer/pass socket"));
        }
        let Some(image) = node.follow("id") else {
            return Ok(self.push(Step::Constant([0.; 4])));
        };
        if let Some(&i) = self.image_steps.get(&image.old()) {
            return Ok(if oid == "Alpha" {
                self.extract_alpha(node, i)
            } else {
                i
            });
        }
        if !matches!(image.int("source"), 1 | 4) {
            return Err(node_error(
                node,
                "only single-frame file and generated images are supported",
            ));
        }
        if image.int("type") == 1 {
            return Err(node_error(node, "multilayer Image files are unsupported"));
        }
        let h = self
            .eng
            .find(Kind::Image, image.id_name())
            .map_err(super::render_err)?;
        let data = self
            .eng
            .image_pixels(h)
            .map_err(|e| node_error(node, &e.to_string()))?;
        let color_space = match image.string("colorspace_settings.name") {
            "" if image.int("source") != 4 && !self.eng.image_is_float(h) => "sRGB",
            name => name,
        };
        let convert = ba_imaging::view::ColorTransform::new(color_space, "Linear Rec.709")
            .ok_or_else(|| node_error(node, &format!("unsupported image color space {color_space:?}")))?;
        let shape = Shape::new(data.width, data.height)?;
        let straight = image.int("alpha_mode") == 0;
        let opaque = image.int("alpha_mode") == 3;
        let mut pixels = Vec::with_capacity(shape.len());
        for row in data.rgba.chunks_exact(data.width as usize * 4).rev() {
            for p in row.as_chunks::<4>().0 {
                let a = if opaque { 1. } else { p[3] };
                let [r, g, b] = convert.apply([p[0], p[1], p[2]]);
                let mut rgb = [r, g, b, a];
                if straight {
                    rgb = pixels::rgb_map(rgb, |c| c * a);
                }
                pixels.push(rgb);
            }
        }
        let i = self.push(Step::Image(Data::owned(shape, pixels)));
        self.image_steps.insert(image.old(), i);
        Ok(if oid == "Alpha" {
            self.extract_alpha(node, i)
        } else {
            i
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Source([[f32; 4]; 2]);
    impl PassSource for Source {
        fn pass(&self, layer: &str, pass: &str) -> Option<&[[f32; 4]]> {
            (layer == "ViewLayer" && pass == "Combined").then_some(self.0.as_slice())
        }
    }

    #[test]
    fn default_scene_has_no_active_compositor() {
        assert!(plan(&NativeEngine::new().unwrap()).unwrap().is_none());
    }

    #[test]
    fn mix_modes_preserve_background_alpha_and_legacy_clamp() {
        let shape = Shape { w: 1, h: 1 };
        let a = Data::Constant([0.25, 0.6, 0.8, 0.9]);
        let b = Data::Constant([0.75, 0.2, 0.5, 0.5]);
        let f = Data::Constant([1.; 4]);
        for mode in 0..=18 {
            let op = point::Op::Mix {
                mode, use_alpha: false, clamp_factor: true, clamp_result: false,
            };
            let p = op.apply(&[a.clone(), b.clone(), f.clone()]).unwrap().pixel(shape, 0, 0);
            assert!(p.iter().all(|v| v.is_finite()), "mix mode {mode}: {p:?}");
            assert_eq!(p[3], 0.9);
            if let Some(r) = match mode { 1 => Some(1.), 2 => Some(0.1875), 5 => Some(0.8125), _ => None } {
                assert_eq!(p[0], r, "mix mode {mode}");
            }
        }
        let high = Data::Constant([0.8, 0.8, 0.8, 0.5]);
        for (clamp_result, expected) in [(true, 1.), (false, 1.2)] {
            let op = point::Op::Mix { mode: 1, use_alpha: true, clamp_factor: true, clamp_result };
            let p = op.apply(&[high.clone(), high.clone(), f.clone()]).unwrap().pixel(shape, 0, 0);
            assert!((p[0] - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn alpha_over_association_and_coverage() {
        let shape = Shape { w: 1, h: 1 };
        for (bg, mode, straight, expected) in [
            ([0.2, 0.4, 0.6, 1.], 0., 0., [0.9, 0.4, 0.3, 1.]),
            ([0.2, 0.4, 0.6, 1.], 0., 1., [0.5, 0.3, 0.3, 1.]),
            ([0.1, 0.1, 0.1, 0.25], 1., 1., [0.5, 0.2, 0.1, 0.75]),
            ([0.1, 0.1, 0.1, 0.25], 2., 1., [0.4, 0.1, 0., 0.5]),
        ] {
            let p = point::Op::Over.apply(&[
                Data::Constant(bg), Data::Constant([0.8, 0.2, 0., 0.5]), Data::Constant([1.; 4]),
                Data::Constant([mode; 4]), Data::Constant([straight; 4]),
            ]).unwrap().pixel(shape, 0, 0);
            assert!(p.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-6), "{p:?}");
        }
    }

    #[test]
    fn point_color_transfers_preserve_association_and_alpha() {
        let shape = Shape { w: 1, h: 1 };
        let source = Data::Constant([0.25, 0.5, -0.5, 0.5]);
        let alpha_convert = |source, mode| point::Op::AlphaConvert
            .apply(&[source, Data::Constant([mode; 4])]).unwrap();
        let premul = alpha_convert(source.clone(), 0.);
        assert_eq!(premul.pixel(shape, 0, 0), [0.125, 0.25, -0.25, 0.5]);
        assert_eq!(alpha_convert(premul, 1.).pixel(shape, 0, 0), source.pixel(shape, 0, 0));
        let gamma = point::Op::Gamma.apply(&[source, Data::Constant([2.; 4])]).unwrap();
        assert_eq!(gamma.pixel(shape, 0, 0), [0.0625, 0.25, -0.5, 0.5]);
        let transparent = Data::Constant([0.25, 0.5, -0.5, 0.]);
        assert_eq!(alpha_convert(transparent, 1.).pixel(shape, 0, 0), [0.25, 0.5, -0.5, 0.]);
    }

    #[test]
    fn legacy_crop_uses_image_dimensions_and_preserves_alpha_crop_canvas() {
        let shape = Shape { w: 8, h: 4 };
        let plane = pixels::frame_pixels(shape, |x, y| [x as f32, y as f32, 0., 1.]);
        let args = |alpha| [
            Data::Borrowed(shape, &plane),
            Data::Constant([0.25; 4]), Data::Constant([0.25; 4]),
            Data::Constant([0.5; 4]), Data::Constant([0.5; 4]),
            Data::Constant([alpha; 4]),
        ];
        let trim = spatial::Op::Crop(true).apply(&args(0.), shape).unwrap();
        let expected = Shape { w: 4, h: 2 };
        assert_eq!(trim.shape(), Some(expected));
        assert_eq!(trim.pixel(expected, 0, 0), [2., 1., 0., 1.]);
        assert_eq!(trim.pixel(expected, 3, 1), [5., 2., 0., 1.]);

        let alpha = spatial::Op::Crop(true).apply(&args(1.), shape).unwrap();
        assert_eq!(alpha.shape(), Some(shape));
        assert_eq!(alpha.pixel(shape, 2, 1), [2., 1., 0., 1.]);
        assert_eq!(alpha.pixel(shape, 1, 1), [0.; 4]);
        assert_eq!(alpha.pixel(shape, 2, 3), [0.; 4]);
    }

    #[test]
    fn non_square_impulse_spreads_in_blur_glare_and_defocus() {
        let shape = Shape { w: 48, h: 32 };
        let (x, y) = (shape.w / 2, shape.h / 2);
        let mut image = vec![[0.; 4]; shape.len()];
        image[y * shape.w + x] = [20., 10., 5., 1.];
        let src = Data::Borrowed(shape, &image);
        let d = |x| Data::Constant([x; 4]);
        for filter in 0..8 {
            let out = spatial::Op::Blur.apply(&[
                src.clone(), Data::Constant([12., 12., 0., 0.]), d(filter as f32), d(0.), d(1.),
            ], shape).unwrap();
            assert_eq!(out.shape(), Some(shape));
            assert!(out.pixel(shape, x, y)[0] < 20. && out.pixel(shape, x + 2, y)[0] > 0., "blur {filter}");
        }
        let out = spatial::Op::Blur.apply(&[
            Data::owned(shape, vec![[0.42, 0.42, 0.42, 1.]; shape.len()]),
            Data::Constant([18., 18., 0., 0.]), d(7.), d(0.), d(1.),
        ], shape).unwrap();
        assert!((out.pixel(shape, x, y)[0] - 0.42).abs() < 1e-3);

        for (mode, diagonal) in [(0., 0.), (0., 1.), (1., 0.), (2., 0.), (3., 0.), (4., 0.)] {
            let args = [src.clone(), d(mode), d(0.), d(1.), d(0.1), d(0.), d(10.), d(1.),
                d(1.), d(1.), d(0.5), d(4.), d(0.), d(3.), d(0.9), d(0.25), d(diagonal)];
            let highlights = effects::glare(&args, effects::Output::Highlights).unwrap();
            let glare = effects::glare(&args, effects::Output::Glare).unwrap();
            let blended = effects::glare(&args, effects::Output::Image).unwrap();
            let h = highlights.pixel(shape, x, y);
            let p = blended.pixel(shape, x, y);
            assert_eq!(glare.shape(), Some(shape));
            assert_eq!(p[3], 1.);
            assert!(h[0] > 0. && h[0] < 20.);
            assert!((p[0] - 20. - glare.pixel(shape, x, y)[0]).abs() < 1e-5, "glare {mode}");
        }

        let df = spatial::Op::Defocus(spatial::Defocus {
            focal: 50., sensor: [36., 24.], sensor_fit: 0, distance: 10.,
            blades: 0, rotation: 0., fstop: 2.8, max: 8., depth: false, scale: 1.,
        });
        let out = df.apply(&[src, d(4.)], shape).unwrap();
        assert!(out.pixel(shape, x, y)[0] < 20. && out.pixel(shape, x + 2, y)[0] > 0.);
    }

    #[test]
    fn blender_compositor_reference_psnr() {
        let Some(dir) = std::env::var_os("BA_COMP_PARITY_DIR").map(std::path::PathBuf::from) else {
            return;
        };
        fn plane(path: &std::path::Path) -> FloatImage {
            use exr::prelude::{ReadChannels, ReadLayers};
            let img = exr::prelude::read().no_deep_data().largest_resolution_level()
                .all_channels().first_valid_layer().all_attributes().from_file(path).unwrap();
            let [w, h] = [img.layer_data.size.x(), img.layer_data.size.y()];
            let mut pixels = vec![[0., 0., 0., 1.]; w * h];
            for ch in &img.layer_data.channel_data.list {
                let name = ch.name.to_string();
                match name.rsplit('.').next().unwrap() {
                    "V" | "Y" | "Z" => for (p, v) in pixels.iter_mut().zip(ch.sample_data.values_as_f32()) {
                        p[..3].fill(v);
                    },
                    name => if let Some(channel) = ["R", "G", "B", "A"].iter().position(|&c| c == name) {
                        for (p, v) in pixels.iter_mut().zip(ch.sample_data.values_as_f32()) {
                            p[channel] = v;
                        }
                    },
                }
            }
            FloatImage { width: w as u32, height: h as u32, pixels }
        }
        struct FixturePasses(HashMap<(String, String), FloatImage>);
        impl PassSource for FixturePasses {
            fn pass(&self, layer: &str, pass: &str) -> Option<&[[f32; 4]]> {
                self.0.iter().find(|((l, p), _)| l == layer && p == pass).map(|(_, p)| p.pixels.as_slice())
            }
        }
        let mut cases = 0;
        let mut failures = Vec::new();
        for file in std::fs::read_dir(&dir).unwrap() {
            let file = file.unwrap().path();
            if file.extension().and_then(|s| s.to_str()) != Some("blend") {
                continue;
            }
            cases += 1;
            let name = file.file_stem().unwrap().to_str().unwrap();
            let expected = plane(&dir.join(format!("{name}_ref.exr")));
            let p = plan(&NativeEngine::open(&file).unwrap()).unwrap().unwrap();
            let src = FixturePasses(p.required_passes().iter().filter_map(|(layer, pass)| {
                let name = if pass == "Combined" { format!("{name}_in.exr") } else { format!("{name}_{pass}.exr") };
                let path = dir.join(name);
                path.is_file().then(|| ((layer.clone(), pass.clone()), plane(&path)))
            }).collect());
            let out = p.apply(&src, expected.width, expected.height).unwrap();
            assert_eq!(out.pixels.len(), expected.pixels.len(), "{name}");
            let mut squared = 0.;
            let mut peak: f64 = 1.;
            for (&a, &b) in out.pixels.as_flattened().iter().zip(expected.pixels.as_flattened()) {
                squared += (f64::from(a) - f64::from(b)).powi(2);
                peak = peak.max(f64::from(b).abs());
            }
            let psnr = 10. * (peak.powi(2) * (out.pixels.len() * 4) as f64 / squared).log10();
            eprintln!("{name}: {psnr:.2} dB");
            if psnr.is_nan() || psnr < 45. { failures.push(format!("{name}: {psnr:.2} dB")); }
        }
        assert!(cases > 0, "no .blend fixtures in {}", dir.display());
        assert!(failures.is_empty(), "below 45 dB: {failures:?}");
    }

    #[test]
    fn spatial_mask_and_levels_keep_dimensions_and_bounds() {
        let shape = Shape { w: 17, h: 17 };
        let plane = pixels::frame_pixels(shape, |x, _| [x as f32 / 16., 0., 0., 1.]);
        let image = Data::Borrowed(shape, &plane);
        let d = |x| Data::Constant([x; 4]);
        for (statistic, value) in [(0, 0.5), (1, (3. / 32f32).sqrt()), (2, 0.), (3, 1.)] {
            let out = spatial::Op::Levels(statistic).apply(&[image.clone(), d(2.)], shape).unwrap();
            assert!((out.scalar("levels").unwrap() - value).abs() < 1e-6);
        }
        let normalized = spatial::Op::Normalize.apply(&[image], shape).unwrap();
        assert_eq!(normalized.pixel(shape, 0, 0)[0], 0.);
        assert_eq!(normalized.pixel(shape, 16, 0)[0], 1.);
        let mask = spatial::Op::Mask(false).apply(&[d(0.), d(1.), d(0.5), d(0.5), d(0.), d(0.)], shape).unwrap();
        assert_eq!(mask.pixel(shape, 8, 8)[0], 1.);
        assert_eq!(mask.pixel(shape, 0, 0)[0], 0.);
        for mode in 0..4 {
            let out = spatial::Op::Dilate.apply(&[mask.clone(), d(2.), d(mode as f32), d(1.), d(0.)], shape).unwrap();
            assert!(out.pixel(shape, 12, 8)[0] > 0., "dilate {mode}");
            assert_eq!(out.pixel(shape, 0, 0)[0], 0.);
        }
    }

    #[test]
    fn multi_node_fixture_can_measure_1080p_latency() {
        let (w, h) = if std::env::var_os("BA_COMP_BENCH_1080P").is_some() { (1920, 1080) } else { (48, 32) };
        let shape = Shape::new(w, h).unwrap();
        let base = pixels::frame_pixels(shape, |x, _| [x as f32 / (w - 1) as f32, 0.25, 0.125, 1.]);
        let source = Step::Image(Data::owned(shape, base));
        let constant = |p| Step::Constant([p; 4]);
        let node = |label: &str, kind, args| Step::Node { label: label.into(), kind, args };
        let plan = Plan {
            steps: vec![
                source, constant(1.), constant(0.), constant(7.),
                Step::Constant([6., 6., 0., 0.]),
                node("Exposure", Kernel::Point(point::Op::Exposure), vec![0, 1]),
                node("Blur", Kernel::Spatial(spatial::Op::Blur), vec![5, 4, 3, 2, 1]),
                node("Gamma", Kernel::Point(point::Op::Gamma), vec![6, 1]),
            ],
            output: Some(7), sinks: Vec::new(), warnings: Vec::new(), passes: BTreeSet::new(),
        };
        let started = std::time::Instant::now();
        let result = plan.apply(&Source([[0.; 4]; 2]), w, h).unwrap();
        eprintln!("{w}×{h} compositor pipeline: {:?}", started.elapsed());
        let mid = result.pixels[shape.len() / 2 + shape.w / 2];
        assert!((mid[1] - 0.5).abs() < 1e-4 && (mid[3] - 1.).abs() < 1e-4, "{mid:?}");
    }

    #[test]
    fn parity_render_active_compositor_exposure_and_bypass() {
        let mut e = NativeEngine::new().unwrap();
        let scene = e.active_scene().unwrap();
        let tree = e
            .create_node_group("Exposure Composite", "CompositorNodeTree")
            .unwrap();
        e.set_ptr(scene, "compositing_node_group", Some(tree))
            .unwrap();
        e.set_bool(scene, "render.use_compositing", true).unwrap();
        let (id, ..) = e
            .tree_interface_new_socket(tree, "Image", "OUTPUT", "NodeSocketColor", "")
            .unwrap();
        let out = e
            .create_node_at(tree, "NodeGroupOutput", "Composite", [0.; 2])
            .unwrap();
        let out_img = e
            .create_input_socket(out, "NodeSocketColor", &id, "Image")
            .unwrap();
        let rl = e
            .create_node_at(tree, "CompositorNodeRLayers", "Render Layers", [0.; 2])
            .unwrap();
        let rl_img = e
            .create_output_socket(rl, "NodeSocketColor", "Image", "Image")
            .unwrap();
        let exposure = e
            .create_node_at(tree, "CompositorNodeExposure", "Exposure", [0.; 2])
            .unwrap();
        let input = e
            .create_input_socket(exposure, "NodeSocketColor", "Image", "Image")
            .unwrap();
        let ev = e
            .create_input_socket(exposure, "NodeSocketFloat", "Exposure", "Exposure")
            .unwrap();
        let output = e
            .create_output_socket(exposure, "NodeSocketColor", "Image", "Image")
            .unwrap();
        e.set_socket_float(ev, -4.).unwrap();
        e.create_link(tree, rl, rl_img, exposure, input).unwrap();
        e.create_link(tree, exposure, output, out, out_img).unwrap();
        let source = Source([[4., 2., 1., 0.25], [0.; 4]]);
        let p = plan(&e).unwrap().unwrap();
        assert_eq!(
            p.required_passes(),
            &BTreeSet::from([("ViewLayer".into(), "Combined".into())])
        );
        assert_eq!(
            p.apply(&source, 2, 1).unwrap().pixels,
            [[0.25, 0.125, 0.0625, 0.25], [0.; 4]]
        );
        e.set_bool(exposure, "mute", true).unwrap();
        assert_eq!(
            plan(&e)
                .unwrap()
                .unwrap()
                .apply(&source, 2, 1)
                .unwrap()
                .pixels,
            source.0
        );
        e.set_bool(scene, "render.use_compositing", false).unwrap();
        assert!(plan(&e).unwrap().is_none());
    }

    #[test]
    fn parity_render_image_domain_coordinates_and_info() {
        let mut e = NativeEngine::new().unwrap();
        let scene = e.active_scene().unwrap();
        let tree = e
            .create_node_group("Image Domain", "CompositorNodeTree")
            .unwrap();
        e.set_ptr(scene, "compositing_node_group", Some(tree))
            .unwrap();
        e.set_bool(scene, "render.use_compositing", true).unwrap();
        let (id, ..) = e
            .tree_interface_new_socket(tree, "Image", "OUTPUT", "NodeSocketColor", "")
            .unwrap();
        let out = e.create_node(tree, "NodeGroupOutput", "Output").unwrap();
        let target = e
            .create_input_socket(out, "NodeSocketColor", &id, "Image")
            .unwrap();
        let image = e.create(Kind::Image, "Domain Fixture").unwrap();
        e.set_image_generated_meta(image, 4, 2, [1.; 4], true, true)
            .unwrap();
        let source = e.create_node(tree, "CompositorNodeImage", "Image").unwrap();
        e.set_ptr(source, "image", Some(image)).unwrap();
        let image_out = e
            .create_output_socket(source, "NodeSocketColor", "Image", "Image")
            .unwrap();
        let transform = e
            .create_node(tree, "CompositorNodeTransform", "Transform")
            .unwrap();
        let transform_in = e
            .create_input_socket(transform, "NodeSocketColor", "Image", "Image")
            .unwrap();
        let transform_out = e
            .create_output_socket(transform, "NodeSocketColor", "Image", "Image")
            .unwrap();
        for (id, val) in [
            ("X", 1.),
            ("Y", -0.5),
            ("Angle", std::f32::consts::FRAC_PI_2),
            ("Scale", 2.),
        ] {
            let socket = e
                .create_input_socket(transform, "NodeSocketFloat", id, id)
                .unwrap();
            e.set_socket_float(socket, val).unwrap();
        }
        e.create_link(tree, source, image_out, transform, transform_in)
            .unwrap();
        let coords = e
            .create_node(tree, "CompositorNodeImageCoordinates", "Coordinates")
            .unwrap();
        let coords_in = e
            .create_input_socket(coords, "NodeSocketColor", "Image", "Image")
            .unwrap();
        e.create_link(tree, source, image_out, coords, coords_in)
            .unwrap();
        let info = e
            .create_node(tree, "CompositorNodeImageInfo", "Info")
            .unwrap();
        let info_in = e
            .create_input_socket(info, "NodeSocketColor", "Image", "Image")
            .unwrap();
        e.create_link(tree, transform, transform_out, info, info_in)
            .unwrap();
        let src = Source([[0.; 4]; 2]);
        let mut render = |node, ty, name| {
            let socket = e.create_output_socket(node, ty, name, name).unwrap();
            let link = e.create_link(tree, node, socket, out, target).unwrap();
            let pixels = plan(&e).unwrap().unwrap().apply(&src, 4, 4).unwrap().pixels;
            e.remove_link(tree, link).unwrap();
            pixels
        };
        // Stock Blender samples the two data rows in the middle of the 4×4 frame.
        for (socket, ty, top_left, bottom_right) in [
            (
                "Uniform",
                "NodeSocketVector2D",
                [-0.75, 0.25, 0., 1.],
                [0.75, -0.25, 0., 1.],
            ),
            (
                "Normalized",
                "NodeSocketVector2D",
                [0.125, 0.75, 0., 1.],
                [0.875, 0.25, 0., 1.],
            ),
            (
                "Pixel",
                "NodeSocketIntVector2D",
                [0., 1., 0., 1.],
                [3., 0., 0., 1.],
            ),
        ] {
            let pixels = render(coords, ty, socket);
            assert_eq!(&pixels[..4], &[[0.; 4]; 4], "{socket}");
            assert_eq!(pixels[4], top_left, "{socket}");
            assert_eq!(pixels[11], bottom_right, "{socket}");
            assert_eq!(&pixels[12..], &[[0.; 4]; 4], "{socket}");
        }
        let angle = std::f32::consts::FRAC_PI_2;
        for (socket, ty, expected) in [
            ("Dimensions", "NodeSocketIntVector2D", [6., 8., 0., 1.]),
            ("Resolution", "NodeSocketIntVector2D", [4., 2., 0., 1.]),
            ("Location", "NodeSocketVector2D", [1., -0.5, 0., 1.]),
            ("Rotation", "NodeSocketFloat", [angle, angle, angle, 1.]),
            ("Scale", "NodeSocketVector2D", [2., 2., 0., 1.]),
        ] {
            assert_eq!(render(info, ty, socket), vec![expected; 16], "{socket}");
        }
    }

    #[test]
    fn parity_render_nested_active_output_and_cycle() {
        let mut e = NativeEngine::new().unwrap();
        let scene = e.active_scene().unwrap();
        let tree = e
            .create_node_group("Composite", "CompositorNodeTree")
            .unwrap();
        let child = e.create_node_group("Nested", "CompositorNodeTree").unwrap();
        e.set_ptr(scene, "compositing_node_group", Some(tree))
            .unwrap();
        e.set_bool(scene, "render.use_compositing", true).unwrap();

        let (id, ..) = e
            .tree_interface_new_socket(tree, "Image", "OUTPUT", "NodeSocketColor", "")
            .unwrap();
        let inactive = e.create_node(tree, "NodeGroupOutput", "Inactive").unwrap();
        e.create_input_socket(inactive, "NodeSocketColor", &id, "Image")
            .unwrap();
        let active = e.create_node(tree, "NodeGroupOutput", "Active").unwrap();
        let image = e
            .create_input_socket(active, "NodeSocketColor", &id, "Image")
            .unwrap();
        e.set_bool(active, "is_active_output", true).unwrap();

        let (src, ..) = e
            .tree_interface_new_socket(child, "Source", "INPUT", "NodeSocketColor", "")
            .unwrap();
        let (dst, ..) = e
            .tree_interface_new_socket(child, "Result", "OUTPUT", "NodeSocketColor", "")
            .unwrap();
        let gin = e
            .create_node(child, "NodeGroupInput", "Group Input")
            .unwrap();
        let input = e
            .create_output_socket(gin, "NodeSocketColor", &src, "Source")
            .unwrap();
        let gout = e
            .create_node(child, "NodeGroupOutput", "Group Output")
            .unwrap();
        let output = e
            .create_input_socket(gout, "NodeSocketColor", &dst, "Result")
            .unwrap();
        e.create_link(child, gin, input, gout, output).unwrap();

        let instance = e
            .create_node(tree, "CompositorNodeGroup", "Nested")
            .unwrap();
        e.set_ptr(instance, "node_tree", Some(child)).unwrap();
        let inst_in = e.find_socket(instance, &src).unwrap();
        let inst_out = e.find_socket(instance, &dst).unwrap();
        e.set_socket_color(inst_in, [0.125, 0.25, 0.5, 1.]).unwrap();
        e.create_link(tree, instance, inst_out, active, image)
            .unwrap();
        let source = Source([[0.; 4]; 2]);
        assert_eq!(
            plan(&e)
                .unwrap()
                .unwrap()
                .apply(&source, 2, 1)
                .unwrap()
                .pixels,
            [[0.125, 0.25, 0.5, 1.]; 2]
        );

        e.create_link(tree, instance, inst_out, instance, inst_in)
            .unwrap();
        let Err(err) = plan(&e) else {
            panic!("reachable cycle produced a plan");
        };
        assert!(err.message.contains("cycle"), "{err}");
    }

    #[test]
    fn parity_render_reachable_unsupported_node_aborts_plan() {
        let mut e = NativeEngine::new().unwrap();
        let scene = e.active_scene().unwrap();
        let tree = e
            .create_node_group("Unsupported Composite", "CompositorNodeTree")
            .unwrap();
        e.set_ptr(scene, "compositing_node_group", Some(tree))
            .unwrap();
        e.set_bool(scene, "render.use_compositing", true).unwrap();
        let (id, ..) = e
            .tree_interface_new_socket(tree, "Image", "OUTPUT", "NodeSocketColor", "")
            .unwrap();
        let out = e
            .create_node_at(tree, "NodeGroupOutput", "Composite", [0.; 2])
            .unwrap();
        let input = e
            .create_input_socket(out, "NodeSocketColor", &id, "Image")
            .unwrap();
        let node = e
            .create_node_at(
                tree,
                "CompositorNodeKuwahara",
                "Unsupported Kuwahara",
                [0.; 2],
            )
            .unwrap();
        let output = e
            .create_output_socket(node, "NodeSocketColor", "Image", "Image")
            .unwrap();
        assert!(plan(&e).unwrap().is_some());
        e.create_link(tree, node, output, out, input).unwrap();
        let Err(err) = plan(&e) else {
            panic!("unsupported reachable node produced a plan");
        };
        let message = err.to_string();
        assert!(
            message.contains("Unsupported Kuwahara")
                && message.contains("CompositorNodeKuwahara"),
            "{message}"
        );
    }
}
