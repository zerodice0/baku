//! Discovery of compositor trees in render order. Evaluation belongs to the render compiler.

use ba_blend::Value;

pub mod usage;

/// Blender's stable 2D noise hash, used by CPU compositor sampling.
pub fn pixel_noise(x: u32, y: u32) -> f32 {
    crate::blend_bridge::eval::node_noise::hash_to_float2(x, y)
}

/// Stable Blender noise for independent sample steps at the same pixel.
pub fn pixel_sample_noise(x: u32, y: u32, seed: u32) -> f32 {
    crate::blend_bridge::eval::node_noise::hash_to_float3(x, y, seed)
}

const R_DOCOMP: i64 = 1 << 6;
const EFFECT_ENABLE_FOR_RENDER: i64 = 1 << 0;

pub fn scene_has_active_compositor(scene: Value<'_>) -> bool {
    scene_trees(scene).next().is_some()
}

pub fn scene_trees(scene: Value<'_>) -> impl Iterator<Item = Value<'_>> {
    scene_layers(scene, false).map(|(tree,_)|tree)
}

pub fn scene_layers(scene: Value<'_>, preview: bool) -> impl Iterator<Item = (Value<'_>,Option<Value<'_>>)> {
    let enabled = scene.int("r.scemode") & R_DOCOMP != 0;
    let mut entries = scene.list("compositor_effects").peekable();
    let has_effects = entries.peek().is_some();
    let effects = entries
        .filter(move |e| enabled && e.int("flags") & (if preview{2}else{EFFECT_ENABLE_FOR_RENDER}) != 0)
        .filter_map(|e| e.follow("node_group").filter(|t| t.ty() == "bNodeTree").map(|t|(t,Some(e))));
    let fallback = (enabled && !has_effects).then(|| {
        scene.follow("compositing_node_group").or_else(|| {
            if scene.field("use_nodes").is_none_or(|_| scene.int("use_nodes") != 0) {
                scene.follow("nodetree")
            } else { None }
        }).filter(|t| t.ty() == "bNodeTree")
    }).flatten();
    effects.chain(fallback.map(|tree|(tree,None)))
}

pub fn effect_input<'a>(effect: Value<'a>, identifier: &str) -> Option<Value<'a>> {
    fn child<'a>(value: Value<'a>, name: &str) -> Option<Value<'a>> {
        value.list("data.group").find(|child|child.string("name")==name)
    }
    child(child(child(effect.follow("system_properties")?,"inputs")?,identifier)?,"value")
}
