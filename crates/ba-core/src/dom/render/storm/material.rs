use crate::{blend_bridge::BlendSidecar, dom::{Kind, NativeEngine, Result, ShimError, media::ImagePixels}};
use ba_blend::Value;
use ba_scene_graph::Id;
use glam::Vec3;
use rustc_hash::FxHashMap;

mod composite;
mod program;
use program::Instruction;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
pub(super) struct Surface {
    pub base: [f32; 4],
    pub specular: [f32; 4],
    pub emission: [f32; 4],
    pub pbr: [f32; 4],
    pub coat: [f32; 4],
    pub coat_tint: [f32; 4],
    pub tex: [[u32; 4]; 2],
    pub closure: [u32; 4],
    pub contribution: [f32; 4],
    pub expressions: [[u32; 4]; 4],
}

impl Surface {
    const FALLBACK: Self = Self {
        base: [0.5, 0.5, 0.5, 1.], specular: [1., 1., 1., 1.], emission: [0.; 4],
        pbr: [0., 0.5, 1.5, 0.], coat: [0., 0., 1.5, 0.], coat_tint: [1.; 4], tex: [[0; 4]; 2],
        closure: [0; 4], contribution: [1., 1., 1., 0.], expressions:[[0;4];4],
    };

    pub fn uses_uv(&self) -> bool {
        self.tex.iter().flatten().chain(self.expressions.iter().flatten()).any(|&id| id != 0)
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
pub(super) struct Image {
    pub offset: u32,
    pub width: u32,
    pub height: u32,
    pub srgb: u32,
    pub levels: u32,
    pub format: u32,
}

impl Image {
    pub fn is_unorm8(self) -> bool { self.format & 1 != 0 }
    pub fn is_material(self) -> bool { self.format & 2 != 0 }
}

pub(super) struct Library<'a> {
    engine: &'a NativeEngine,
    names: FxHashMap<Id, String>,
    slots: FxHashMap<Id, u32>,
    textures: FxHashMap<(u64, bool, bool), u32>,
    pub surfaces: Vec<Surface>,
    pub images: Vec<Image>,
    pub texels: Vec<[f32; 4]>,
    pub program: Vec<Instruction>,
}

pub(super) fn input<'a>(node: Value<'a>, name: &str) -> Option<Value<'a>> {
    node.list("inputs").find(|v| v.string("identifier") == name || v.string("name") == name)
}

pub(super) fn link<'a>(tree: Value<'a>, socket: Value<'a>) -> Option<(Value<'a>, Value<'a>)> {
    let link = tree.list("links").find(|l| l.ptr("tosock") == socket.old() && l.int("flag") & 16 == 0)?;
    Some((link.follow("fromnode")?, link.follow("fromsock")?))
}

pub(super) fn output<'a>(tree: Value<'a>, kind: &str) -> Option<Value<'a>> {
    let outputs = || tree.list("nodes").filter(|n| n.string("idname") == kind && n.int("custom1") != 1);
    outputs().find(|n| n.int("flag") & (1 << 6) != 0).or_else(|| outputs().next())
}

fn socket_value(socket: Value<'_>) -> Option<Vec3> {
    let stored = socket.follow("default_value")?;
    Some(match stored.ty() {
        "bNodeSocketValueFloat" => Vec3::splat(stored.float("value")),
        "bNodeSocketValueInt" | "bNodeSocketValueBoolean" => Vec3::splat(stored.int("value") as f32),
        "bNodeSocketValueRGBA" | "bNodeSocketValueVector" => Vec3::from_array(stored.floats("value")),
        _ => return None,
    })
}

fn constant(tree: Value<'_>, socket: Value<'_>) -> Option<Vec3> {
    composite::constant(tree, socket).or_else(|| socket_value(socket))
}

pub(super) fn color(tree: Value<'_>, node: Value<'_>, key: &str, default: Vec3) -> Vec3 {
    input(node, key).and_then(|v| constant(tree, v)).unwrap_or(default)
}

pub(super) fn scalar(tree: Value<'_>, node: Value<'_>, key: &str, default: f32) -> f32 {
    input(node, key).and_then(|v| constant(tree, v)).map_or(default, |v| v.x)
}

impl<'a> Library<'a> {
    pub fn new(engine: &'a NativeEngine, sidecar: &BlendSidecar) -> Self {
        Self {
            engine, names: sidecar.material_ids().into_iter().map(|(name, id)| (id, name)).collect(),
            slots: FxHashMap::default(), textures: FxHashMap::default(), surfaces: vec![Surface::FALLBACK],
            images: vec![Image { offset: 0, width: 1, height: 1, srgb: 0, levels: 1, format: 1 }], texels: vec![[1.; 4]],
            program:vec![Instruction::EMPTY],
        }
    }

    pub fn uses_uv(&self, id: u32) -> bool {
        let surface = &self.surfaces[id as usize];
        let [start, count, _, _] = surface.closure;
        if count == 0 { surface.uses_uv() }
        else { self.surfaces[start as usize..][..count as usize].iter().any(Surface::uses_uv) }
    }

    pub fn slot(&mut self, id: Id) -> Result<u32> {
        if let Some(&index) = self.slots.get(&id) { return Ok(index); }
        let data = self.names.get(&id).and_then(|name| self.engine.find(Kind::Material, name).ok())
            .and_then(|handle| self.engine.value(handle).ok());
        let Some(data) = data else { return Ok(0); };
        let mut value = Surface::FALLBACK;
        if let Some(tree) = data.follow("nodetree")
            && let Some(out) = output(tree, "ShaderNodeOutputMaterial")
            && let Some((node, _)) = input(out, "Surface").and_then(|s| link(tree, s))
        {
            let leaves = composite::closures(tree, node);
            if leaves.is_empty() {
                value = Self::viewport_material(data);
            } else if leaves.len() == 1 && leaves[0].light == 1. && leaves[0].opacity == 1. && leaves[0].factors.is_empty() {
                value = self.leaf(tree, leaves[0].node)?;
            } else {
                let start = u32::try_from(self.surfaces.len()).map_err(|_| ShimError::range("Storm closure index"))?;
                for leaf in &leaves {
                    let mut entry = self.leaf(tree,leaf.node)?;
                    entry.contribution[0] = leaf.light;
                    entry.contribution[1] = leaf.opacity;
                    entry.closure[..2].copy_from_slice(&self.compile_weights(tree,&leaf.factors)?);
                    self.surfaces.push(entry);
                }
                value.closure = [start, u32::try_from(leaves.len()).map_err(|_| ShimError::range("Storm closure count"))?,0,0];
            }
        } else {
            value = Self::viewport_material(data);
        }
        let index = u32::try_from(self.surfaces.len()).map_err(|_| ShimError::range("Storm material index"))?;
        self.surfaces.push(value);
        self.slots.insert(id, index);
        Ok(index)
    }

    fn viewport_material(data: Value<'_>) -> Surface {
        let mut value = Surface::FALLBACK;
        value.base = [data.float("r"), data.float("g"), data.float("b"), data.float("a")];
        value.pbr[0] = data.float("metallic");
        value.pbr[1] = data.float("roughness");
        value.closure[2] = 2;
        value
    }

    fn leaf(&mut self, tree: Value<'_>, node: Value<'_>) -> Result<Surface> {
        let mut value = Surface::FALLBACK;
        let c = |key, d| color(tree, node, key, d);
        let f = |key, d| scalar(tree, node, key, d);
        match node.string("idname") {
                "ShaderNodeBsdfPrincipled" => {
                    value.base = c("Base Color", Vec3::splat(0.8)).extend(f("Alpha", 1.)).to_array();
                    value.pbr = [f("Metallic", 0.), f("Roughness", 0.5), f("IOR", 1.5), f("Diffuse Roughness", 0.)];
                    value.specular = c("Specular Tint", Vec3::ONE).extend(2. * f("Specular IOR Level", 0.5)).to_array();
                    value.emission = c("Emission Color", Vec3::ONE).extend(f("Transmission Weight", 0.)).to_array();
                    value.contribution[2] = f("Emission Strength",0.);
                    value.coat = [f("Coat Weight", 0.), f("Coat Roughness", 0.03), f("Coat IOR", 1.5), f("Sheen Weight", 0.)];
                    value.coat_tint = c("Coat Tint", Vec3::ONE).extend(1.).to_array();
                    for (i, key) in ["Base Color", "Metallic", "Roughness", "Alpha", "Normal", "Emission Color", "Specular Tint", "Coat Tint"].into_iter().enumerate() {
                        self.surface_input(tree,node,key,&mut value,i)?;
                    }
                    if let Some((normal, _)) = input(node, "Normal").and_then(|s| link(tree, s))
                        && normal.string("idname") == "ShaderNodeNormalMap" {
                        value.coat_tint[3] = scalar(tree, normal, "Strength", 1.);
                    }
                }
                "ShaderNodeBsdfDiffuse" => {
                    value.base = c("Color", Vec3::splat(0.8)).extend(1.).to_array();
                    value.pbr[3] = f("Roughness", 0.);
                    value.specular[3] = 0.;
                    value.closure[2] = 1;
                    self.surface_input(tree,node,"Color",&mut value,0)?;
                    self.surface_input(tree,node,"Normal",&mut value,4)?;
                }
                "ShaderNodeEmission" => {
                    value.base = [0., 0., 0., 1.];
                    value.specular = [0.; 4];
                    value.emission = c("Color", Vec3::ONE).extend(0.).to_array();
                    value.contribution[2] = f("Strength",1.);
                    self.surface_input(tree,node,"Color",&mut value,5)?;
                }
                "ShaderNodeBsdfTransparent" | "ShaderNodeHoldout" => { value.base = [0.; 4]; value.specular[3] = 0.; }
                _ => {}
        }
        Ok(value)
    }

    fn surface_input(&mut self, tree: Value<'_>, node: Value<'_>, name: &str, value: &mut Surface, channel: usize) -> Result<()> {
        let tex = self.texture(tree,node,name)?;
        value.tex[channel/4][channel%4] = tex;
        if tex != 0 { return Ok(()); }
        let Some(mut socket) = input(node,name) else { return Ok(()); };
        if name=="Normal" {
            let Some((normal,_)) = link(tree,socket) else { return Ok(()); };
            let Some(color) = input(normal,"Color").filter(|_| normal.string("idname")=="ShaderNodeNormalMap") else { return Ok(()); };
            socket = color;
        }
        let expression = self.compile_input(tree,socket,name=="Normal")?;
        let layout = &mut value.expressions[channel/2];
        let column = (channel%2)*2;
        layout[column..column+2].copy_from_slice(&expression);
        value.closure[3] |= expression[1];
        Ok(())
    }

    fn texture(&mut self, tree: Value<'_>, node: Value<'_>, name: &str) -> Result<u32> {
        let Some((mut tex, mut output)) = input(node, name).and_then(|s| link(tree, s)) else { return Ok(0); };
        for _ in 0..tree.list("nodes").count() + 1 {
            let port = match tex.string("idname") { "ShaderNodeNormalMap" => "Color", "NodeReroute" => "Input", _ => break };
            let Some(pair) = input(tex, port).or_else(|| tex.list("inputs").next()).and_then(|s| link(tree, s)) else { return Ok(0); };
            (tex, output) = pair;
        }
        Ok(self.image_texture(tex,output,name=="Normal")?.unwrap_or(0))
    }

    fn image_texture(&mut self, tex: Value<'_>, output: Value<'_>, raw: bool) -> Result<Option<u32>> {
        if tex.string("idname") != "ShaderNodeTexImage" { return Ok(None); }
        let Some(image) = tex.follow("id") else { return Ok(None); };
        let texture = self.image(image,raw,true)?;
        if texture == 0 { return Ok(None); }
        let storage = tex.follow("storage");
        let nearest = storage.is_some_and(|v| v.int("interpolation") == 1);
        let extension = storage.map_or(0, |v| v.int("extension") as u32) & 3;
        let alpha = output.string("identifier") == "Alpha";
        Ok(Some(texture | (u32::from(nearest) << 28) | (extension << 29) | (u32::from(alpha) << 31)))
    }

    pub fn image(&mut self, image: Value<'_>, raw: bool, mipmaps: bool) -> Result<u32> {
        let key = (image.old(), raw, mipmaps);
        if let Some(&id) = self.textures.get(&key) { return Ok(id); }
        let Ok(handle) = self.engine.find(Kind::Image, image.id_name()) else { return Ok(0); };
        let view = super::super::active_render_view(self.engine.active_scene().ok().and_then(|h| self.engine.value(h).ok()));
        let pixels = super::trace::phase("image_decode", || self.engine.image_pixels_for_view_with(handle, view, |name| {
            let file = self.engine.file_path();
            let p = std::path::Path::new(name.strip_prefix("//").unwrap_or(name));
            let candidate = if p.is_absolute() && !name.starts_with("//") { p.to_owned() }
                else { std::path::Path::new(&file).parent().unwrap_or(std::path::Path::new(".")).join(p) };
            let resolved = crate::blend_bridge::external_path(&candidate)?.into_owned();
            Ok(Some(resolved))
        }));
        let Ok(pixels) = pixels else { return Ok(0); };
        let color = image.string("colorspace_settings.name");
        let srgb = !raw && (color == "sRGB" || (color.is_empty() && pixels.depth <= 32));
        let id = self.add_image(pixels, srgb, mipmaps)?;
        self.textures.insert(key, id);
        Ok(id)
    }

    pub fn add_image(&mut self, pixels: ImagePixels, srgb: bool, mipmaps: bool) -> Result<u32> {
        let id = u32::try_from(self.images.len()).ok().filter(|&id| id < (1 << 28))
            .ok_or_else(|| ShimError::range("Storm image index"))?;
        let offset = u32::try_from(self.texels.len()).map_err(|_| ShimError::range("Storm texel index"))?;
        let (mut width, mut height) = (pixels.width as usize, pixels.height as usize);
        self.texels.extend_from_slice(bytemuck::cast_slice(&pixels.rgba));
        let unorm8 = pixels.depth <= 32 && !(pixels.scalar && pixels.depth == 32);
        let mut source = offset as usize;
        let mut levels = 1;
        while mipmaps && (width > 1 || height > 1) {
            let (w, h) = ((width/2).max(1), (height/2).max(1));
            let end = self.texels.len();
            self.texels.reserve(w*h);
            let coordinate = |d, old: usize, new: usize| {
                let center = (d as f64 + 0.5) * old as f64 / new as f64 - 0.5;
                let first = center as usize;
                (first, (first+1).min(old-1), center.fract() as f32)
            };
            for y in 0..h {
                let (y0,y1,fy) = coordinate(y,height,h);
                for x in 0..w {
                    let (x0,x1,fx) = coordinate(x,width,w);
                    let rows = [y0,y1].map(|row| {
                        let a = self.texels[source+row*width+x0];
                        let b = self.texels[source+row*width+x1];
                        std::array::from_fn::<_,4,_>(|i| a[i]+(b[i]-a[i])*fx)
                    });
                    self.texels.push(std::array::from_fn(|i| {
                        let value = rows[0][i]+(rows[1][i]-rows[0][i])*fy;
                        if unorm8 { f32::from(unorm_byte(value)) / 255. } else { value }
                    }));
                }
            }
            (width,height,source) = (w,h,end);
            levels += 1;
        }
        let format = u32::from(unorm8) | (u32::from(mipmaps) << 1);
        self.images.push(Image { offset,width:pixels.width,height:pixels.height,srgb:u32::from(srgb),levels,format });
        Ok(id)
    }
}

pub(super) fn unorm_byte(value: f32) -> u8 { (value * 255.).round_ties_even() as u8 }
