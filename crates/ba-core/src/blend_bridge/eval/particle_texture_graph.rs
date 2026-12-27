//! Legacy texture links are sampled on demand, at the coordinates requested by
//! their consumer. At, Rotate, Scale and Translate can sample the same link at
//! different coordinates; evaluating the tree once in topological order is wrong.
use super::{Kind, Texture, ValueAt, image_pixels};
use crate::blend_bridge::{eval::nodes_mesh::{math, gn_textures::{hsv_to_rgb, mix_color, rgb_to_hsv}}, ramp::Evaluator};
use ba_blend::{Value, hair::{apidata::{Musgrave, distorted_noise, random_texture_value, texture_random, voronoi_texture},
    curve::{Curve, read_channel}}, material::{ColorRamp, NodeTree, SocketValue}};
use glam::{Quat, Vec3};
use std::{collections::HashMap, path::Path};

#[derive(Clone, Copy)]
enum Sample { Float(f32), Vector(Vec3), Color([f32; 4]) }

impl Sample {
    fn first(self) -> f32 { match self { Self::Float(x) => x, Self::Vector(v) => v.x, Self::Color(c) => c[0] } }
    fn vector(self) -> Vec3 { match self { Self::Float(x) => Vec3::splat(x), Self::Vector(v) => v, Self::Color([r,g,b,_]) => Vec3::new(r,g,b) } }
    fn color(self) -> [f32; 4] {
        match self {
            Self::Float(x) => [x,x,x,1.0],
            Self::Vector(v) => (v * 0.5 + Vec3::splat(0.5)).extend(1.0).to_array(),
            Self::Color(c) => c,
        }
    }
}

struct Input { id: String, link: Option<(usize, usize)>, default: Sample }
struct Node { old: u64, op: Op, inputs: Vec<Input>, outputs: Vec<String>, a: i64, b: i64, c: f32, d: f32 }

enum Op {
    At, Bricks, Checker, Color(bool), Coordinates, Curves(Box<[Curve; 4]>), Time(Box<Curve>), Distance,
    Group(Box<Graph>), GroupInput, GroupOutput, Hue, Image(Option<image::RgbaImage>), Invert, Math,
    Mix, Output, Luma, Rotate, Scale, Nested(Option<Box<Texture>>), Translate, Normal, Ramp(Box<Evaluator>), Viewer,
    Reroute, Comment, Proc(Procedural, bool),
}

#[derive(Clone, Copy)]
enum Procedural {
    Blend(bool), Clouds(i32, bool, bool), Magic, Marble(i32, bool, i64), Stucci(i32, bool), Wood(i32, bool, i64),
    Distorted(i64,i64), Musgrave(Musgrave), Noise, Voronoi { metric:i64, exponent:f32, mode:i64, factors:[f32;3] },
}

pub(super) struct Graph { nodes: Vec<Node>, group_output: Option<usize>, outputs: Vec<(i64, usize)> }
struct Parent<'a> { graph: &'a Graph, node: usize, parent: Option<&'a Parent<'a>> }

fn project_hsl(rgb: [f32; 3]) -> [f32; 3] {
    let [h, _, max] = rgb_to_hsv(rgb);
    let min = rgb[0].min(rgb[1]).min(rgb[2]);
    let light = (min + max) * 0.5;
    let chroma = max - min;
    let denom = 1.0 - (2.0 * light - 1.0).abs();
    [h, if denom == 0.0 { 0.0 } else { chroma / denom }, light]
}

fn hsl_rgb([h,s,l]: [f32;3]) -> [f32;3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let rgb = hsv_to_rgb([h, 1.0, c]);
    rgb.map(|v| v + l - c * 0.5)
}

impl Graph {
    pub(super) fn compile(raw: Value<'_>, dir: Option<&Path>, active: &mut Vec<u64>) -> Option<Self> {
        if active.len() >= 64 || active.contains(&raw.old()) { return None; }
        active.push(raw.old());
        let compiled = Self::read(raw, dir, active);
        active.pop();
        compiled
    }

    fn read(raw: Value<'_>, dir: Option<&Path>, active: &mut Vec<u64>) -> Option<Self> {
        let tree = NodeTree::from_value(raw);
        let addresses: HashMap<_, _> = tree.nodes.iter().enumerate().map(|(i,n)| (n.old, i)).collect();
        let incoming: HashMap<_, _> = tree.links.iter().filter(|l| !l.muted).filter_map(|link| {
            let (from, to) = (*addresses.get(&link.from_node)?, *addresses.get(&link.to_node)?);
            let source = tree.nodes[from].outputs.iter().position(|s| s.old == link.from_socket && s.flag & 8 == 0)?;
            tree.nodes[to].inputs.iter().any(|s| s.old == link.to_socket && s.flag & 8 == 0)
                .then_some((link.to_socket, (from, source)))
        }).collect();
        let mut group_output = None;
        let mut outputs = Vec::new();
        let mut nodes = Vec::with_capacity(tree.nodes.len());
        for n in tree.nodes {
            let record = raw.get(n.old)?;
            let storage = record.follow("storage");
            let mut a = record.int("custom1");
            let mut b = record.int("custom2");
            let mut c = record.float("custom3");
            let mut d = record.float("custom4");
            let op = match n.idname.as_str() {
                "TextureNodeAt" => Op::At, "TextureNodeBricks" => Op::Bricks,
                "TextureNodeChecker" => Op::Checker, "TextureNodeCombineColor" => Op::Color(true),
                "TextureNodeSeparateColor" => Op::Color(false), "TextureNodeCoordinates" => Op::Coordinates,
                "TextureNodeCurveRGB" => {
                    let mapping = storage?;
                    Op::Curves(Box::new([read_channel(mapping,0)?,read_channel(mapping,1)?,read_channel(mapping,2)?,read_channel(mapping,3)?]))
                }
                "TextureNodeCurveTime" => Op::Time(Box::new(read_channel(storage?,0)?)),
                "TextureNodeDistance" => Op::Distance,
                "TextureNodeGroup" => Op::Group(Box::new(Self::compile(record.follow("id")?, dir, active)?)),
                "NodeGroupInput" => Op::GroupInput,
                "NodeGroupOutput" => {
                    if group_output.is_none() || record.int("flag") & 64 != 0 { group_output = Some(nodes.len()); }
                    Op::GroupOutput
                }
                "TextureNodeHueSaturation" => Op::Hue,
                "TextureNodeImage" => Op::Image(record.follow("id").and_then(|id| image_pixels(id, dir))),
                "TextureNodeInvert" => Op::Invert, "TextureNodeMath" => Op::Math, "TextureNodeMixRGB" => Op::Mix,
                "TextureNodeOutput" => { outputs.push((a, nodes.len())); Op::Output }
                "TextureNodeRGBToBW" => Op::Luma, "TextureNodeRotate" => Op::Rotate, "TextureNodeScale" => Op::Scale,
                "TextureNodeTexture" => {
                    let texture = record.follow("id");
                    if texture.is_some_and(|tex| tex.follow("nodetree").is_some_and(|tree| active.contains(&tree.old()))) {
                        b = 1;
                    }
                    Op::Nested(if b != 0 { None } else {
                        match texture { Some(tex) => Some(Box::new(Texture::from_tex_inner(tex, dir, active)?)), None => None }
                    })
                }
                "TextureNodeTranslate" => Op::Translate, "TextureNodeValToNor" => Op::Normal,
                "TextureNodeValToRGB" => Op::Ramp(Box::new(Evaluator::new(&ColorRamp::from_storage(storage?)).ok()?)),
                "TextureNodeViewer" => Op::Viewer, "NodeReroute" => Op::Reroute,
                "NodeFrame" | "NodeComment" => Op::Comment,
                "TextureNodeTexBlend" | "TextureNodeTexClouds" | "TextureNodeTexMagic" |
                "TextureNodeTexMarble" | "TextureNodeTexStucci" | "TextureNodeTexWood" |
                "TextureNodeTexDistNoise" | "TextureNodeTexMusgrave" | "TextureNodeTexNoise" | "TextureNodeTexVoronoi" => {
                    let tex = storage?;
                    a = tex.int("stype"); b = tex.int("noisedepth").clamp(0, 20);
                    c = tex.float("bright"); d = tex.float("contrast");
                    let basis = tex.int("noisebasis") as i32;
                    let hard = tex.int("noisetype") != 0;
                    let waveform = tex.int("noisebasis2");
                    Op::Proc(match n.idname.as_str() {
                        "TextureNodeTexBlend" => Procedural::Blend(tex.int("flag") & 2 != 0),
                        "TextureNodeTexClouds" => Procedural::Clouds(basis, hard, a != 0),
                        "TextureNodeTexMagic" => Procedural::Magic,
                        "TextureNodeTexMarble" => Procedural::Marble(basis, hard, waveform),
                        "TextureNodeTexStucci" => Procedural::Stucci(basis, hard),
                        "TextureNodeTexWood" => Procedural::Wood(basis, hard, waveform),
                        "TextureNodeTexDistNoise" => Procedural::Distorted(i64::from(basis), waveform),
                        "TextureNodeTexMusgrave" => Procedural::Musgrave(Musgrave::read(tex)),
                        "TextureNodeTexNoise" => Procedural::Noise,
                        "TextureNodeTexVoronoi" => Procedural::Voronoi {
                            metric:tex.int("vn_distm"), exponent:tex.float("vn_mexp"), mode:tex.int("vn_coltype"),
                            factors:["rfac","gfac","bfac"].map(|name| tex.float(name)),
                        },
                        _ => unreachable!(),
                    }, tex.int("flag") & (1<<10) == 0)
                }
                _ => return None,
            };
            let inputs = n.inputs.into_iter().map(|s| Input {
                id: s.identifier, link: incoming.get(&s.old).copied(),
                default: match s.default {
                    SocketValue::Float(x) => Sample::Float(x),
                    SocketValue::Vector([x,y,z,_]) => Sample::Vector(Vec3::new(x,y,z)),
                    SocketValue::Color(c) => Sample::Color(c),
                    _ => Sample::Float(0.0),
                },
            }).collect();
            nodes.push(Node { old:n.old, op, inputs, outputs: n.outputs.into_iter().map(|s| s.identifier).collect(), a,b,c,d });
        }
        Some(Self { nodes, group_output, outputs })
    }

    pub(super) fn sample(&self, p: Vec3, which_output: i64) -> Option<[f32; 4]> {
        let index = self.outputs.iter().find(|&&(id,_)| id == which_output.max(1))?.1;
        Some(self.input(index, 0, p, None, 0, &mut 8192)?.color())
    }

    pub(super) fn preview(&self, node: Option<u64>, size: usize) -> Option<Vec<f32>> {
        let index = match node {
            Some(id) => self.nodes.iter().position(|node| node.old == id)?,
            None => self.outputs.iter().find(|&&(id,_)| id == 1).or_else(|| self.outputs.first())?.1,
        };
        let count = size.checked_mul(size)?.checked_mul(4)?;
        let mut pixels = Vec::with_capacity(count);
        let scale = 2.0/size as f32;
        for y in 0..size {
            for x in 0..size {
                let p = Vec3::new((x as f32+0.5)*scale-1.0,(y as f32+0.5)*scale-1.0,0.0);
                pixels.extend(self.eval(index,0,p,None,0,&mut 8192)?.color());
            }
        }
        Some(pixels)
    }

    fn input(&self, node: usize, port: usize, p: Vec3, parent: Option<&Parent<'_>>, depth: usize, budget: &mut usize) -> Option<Sample> {
        let input = self.nodes.get(node)?.inputs.get(port)?;
        if let Some((src, out)) = input.link { self.eval(src, out, p, parent, depth+1, budget) }
        else { Some(input.default) }
    }

    fn eval(&self, node: usize, port: usize, p: Vec3, parent: Option<&Parent<'_>>, depth: usize, budget: &mut usize) -> Option<Sample> {
        if depth >= 256 { return None; }
        *budget = budget.checked_sub(1)?;
        let n = self.nodes.get(node)?;
        let mut sample = |socket, at| self.input(node,socket,at,parent,depth,budget);
        use Sample::{Color, Float, Vector};
        Some(match &n.op {
            Op::Coordinates => Vector(p),
            Op::At | Op::Translate | Op::Scale | Op::Rotate => {
                let changed = match n.op {
                    Op::At => sample(1,p)?.vector(),
                    Op::Translate => p + sample(1,p)?.vector(),
                    Op::Scale => p * sample(1,p)?.vector(),
                    Op::Rotate => {
                        let turns = sample(1,p)?.first();
                        let axis = sample(2,p)?.vector().normalize_or_zero();
                        if axis == Vec3::ZERO { p } else { Quat::from_axis_angle(axis, turns * std::f32::consts::TAU) * p }
                    }
                    _ => unreachable!(),
                };
                Color(sample(0,changed)?.color())
            }
            Op::Checker => {
                let size = sample(2,p)?.first();
                let [x,y,z] = p.to_array().map(|x| ((0.00001 + x/size).floor().abs() as i32) & 1);
                Color(sample(usize::from((x == y) != (z != 0)),p)?.color())
            }
            Op::Bricks => {
                let thick = sample(3,p)?.first(); let bias = sample(4,p)?.first();
                let mut width = sample(5,p)?.first(); let height = sample(6,p)?.first();
                let row = (p.y / height).floor() as i32;
                let mut offset = 0.0;
                if n.a != 0 && n.b != 0 {
                    if i64::from(row) % n.b == 0 { width *= n.d; }
                    if i64::from(row) % n.a == 0 { offset = width * n.c; }
                }
                let brick = ((p.x + offset) / width).floor() as i32;
                let x = (p.x + offset) - width * brick as f32;
                let y = p.y - height * row as f32;
                if x < thick || y < thick || x > width-thick || y > height-thick { Color(sample(2,p)?.color()) }
                else {
                    let id = (row << 16).wrapping_add(brick & 65535);
                    let k = (id >> 13) ^ id;
                    let h = k.wrapping_mul(k.wrapping_mul(k).wrapping_mul(60493).wrapping_add(19990303))
                        .wrapping_add(1376312589) & 0x7fff_ffff;
                    Color(mix_color(0, (h as f32 / 2147483648.0 + bias).clamp(0.0,1.0), sample(0,p)?.color(), sample(1,p)?.color(), false,false))
                }
            }
            Op::Color(true) => {
                let components = [sample(0,p)?.first(),sample(1,p)?.first(),sample(2,p)?.first()];
                let [r,g,b] = match n.a { 1 => hsv_to_rgb(components), 2 => hsl_rgb(components), _ => components };
                Color([r,g,b,sample(3,p)?.first()])
            }
            Op::Color(false) => {
                let [r,g,b,a] = sample(0,p)?.color();
                let [r,g,b] = match n.a { 1 => rgb_to_hsv([r,g,b]), 2 => project_hsl([r,g,b]), _ => [r,g,b] };
                Float(*[r,g,b,a].get(port)?)
            }
            Op::Curves(curve) => {
                let mut color = sample(0,p)?.color();
                for i in 0..3 { color[i] = curve[i].eval(curve[3].eval(color[i])); }
                Color(color)
            }
            Op::Time(curve) => {
                let fraction = if n.a < n.b { -n.a as f32 / (n.b-n.a) as f32 } else { 0.0 };
                Float(curve.eval(fraction).clamp(0.0,1.0))
            }
            Op::Distance => Float(sample(0,p)?.vector().distance(sample(1,p)?.vector())),
            Op::Hue => {
                let hue = sample(0,p)?.first(); let sat = sample(1,p)?.first(); let value = sample(2,p)?.first();
                let factor = sample(3,p)?.first(); let rgba = sample(4,p)?.color();
                let [r,g,b,a] = rgba;
                if factor == 0.0 || (hue == 0.5 && sat == 1.0 && value == 1.0) { Color(rgba) }
                else {
                    let [h,s,v] = rgb_to_hsv([r,g,b]);
                    let [r,g,b] = hsv_to_rgb([h + hue - 0.5, (s*sat).clamp(0.0,1.0), (v*value).clamp(0.0,1.0)]);
                    Color(mix_color(0,factor,rgba,[r,g,b,a],false,false))
                }
            }
            Op::Image(pixels) => {
                let Some(pixels) = pixels else { return Some(Color([0.0;4])); };
                let (w,h) = pixels.dimensions();
                if w < 2 || h < 2 { return Some(Color([0.0;4])); }
                let x = (((p.x+1.0)*(w/2) as f32) as i64).rem_euclid(i64::from(w)) as u32;
                let y = (((p.y+1.0)*(h/2) as f32) as i64).rem_euclid(i64::from(h)) as u32;
                Color(pixels.get_pixel(x, h-1-y).0.map(|v| f32::from(v)/255.0))
            }
            Op::Invert => { let [r,g,b,a] = sample(0,p)?.color(); Color([1.0-r,1.0-g,1.0-b,a]) }
            Op::Math => {
                let x = sample(0,p)?.first(); let y = sample(1,p)?.first();
                let z = if matches!(n.a, 34 | 35 | 36 | 38 | 39) { sample(2,p)?.first() } else { 0.0 };
                let v = match n.a {
                    7 | 8 if !(-1.0..=1.0).contains(&x) => 0.0,
                    35 => f32::from(u8::from((x-y).abs() <= z.max(1.0e-5))),
                    _ => math(n.a as i32,x,y,z)?,
                };
                Float(if n.b & 1 != 0 { v.clamp(0.0,1.0) } else { v })
            }
            Op::Mix => {
                let factor = sample(0,p)?.first(); let a = sample(1,p)?.color(); let b = sample(2,p)?.color();
                Color(mix_color(n.a as i32, if n.b & 1 != 0 { factor * b[3] } else { factor }, a,b,true,false))
            }
            Op::Luma => { let [r,g,b,_] = sample(0,p)?.color(); Float(0.2126*r + 0.7152*g + 0.0722*b) }
            Op::Normal => {
                let offset = sample(1,p)?.first(); let value = sample(0,p)?.first();
                Vector(Vec3::new(value-sample(0,p+Vec3::X*offset)?.first(), value-sample(0,p+Vec3::Y*offset)?.first(), value-sample(0,p+Vec3::Z*offset)?.first()))
            }
            Op::Ramp(ramp) => Color(ramp.sample(sample(0,p)?.first())),
            Op::Nested(texture) => {
                if n.b != 0 { Color(if (p.x-p.y).abs() < 0.01 { [1.0;4] } else { [1.0,0.0,0.0,1.0] }) }
                else if let Some(texture) = texture {
                    match &texture.kind {
                        Kind::Graph(graph) => Color(graph.sample(p,n.a)?),
                        _ => Color(match texture.at_output(p,n.a) {
                            ValueAt::Scalar(v) => mix_color(0,v,sample(0,p)?.color(),sample(1,p)?.color(),false,false),
                            ValueAt::Rgb(v) => v.extend(1.0).to_array(),
                        }),
                    }
                } else { Color([0.0;4]) }
            }
            Op::Proc(proc,clamp) => {
                let a = sample(0,p)?.color(); let b = sample(1,p)?.color();
                let value = proc.eval(n,p,*clamp,|i| sample(i,p).map(Sample::first))?;
                Color(match value {
                    ValueAt::Scalar(v) => mix_color(0,v,a,b,false,false),
                    ValueAt::Rgb(v) => v.extend(1.0).to_array(),
                })
            }
            Op::Group(group) => {
                let output = group.group_output?;
                let id = n.outputs.get(port)?;
                let input = group.nodes[output].inputs.iter().position(|i| &i.id == id)?;
                group.input(output,input,p,Some(&Parent {graph:self,node,parent}),depth+1,budget)?
            }
            Op::GroupInput => {
                let parent = parent?;
                let target = &parent.graph.nodes[parent.node];
                let id = n.outputs.get(port)?;
                let input = target.inputs.iter().position(|i| &i.id == id)?;
                parent.graph.input(parent.node,input,p,parent.parent,depth+1,budget)?
            }
            Op::Reroute | Op::Output | Op::Viewer => sample(0,p)?,
            Op::GroupOutput | Op::Comment => return None,
        })
    }
}

impl Procedural {
    fn eval(self, node: &Node, p: Vec3, clamp: bool, mut input: impl FnMut(usize) -> Option<f32>) -> Option<ValueAt> {
        let grade = |x: f32| (x-0.5)*node.d + node.c - 0.5;
        let adjust = |x: f32| if clamp { grade(x).clamp(0.0,1.0) } else { grade(x) };
        let noise = |p: Vec3, size: f32, octaves, basis, hard| super::legacy_noise(p, size, octaves, basis, hard);
        let wave = |x: f32, kind| match kind {
            1 => (x/std::f32::consts::TAU).rem_euclid(1.0),
            2 => { let p = x/std::f32::consts::TAU; 1.0 - 2.0*((p+0.5).floor()-p).abs() }
            _ => 0.5 + 0.5*x.sin(),
        };
        let value = match self {
            Self::Blend(flip) => super::legacy_blend(p, node.a, flip),
            Self::Noise => random_texture_value(texture_random(),node.b),
            Self::Distorted(basis,displaced_basis) => distorted_noise((p*input(2)?.recip()).to_array(),input(3)?,basis,displaced_basis),
            Self::Musgrave(params) => {
                let (h,lac,oct,scale,size) = (input(2)?,input(3)?,input(4)?,input(5)?,input(6)?);
                scale*params.sample((p*size.recip()).to_array(),h,lac,oct)
            }
            Self::Voronoi {metric,exponent,mode,factors} => {
                let weights = [input(2)?,input(3)?,input(4)?,input(5)?];
                let (value,color) = voronoi_texture((p*input(7)?.recip()).to_array(),metric,exponent,weights,input(6)?,mode);
                if let Some(color) = color {
                    let rgb = std::array::from_fn(|i| {
                        let value = grade(color[i])*factors[i];
                        if clamp { value.max(0.0) } else { value }
                    });
                    return Some(ValueAt::Rgb(Vec3::from_array(rgb)));
                }
                value
            }
            Self::Clouds(basis, hard, color) => {
                let size = input(2)?; let depth = node.b as i32;
                let t = noise(p,size,depth,basis,hard);
                if color {
                    let g = adjust(noise(Vec3::new(p.y,p.x,p.z),size,depth,basis,hard));
                    let b = adjust(noise(Vec3::new(p.y,p.z,p.x),size,depth,basis,hard));
                    return Some(ValueAt::Rgb(Vec3::new(adjust(t),g,b)));
                }
                t
            }
            Self::Magic => {
                let turb = input(2)? / 5.0;
                let [x,y,z] = p.to_array();
                let mut x1 = (5.0*(x+y+z)).sin(); let mut y1 = (5.0*(-x+y-z)).cos(); let mut z1 = -(5.0*(-x-y+z)).cos();
                let depth = node.b.min(10);
                if depth > 0 { x1 *= turb; y1 *= turb; z1 *= turb; }
                for step in 0..depth {
                    match step {
                        0 => y1 = -(x1-y1+z1).cos()*turb,
                        1 => x1 = (x1-y1-z1).cos()*turb,
                        2 => z1 = (-x1-y1-z1).sin()*turb,
                        3 => x1 = -(-x1+y1-z1).cos()*turb,
                        4 => y1 = -(-x1+y1+z1).sin()*turb,
                        5 => y1 = -(-x1+y1+z1).cos()*turb,
                        6 => x1 = (x1+y1+z1).cos()*turb,
                        7 => z1 = (x1+y1-z1).sin()*turb,
                        8 => x1 = -(-x1-y1+z1).cos()*turb,
                        _ => y1 = -(x1-y1+z1).sin()*turb,
                    }
                }
                let color = Vec3::new(x1,y1,z1) / if turb != 0.0 { 2.0*turb } else { 1.0 };
                return Some(ValueAt::Rgb((Vec3::splat(0.5)-color).map(adjust)));
            }
            Self::Marble(basis, hard, shape) => {
                let v = wave(5.0*(p.x+p.y+p.z) + input(3)?*noise(p,input(2)?,node.b as i32,basis,hard),shape);
                match node.a { 1 => v.sqrt(), 2 => v.sqrt().sqrt(), _ => v }
            }
            Self::Stucci(basis,hard) => {
                let size = input(2)?; let mut offset = input(3)? / 200.0;
                if node.a != 0 { offset *= noise(p,size,0,basis,hard).powi(2); }
                let v = noise(p + Vec3::Z*offset,size,0,basis,hard);
                return Some(ValueAt::Scalar(if node.a == 2 { 1.0 - v } else { v }.max(0.0)));
            }
            Self::Wood(basis,hard,shape) => {
                let base = if node.a & 1 != 0 { p.length() * 20.0 } else { (p.x+p.y+p.z)*10.0 };
                wave(base + if node.a >= 2 { input(3)?*noise(p,input(2)?,0,basis,hard) } else { 0.0 },shape)
            }
        };
        Some(ValueAt::Scalar(adjust(value)))
    }
}

