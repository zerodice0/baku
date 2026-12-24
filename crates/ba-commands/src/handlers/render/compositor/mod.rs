//! Compile the active compositor output before requesting render passes.

mod effects;
mod pixels;
mod point;
pub(super) use point::Curve;
mod spatial;

use std::collections::{BTreeSet, HashMap, HashSet};

use ba_blend::Value as Record;
use ba_core::dom::{Kind, NativeEngine};
use ba_protocol::{CommandError, ErrorCode};
use pixels::{Data, Pixel, Shape, ValueType};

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
    output: usize,
    passes: BTreeSet<(String, String)>,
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
    ImageDomain(pixels::ImageDomainOutput),
}

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::InvalidState, message)
}

impl Plan {
    pub fn required_passes(&self) -> &BTreeSet<(String, String)> {
        &self.passes
    }

    pub fn apply(
        &self,
        inputs: &dyn PassSource,
        width: u32,
        height: u32,
    ) -> Result<FloatImage, CommandError> {
        let frame = Shape::new(width, height)?;
        let mut remaining = vec![0usize; self.steps.len()];
        remaining[self.output] = 1;
        for step in &self.steps {
            match step {
                Step::Cast(i, ..) => remaining[*i] += 1,
                Step::Node { args, .. } => args.iter().for_each(|&i| remaining[i] += 1),
                _ => (),
            }
        }
        let mut cache: Vec<Option<Data<'_>>> = Vec::with_capacity(self.steps.len());
        for step in &self.steps {
            let mut take = |i: usize| {
                remaining[i] -= 1;
                if remaining[i] == 0 {
                    cache[i].take().expect("compiled dependency")
                } else {
                    cache[i].as_ref().expect("compiled dependency").clone()
                }
            };
            let data = match step {
                Step::Constant(v) => Data::Constant(*v),
                Step::Cast(i, from, to) => take(*i).map_domain(|p| from.convert(*to, p)),
                Step::Image(img) => img.clone(),
                Step::Pass { layer, pass } => {
                    let plane = inputs.pass(layer, pass).ok_or_else(|| {
                        invalid(format!("render pass {layer:?}/{pass:?} is unavailable"))
                    })?;
                    if plane.len() != frame.len() {
                        return Err(invalid(format!(
                            "render pass {layer:?}/{pass:?} has the wrong size"
                        )));
                    }
                    Data::Borrowed(frame, plane)
                }
                Step::Node { label, kind, args } => {
                    let args: Vec<_> = args.iter().map(|&i| take(i)).collect();
                    let result = match kind {
                        Kernel::Point(op) => op.apply(&args),
                        Kernel::Spatial(op) => op.apply(&args, frame),
                        Kernel::Glare(output) => effects::glare(&args, *output),
                        Kernel::ImageDomain(output) => Ok(args[0].image_domain(*output)),
                    };
                    result.map_err(|err| invalid(format!("{label}: {err}")))?
                }
            };
            cache.push(Some(data));
        }
        Ok(FloatImage {
            width,
            height,
            pixels: cache[self.output]
                .take()
                .expect("compiled output")
                .into_frame(frame),
        })
    }
}

const NODE_ACTIVE_OUTPUT: i64 = 1 << 6;
const NODE_MUTED: i64 = 1 << 9;
const LINK_MUTED: i64 = 1 << 4;
const SOCKET_UNAVAILABLE: i64 = 1 << 3;

pub fn plan(eng: &NativeEngine) -> Result<Option<Plan>, CommandError> {
    let scene = eng
        .active_scene()
        .and_then(|h| eng.value(h))
        .map_err(super::render_err)?;
    if scene.int("r.scemode") & (1 << 6) == 0 {
        return Ok(None);
    }
    let Some(tree) = scene
        .follow("compositing_node_group")
        .or_else(|| scene.follow("nodetree"))
    else {
        return Ok(None);
    };
    // Blender uses the first output interface socket as the final result.
    let Some(node) = group_output(tree).or_else(|| {
        // Legacy embedded trees had a Composite node rather than a group interface.
        active_output(tree, "CompositorNodeComposite")
    }) else {
        return Ok(None);
    };
    let Some(socket) = node
        .list("inputs")
        .find(|s| s.string("idname") != "NodeSocketVirtual")
    else {
        return Ok(None);
    };
    compile(eng, scene, tree, socket, None).map(Some)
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
    let mut compiler = Compiler {
        eng,
        scene,
        strip,
        scopes: vec![Scope::new(tree, None)],
        children: HashMap::new(),
        memo: HashMap::new(),
        visiting: HashSet::new(),
        passes: BTreeSet::new(),
        pass_steps: HashMap::new(),
        image_steps: HashMap::new(),
        steps: Vec::new(),
    };
    let output = compiler.input(0, socket, ValueType::Color)?;
    Ok(Plan {
        steps: compiler.steps,
        output,
        passes: compiler.passes,
    })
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
    passes: BTreeSet<(String, String)>,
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
        let socket = node.list("inputs").find(|s| {
            let id = s.string("identifier");
            arg.ids.split('|').any(|name| id == name)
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
        let result = self.lower(scope, node, socket)?;
        self.visiting.remove(&key);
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
                    return Ok(self.push(Step::Constant(ty.default_value(socket))));
                };
                let si = group
                    .list("inputs")
                    .find(|s| s.string("identifier") == oid)
                    .ok_or_else(|| node_error(group, "missing group input socket"))?;
                return self.input(parent, si, ty);
            }
            "CompositorNodeGroup" => {
                let tree = node
                    .follow("id")
                    .filter(|t| t.ty() == "bNodeTree" && t.int("type") == 1)
                    .ok_or_else(|| node_error(node, "missing compositor group"))?;
                let mut ancestor = Some(scope);
                while let Some(i) = ancestor {
                    if self.scopes[i].tree.old() == tree.old() {
                        return Err(node_error(node, "recursive node group"));
                    }
                    ancestor = self.scopes[i].parent.map(|(i, _)| i);
                }
                let child = if let Some(&i) = self.children.get(&(scope, node.old())) {
                    i
                } else {
                    let i = self.scopes.len();
                    self.scopes.push(Scope::new(tree, Some((scope, node))));
                    self.children.insert((scope, node.old()), i);
                    i
                };
                let si = group_output(tree)
                    .and_then(|out| out.list("inputs").find(|s| s.string("identifier") == oid))
                    .ok_or_else(|| node_error(node, "missing active group output socket"))?;
                return self.input(child, si, ty);
            }
            "CompositorNodeRGB" | "CompositorNodeValue" | "ShaderNodeValue" => {
                return Ok(self.push(Step::Constant(ty.default_value(socket))));
            }
            "CompositorNodeRLayers" => return self.render_pass(node, oid),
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
        } else if idname == "CompositorNodeGlare" {
            let (op, a) = effects::operation(node, oid)?;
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
            self.passes.insert(key.clone());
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
        let color_space = image.string("colorspace_settings.name");
        let srgb = match color_space {
            "sRGB" => true,
            "" => image.int("source") != 4 && !self.eng.image_is_float(h),
            "Linear" | "Linear Rec.709" | "Non-Color" | "Raw" => false,
            _ => {
                return Err(node_error(
                    node,
                    &format!("unsupported image color space {color_space:?}"),
                ));
            }
        };
        let shape = Shape::new(data.width, data.height)?;
        let straight = image.int("alpha_mode") == 0;
        let opaque = image.int("alpha_mode") == 3;
        let mut pixels = Vec::with_capacity(shape.len());
        for row in data.rgba.chunks_exact(data.width as usize * 4).rev() {
            for p in row.as_chunks::<4>().0 {
                let a = if opaque { 1. } else { p[3] };
                let mut rgb = [p[0], p[1], p[2], a];
                if srgb {
                    rgb = pixels::rgb_map(rgb, pixels::srgb_to_linear);
                }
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
                "CompositorNodeBokehBlur",
                "Unsupported Bokeh",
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
            message.contains("Unsupported Bokeh") && message.contains("CompositorNodeBokehBlur"),
            "{message}"
        );
    }
}
