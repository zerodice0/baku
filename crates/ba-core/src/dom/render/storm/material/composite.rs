use super::{link, socket_value};
use ba_blend::Value;
use glam::Vec3;
use rustc_hash::FxHashSet;

pub(super) struct Mix {
    pub a: usize,
    pub b: usize,
    pub factor: usize,
    pub scalar: bool,
    pub clamp_factor: bool,
    pub clamp_result: bool,
}

pub(super) fn mix_inputs(node: Value<'_>) -> Option<Mix> {
    let storage = node.follow("storage")?;
    let data_type = storage.int("data_type");
    let (factor,a,b) = match data_type {
        0 => (0,2,3),
        1 => (usize::from(storage.int("factor_mode") != 0),4,5),
        2 => (0,6,7),
        _ => return None,
    };
    Some(Mix { a,b,factor,scalar:data_type==0,clamp_factor:storage.int("clamp_factor")!=0,
        clamp_result:data_type==2 && storage.int("clamp_result")!=0 })
}

pub(super) fn constant(tree: Value<'_>, socket: Value<'_>) -> Option<Vec3> {
    fn eval(tree: Value<'_>, socket: Value<'_>, visiting: &mut FxHashSet<u64>) -> Option<Vec3> {
        let Some((node, output)) = link(tree, socket) else { return socket_value(socket); };
        if !visiting.insert(output.old()) { return None; }
        let result = (|| {
            let mut arg = |i| eval(tree, node.list("inputs").nth(i)?, visiting);
            Some(match node.string("idname") {
                "NodeReroute" => arg(0)?,
                "ShaderNodeRGB" | "ShaderNodeValue" => socket_value(output)?,
                "ShaderNodeMix" => {
                    let mix = mix_inputs(node)?;
                    let factor = arg(mix.factor)?;
                    let factor = if mix.factor == 1 { factor } else { Vec3::splat(factor.x) };
                    let factor = if mix.clamp_factor { factor.clamp(Vec3::ZERO, Vec3::ONE) } else { factor };
                    let a = arg(mix.a)?;
                    let b = arg(mix.b)?;
                    let result = a + (b-a)*factor;
                    let result = if mix.scalar { Vec3::splat(result.x) } else { result };
                    if mix.clamp_result { result.clamp(Vec3::ZERO,Vec3::ONE) } else { result }
                }
                "ShaderNodeMath" => {
                    let mut unary = |i| arg(i).map(|v| v.x);
                    let x = unary(0)?;
                    let result = math(node.int("custom1"), x, unary(1), unary(2))?;
                    Vec3::splat(if node.int("custom2") != 0 { result.clamp(0.,1.) } else { result })
                }
                "ShaderNodeInvert" => { let t = arg(0)?.x; let c = arg(1)?; c + (Vec3::ONE - c*2.)*t }
                "ShaderNodeGamma" => { let c = arg(0)?; let g = arg(1)?.x; c.map(|x| if x > 0. { x.powf(g) } else { x }) }
                "ShaderNodeRGBToBW" => Vec3::splat(arg(0)?.dot(Vec3::new(0.2126,0.7152,0.0722))),
                "ShaderNodeCombineXYZ" | "ShaderNodeCombineColor" if node.int("custom1") == 0 => Vec3::new(arg(0)?.x,arg(1)?.x,arg(2)?.x),
                "ShaderNodeSeparateXYZ" | "ShaderNodeSeparateColor" if node.int("custom1") == 0 => {
                    let i = node.list("outputs").position(|s| s.old() == output.old())?;
                    Vec3::splat(*arg(0)?.to_array().get(i)?)
                }
                _ => return None,
            })
        })();
        visiting.remove(&output.old());
        result
    }
    eval(tree, socket, &mut FxHashSet::default())
}

fn math(op: i64, x: f32, y: Option<f32>, z: Option<f32>) -> Option<f32> {
    let step = |a: f32, b: f32, k: f32| {
        let h = (k - (a-b).abs()).max(0.);
        if k == 0. { a.min(b) } else { a.min(b) - h*h*h/(6.*k*k) }
    };
    Some(match op {
        0 => x+y?, 1 => x-y?, 2 => x*y?, 3 => x/y?,
        4 => x.sin(), 5 => x.cos(), 6 => x.tan(), 7 => x.asin(), 8 => x.acos(), 9 => x.atan(),
        10 => x.powf(y?), 11 => x.ln()/y?.ln(), 12 => x.min(y?), 13 => x.max(y?), 14 => (x+0.5).floor(),
        15 => u8::from(x<y?) as f32, 16 => u8::from(x>y?) as f32, 17 => x%y?, 18 => x.abs(), 19 => x.atan2(y?),
        20 => x.floor(), 21 => x.ceil(), 22 => x%1., 23 => x.sqrt(), 24 => 1./x.sqrt(),
        25 => if x > 0. { 1. } else if x < 0. { -1. } else { 0. },
        26 => x.exp(), 27 => x.to_radians(), 28 => x.to_degrees(), 29 => x.sinh(), 30 => x.cosh(),
        31 => x.tanh(), 32 => x.trunc(), 33 => (x/y?).floor()*y?,
        34 => { let range=y?-z?; if range == 0. { z? } else { x-range*((x-z?)/range).floor() } },
        35 => u8::from(z? < (x-y?).abs()) as f32, 36 => x*y?+z?,
        37 => { let y=y?; let t=(x-y)/(2.*y); if y == 0. { 0. } else { ((t-t.floor())*2.*y-y).abs() } },
        38 => step(x,y?,z?), 39 => -step(-x,-y?,z?),
        40 => { let y=y?; if y == 0. { 0. } else { x-(x/y).floor()*y } },
        _ => return None,
    })
}

pub(super) struct Leaf<'a> {
    pub node: Value<'a>,
    pub light: f32,
    pub opacity: f32,
    pub factors: Vec<(Value<'a>,bool)>,
}

pub(super) fn closures<'a>(tree: Value<'a>, root: Value<'a>) -> Vec<Leaf<'a>> {
    fn collect<'a>(tree: Value<'a>, node: Value<'a>, output: &mut Vec<Leaf<'a>>, visiting: &mut FxHashSet<u64>) -> bool {
        if !visiting.insert(node.old()) { return false; }
        let dispatch = |i| node.list("inputs").nth(i).and_then(|p| link(tree,p)).map(|(node,_)| node);
        let alpha = match node.string("idname") {
            "NodeReroute" => dispatch(0).is_some_and(|child| collect(tree,child,output,visiting)),
            "ShaderNodeMixShader" | "ShaderNodeAddShader" => {
                let mix = node.string("idname") == "ShaderNodeMixShader";
                let first = usize::from(mix);
                let factor = mix.then(|| node.list("inputs").next()).flatten();
                let amount = factor.and_then(|p| constant(tree,p)).map(|v| v.x.clamp(0.,1.));
                let start = output.len();
                let a = dispatch(first).is_some_and(|child| collect(tree,child,output,visiting));
                let middle = output.len();
                let b = dispatch(first+1).is_some_and(|child| collect(tree,child,output,visiting));
                let (c0,c1) = amount.map_or((1.,1.),|t| (1.-t,t));
                let (a0,a1) = if mix { (c0,c1) } else if a && b { (0.5,0.5) } else { (1.,1.) };
                for (branch, entries, light, opacity) in [
                    (false,start..middle,c0,a0), (true,middle..output.len(),c1,a1)
                ] {
                    for entry in &mut output[entries] {
                        entry.light *= light;
                        entry.opacity *= opacity;
                        if let Some(port) = factor.filter(|_| amount.is_none()) { entry.factors.push((port,branch)); }
                    }
                }
                a || b
            }
            id => {
                let alpha = matches!(id,"ShaderNodeBsdfPrincipled" | "ShaderNodeBsdfTransparent" | "ShaderNodeHoldout");
                if matches!(id,"ShaderNodeBsdfPrincipled" | "ShaderNodeBsdfDiffuse" | "ShaderNodeEmission" | "ShaderNodeBsdfTransparent" | "ShaderNodeHoldout") {
                    output.push(Leaf { node, light:1., opacity: if alpha { 1. } else { 0. }, factors:Vec::new() });
                }
                alpha
            }
        };
        visiting.remove(&node.old());
        alpha
    }
    let mut leaves = Vec::new();
    if !collect(tree,root,&mut leaves,&mut FxHashSet::default()) {
        // No SurfaceOpacity terminal means the generic surface is opaque.
        if let Some(leaf) = leaves.first_mut() { leaf.opacity = 1.; }
    }
    leaves
}
