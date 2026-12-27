use super::{Library, Result, ShimError, composite, link, socket_value};
use ba_blend::Value;
use rustc_hash::FxHashSet;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
pub(in super::super) struct Instruction {
    value: [u32; 3],
    code: u32,
}

impl Instruction {
    pub(super) const EMPTY: Self = Self { value: [0;3], code:0 };
}

impl Library<'_> {
    pub(super) fn compile_weights(&mut self, tree: Value<'_>, factors:&[(Value<'_>,bool)]) -> Result<[u32; 2]> {
        if factors.is_empty() { return Ok([0,0]); }
        let mut ranges = Vec::with_capacity(factors.len());
        for &(port, branch) in factors {
            ranges.push((self.compile_input(tree,port,false)?,branch,socket_value(port).map_or(0.5,|v| v.x)));
        }
        // Conditions are independent programs; this span holds their ranges and fallbacks.
        let first = u32::try_from(self.program.len()).map_err(|_| ShimError::range("Storm closure weights"))?;
        let count = u32::try_from(ranges.len()).map_err(|_| ShimError::range("Storm closure weight count"))?;
        self.program.extend(ranges.into_iter().map(|([start,size],positive,fallback)| Instruction {
            value:[start,size,fallback.to_bits()],code:u32::from(positive),
        }));
        Ok([first,count])
    }

    pub(super) fn compile_input(&mut self, tree: Value<'_>, socket: Value<'_>, raw: bool) -> Result<[u32; 2]> {
        let first = self.program.len();
        if link(tree,socket).is_none() || composite::constant(tree,socket).is_some() {
            return Ok([0,0]);
        }
        let valid = self.compile_tree(tree,socket,raw,&mut FxHashSet::default())?;
        if !valid {
            self.program.truncate(first);
            return Ok([0,0]);
        }
        let index = |size| u32::try_from(size).map_err(|_| ShimError::range("Storm material instruction stream"));
        Ok([index(first)?, index(self.program.len()-first)?])
    }

    fn compile_tree(&mut self, tree: Value<'_>, input: Value<'_>, raw: bool, visiting: &mut FxHashSet<u64>) -> Result<bool> {
        // The evaluator needs at most two pending operands per level.
        if visiting.len() >= 31 { return Ok(false); }
        let Some((node, output)) = link(tree,input) else {
            let Some(value) = socket_value(input) else { return Ok(false); };
            self.program.push(Instruction { value:value.to_array().map(f32::to_bits),code:0 });
            return Ok(true);
        };
        if !visiting.insert(output.old()) { return Ok(false); }
        let result = (|| {
            let id = node.string("idname");
            if id == "ShaderNodeTexImage" {
                let Some(texture) = self.image_texture(node,output,raw)? else { return Ok(false); };
                self.program.push(Instruction { value:[texture,0,0],code:1 });
                return Ok(true);
            }
            let mut arg = |i| match node.list("inputs").nth(i) {
                Some(port) => self.compile_tree(tree,port,raw,visiting), None => Ok(false),
            };
            let code = match id {
                "NodeReroute" => return arg(0),
                "ShaderNodeRGB" | "ShaderNodeValue" => {
                    let Some(value) = socket_value(output) else { return Ok(false); };
                    self.program.push(Instruction { value:value.to_array().map(f32::to_bits),code:0 });
                    return Ok(true);
                }
                "ShaderNodeMix" => {
                    let Some(settings) = composite::mix_inputs(node) else { return Ok(false); };
                    if !(arg(settings.a)? && arg(settings.b)? && arg(settings.factor)?) { return Ok(false); }
                    2 | (u32::from(settings.clamp_factor)<<8) | (u32::from(settings.clamp_result)<<9)
                        | (u32::from(settings.factor==1)<<10) | (u32::from(settings.scalar)<<11)
                }
                "ShaderNodeInvert" => {
                    if !(arg(1)? && arg(0)?) { return Ok(false); }
                    3
                }
                "ShaderNodeGamma" => {
                    if !(arg(0)? && arg(1)?) { return Ok(false); }
                    4
                }
                "ShaderNodeRGBToBW" => {
                    if !arg(0)? { return Ok(false); }
                    5
                }
                "ShaderNodeCombineXYZ" | "ShaderNodeCombineColor" if node.int("custom1") == 0 => {
                    if !(arg(0)? && arg(1)? && arg(2)?) { return Ok(false); }
                    6
                }
                "ShaderNodeSeparateXYZ" | "ShaderNodeSeparateColor" if node.int("custom1") == 0 => {
                    let Some(index) = node.list("outputs").position(|port| port.old()==output.old()) else { return Ok(false); };
                    if index >= 3 || !arg(0)? { return Ok(false); }
                    7 | ((index as u32)<<8)
                }
                "ShaderNodeMath" => {
                    let op = node.int("custom1");
                    let count = match op {
                        4..=9 | 14 | 18 | 20..=32 => 1,
                        0..=3 | 10..=13 | 15..=17 | 19 | 33 | 37 | 40 => 2,
                        34..=36 | 38..=39 => 3,
                        _ => return Ok(false),
                    };
                    for idx in 0..count { if !arg(idx)? { return Ok(false); } }
                    8 | ((op as u32)<<8) | ((count as u32)<<16) | (u32::from(node.int("custom2")!=0)<<18)
                }
                _ => return Ok(false),
            };
            self.program.push(Instruction { value:[0;3],code });
            Ok(true)
        })();
        visiting.remove(&output.old());
        result
    }
}
