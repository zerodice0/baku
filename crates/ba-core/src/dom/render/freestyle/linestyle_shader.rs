//! Evaluate the numeric inputs of Blender's synthetic Freestyle stroke material.
use crate::{
    blend_bridge::{ColumnKind, FieldInputs, ShaderImage},
    dom::render::grease_pencil::material::read_image,
};
use anyhow::Context;
use ba_blend::{Blend, Value};

#[derive(Clone, Copy)]
pub(super) struct StrokeShaderInput {
    pub uv: [f32; 2],
    pub tip_uv: [f32; 2],
    pub generated: [f32; 3],
    pub position: [f32; 3],
    pub color: [f32; 3],
    pub alpha: f32,
    pub opacity: f32,
}

pub(super) struct StrokeShaderOutput {
    pub color: [f32; 3],
    pub color_factor: f32,
    pub color_blend: i16,
    pub clamp_color: bool,
    pub alpha: f32,
    pub alpha_factor: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Attribute { Paint, Opacity, Uv, TipUv, Generated, Position, Normal, Missing, One, MissingCyclesImage }

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Components { Scalar, Vector, Color, Alpha }

type Channel = (Attribute, Components);

pub(super) struct LineShader<'a> {
    inputs: FieldInputs<'a>,
    sources: Vec<(u64, Channel)>,
    color_blend: i16,
    clamp_color: bool,
}

fn uv_map(name: &str) -> Attribute {
    match name {
        "along_stroke" => Attribute::Uv,
        "along_stroke_tips" | "" => Attribute::TipUv,
        _ => Attribute::Missing,
    }
}

fn attribute(name: &str) -> Attribute {
    match name {
        "Color" => Attribute::Paint,
        "Alpha" => Attribute::Opacity,
        name => uv_map(name),
    }
}

impl<'a> LineShader<'a> {
    pub(super) fn compile(file: &'a Blend<'a>, style: Value<'a>, cycles: bool) -> anyhow::Result<Option<Self>> {
        if style.int("use_nodes") == 0 {
            return Ok(None);
        }
        let Some(tree) = style.follow("nodetree") else { return Ok(None); };
        let root = tree.list("nodes")
            .find(|node| node.string("idname") == "ShaderNodeOutputLineStyle" && node.int("flag") & 64 != 0);
        let Some(root) = root else { return Ok(None); };
        let mut inputs = FieldInputs::compile(file, tree.old(), root.old(), &["Color", "Color Fac", "Alpha", "Alpha Fac"])?;
        let document = std::path::Path::new(file.ids("GLOB").next().map_or("", |v| v.string("filename")));
        let frame = file.ids("SC").next().map_or(1, |v| v.int("r.cfra")) as i32;
        let mut sources = Vec::new();
        let mut images = Vec::new();
        for node in inputs.nodes() {
            let storage = file.get(node.old).and_then(|v| v.follow("storage"));
            if node.idname == "ShaderNodeTexImage" && node.outputs.iter().any(|s| s.linked) {
                let image = file.get(node.id).filter(|v| v.ty() == "Image");
                let pixels = image.and_then(|v| read_image(v, document, frame).ok());
                let alpha_linked = node.output("Alpha").is_some_and(|socket| socket.linked);
                images.push((node.old, ShaderImage::new(pixels, image, storage, alpha_linked)));
            }
            for output in node.outputs.iter().filter(|socket| socket.linked) {
                let channel = match node.idname.as_str() {
                    "ShaderNodeUVAlongStroke" => (if node.custom1 & 1 == 0 { Attribute::Uv } else { Attribute::TipUv }, Components::Vector),
                    "ShaderNodeUVMap" => (uv_map(storage.map_or("", |v| v.string("uv_map"))), Components::Vector),
                    "ShaderNodeAttribute" | "ShaderNodeVertexColor" => {
                        let attr = if node.idname == "ShaderNodeVertexColor" {
                            let name = storage.map_or("", |v| v.string("layer_name"));
                            if name.is_empty() { Attribute::Paint } else { attribute(name) }
                        } else if storage.is_some_and(|v| v.int("type") == 0) {
                            attribute(storage.map_or("", |v| v.string("name")))
                        } else {
                            Attribute::Missing
                        };
                        let component = match output.name.as_str() {
                            "Color" => Components::Color,
                            "Vector" => Components::Vector,
                            "Alpha" => Components::Alpha,
                            _ => Components::Scalar,
                        };
                        (attr, component)
                    }
                    "ShaderNodeTexCoord" => (match output.name.as_str() {
                        "Generated" => Attribute::Generated,
                        "UV" => Attribute::TipUv,
                        "Normal" => Attribute::Normal,
                        "Object" | "Camera" => Attribute::Position,
                        _ => Attribute::Missing,
                    }, Components::Vector),
                    "ShaderNodeTexImage" if node.id == 0 => {
                        if output.name == "Alpha" { (Attribute::One, Components::Alpha) }
                        else { (if cycles { Attribute::MissingCyclesImage } else { Attribute::Missing }, Components::Color) }
                    }
                    "ShaderNodeNewGeometry" if output.name == "Position" => (Attribute::Position, Components::Vector),
                    "ShaderNodeNewGeometry" if matches!(output.name.as_str(), "Normal" | "True Normal" | "Incoming") =>
                        (Attribute::Normal, Components::Vector),
                    _ => continue,
                };
                sources.push((output.old, channel));
            }
            // The synthetic mesh is textured in its active UV layer by default.
            if node.idname.starts_with("ShaderNodeTex") && let Some(vector) = node.input("Vector") && !vector.linked {
                let source = if node.idname == "ShaderNodeTexImage" { Attribute::TipUv } else { Attribute::Generated };
                sources.push((vector.old, (source, Components::Vector)));
            }
        }
        inputs.set_images(images);
        Ok(Some(Self { inputs, sources, color_blend: root.int("custom1") as i16, clamp_color: root.int("custom2") & 2 != 0 }))
    }

    pub(super) fn evaluate(&self, samples: &[StrokeShaderInput]) -> anyhow::Result<Vec<StrokeShaderOutput>> {
        if samples.is_empty() { return Ok(Vec::new()); }
        let mut channels = std::collections::HashMap::new();
        for &(_, channel) in &self.sources {
            channels.entry(channel).or_insert_with(|| samples.iter().map(|sample| value(sample, channel)).collect::<Vec<_>>());
        }
        let positions = samples.iter().map(|sample| sample.position).collect();
        let rows = self.inputs.evaluate(positions, self.sources.iter().map(|&(socket, channel)| {
            let kind = match channel.1 {
                Components::Color => ColumnKind::Color,
                Components::Vector => ColumnKind::Vector,
                Components::Scalar | Components::Alpha => ColumnKind::Float,
            };
            (socket, kind, channels[&channel].as_slice())
        }))?;
        let [color, color_factor, alpha, alpha_factor]: [Vec<[f32; 4]>; 4] = rows.try_into().ok().context("invalid line style output")?;
        Ok(color.into_iter().zip(color_factor).zip(alpha).zip(alpha_factor).map(|(((c, f), a), af)| {
            StrokeShaderOutput {
                color: [c[0], c[1], c[2]], color_factor: f[0].clamp(0., 1.), color_blend: self.color_blend,
                clamp_color: self.clamp_color, alpha: a[0], alpha_factor: af[0].clamp(0., 1.),
            }
        }).collect())
    }
}

fn value(sample: &StrokeShaderInput, (attribute, components): Channel) -> [f32; 4] {
    let vec = |[u, v]: [f32; 2]| [u, v, 0., 1.];
    let rgba = match attribute {
        Attribute::Uv => vec(sample.uv),
        Attribute::TipUv => vec(sample.tip_uv),
        Attribute::Generated => [sample.generated[0], sample.generated[1], sample.generated[2], 1.],
        Attribute::Position => [sample.position[0], sample.position[1], sample.position[2], 1.],
        Attribute::Normal => [0., 0., 1., 1.],
        Attribute::Paint => [sample.color[0], sample.color[1], sample.color[2], sample.alpha],
        Attribute::Opacity => [sample.opacity, sample.opacity, sample.opacity, 1.],
        Attribute::Missing => [0.; 4],
        Attribute::One => [1.; 4],
        Attribute::MissingCyclesImage => [1., 0., 1., 1.],
    };
    match components {
        Components::Color | Components::Vector => rgba,
        Components::Scalar => [0.2126 * rgba[0] + 0.7152 * rgba[1] + 0.0722 * rgba[2], 0., 0., 0.],
        Components::Alpha => [rgba[3], 0., 0., 0.],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, NativeEngine, ResetSpec};
    use serde_json::json;

    #[test]
    fn freestyle_line_style_uses_stroke_and_tip_uv_per_sample() -> anyhow::Result<()> {
        let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let style = engine.create(Kind::LineStyle, "Stroke Shader")?;
        engine.set_json(style, "use_nodes", json!(true))?;
        let tree = engine.node_tree(style)?.context("missing line style node tree")?;
        let uv = engine.find_node(tree, "UV Along Stroke")?;
        let image = engine.find_node(tree, "Image Texture")?;
        let output = engine.find_node(tree, "Line Style Output")?;
        let tip = engine.create_node(tree, "ShaderNodeUVAlongStroke", "Tip UV")?;
        engine.set_json(tip, "use_tips", json!(true))?;
        let separate = engine.create_node(tree, "ShaderNodeSeparateXYZ", "Tip progress")?;
        engine.populate_stock_node_sockets(tree, tip)?;
        engine.populate_stock_node_sockets(tree, separate)?;
        engine.remove_node(tree, image)?;
        let inputs = engine.inputs(output)?;
        assert!(engine.get_json(output, "is_active_output")?.as_bool().unwrap_or(false));
        engine.create_link(tree, uv, engine.outputs(uv)?[0], output, inputs[0])?;
        engine.create_link(tree, tip, engine.outputs(tip)?[0], separate, engine.inputs(separate)?[0])?;
        engine.create_link(tree, separate, engine.outputs(separate)?[0], output, inputs[3])?;
        let shader = LineShader::compile(engine.document(), engine.value(style)?, false)?.context("line style not enabled")?;
        let first = StrokeShaderInput { uv: [0.6, -0.7], tip_uv: [0.25, -0.95], color: [0.; 3], alpha: 0.4,
            opacity: 0.2, generated: [0.4, 0.3, 0.5], position: [3., 1., 0.] };
        let second = StrokeShaderInput { uv: [1.1, -0.4], tip_uv: [0.75, -0.90], ..first };
        let result = shader.evaluate(&[first, second])?;
        // Blender forwards both UV layers verbatim before the two blend operators.
        for (result, sample) in result.iter().zip([first, second]) {
            assert_eq!(result.color, [sample.uv[0], sample.uv[1], 0.]);
            assert_eq!(result.alpha_factor, sample.tip_uv[0]);
        }
        Ok(())
    }
}
