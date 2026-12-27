use super::{BlenderNode, Definition, Value};

pub(super) fn eevee_only(id: &str) -> bool {
    matches!(id,
        "ShaderNodeEeveeSpecular" | "ShaderNodeLightAccumulation" |
        "ShaderNodeLightEvaluation" | "ShaderNodeLightInfo" |
        "ShaderNodeLightIterInternalInput" | "ShaderNodeLightIterInternalOutput" |
        "ShaderNodeShaderToRGB" | "ShaderNodeShadowRaycast" | "ShaderNodeSqueeze")
}

pub(super) fn describe(node: &BlenderNode) -> Option<Definition> {
    Some(match node.idname.as_str() {
        "ShaderNodeEeveeSpecular" => Definition::new("eevee_specular")
            .input("Base Color", "base_color")
            .input("Specular", "specular")
            .input("Roughness", "roughness")
            .input("Emissive Color", "emissive_color")
            .input("Transparency", "transparency")
            .input("Normal", "normal")
            .input("Clear Coat", "clear_coat")
            .input("Clear Coat Roughness", "clear_coat_roughness")
            .input("Clear Coat Normal", "clear_coat_normal")
            .input("Weight", "weight")
            .out("BSDF", "BSDF"),
        "ShaderNodeLightAccumulation" => Definition::new("light_accumulation")
            .input("Diffuse Light", "diffuse_light")
            .input("Diffuse Color", "diffuse_color")
            .input("Glossy Light", "glossy_light")
            .input("Glossy Color", "glossy_color")
            .input("Transmission Light", "transmission_light")
            .input("Transmission Color", "transmission_color")
            .input("Weight", "weight")
            .input("LightIndex", "light_index")
            .out("Shader", "shader"),
        "ShaderNodeLightEvaluation" => Definition::new("light_evaluation")
            .param("mode", Value::Enum(if node.custom1 == 1 { "glossy" } else { "diffuse" }.into()))
            .input("Position", "position")
            .input("Normal", "normal")
            .input("Roughness", "roughness")
            .input("LightIndex", "light_index")
            .out("Factor", "factor")
            .out("Mask", "mask")
            .out("Direction", "direction")
            .out("Distance", "distance"),
        "ShaderNodeLightInfo" => Definition::new("light_info")
            .input("LightIndex", "light_index")
            .out("Color", "color")
            .out("Power", "power")
            .out("Position", "position"),
        "ShaderNodeLightIterInternalInput" => Definition::new("light_iter_internal_input")
            .out("LightIndex", "light_index"),
        "ShaderNodeShaderToRGB" => Definition::new("shader_to_rgb")
            .input("Shader", "shader").out("Color", "color").out("Alpha", "alpha"),
        "ShaderNodeShadowRaycast" => Definition::new("shadow_raycast")
            .input("Position", "position")
            .input("Softness", "softness")
            .input("LightIndex", "light_index")
            .out("Color", "color"),
        "ShaderNodeSqueeze" => Definition::new("squeeze")
            .input("Value", "value").input("Width", "width").input("Center", "center")
            .out("Value", "value"),
        _ => return None,
    })
}
