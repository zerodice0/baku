//! Discovery of compositor trees in render order. Evaluation belongs to the render compiler.

use ba_blend::Value;

const R_DOCOMP: i64 = 1 << 6;
const EFFECT_ENABLE_FOR_RENDER: i64 = 1 << 0;

pub fn scene_has_active_compositor(scene: Value<'_>) -> bool {
    scene_trees(scene).next().is_some()
}

pub fn scene_trees(scene: Value<'_>) -> impl Iterator<Item = Value<'_>> {
    let enabled = scene.int("r.scemode") & R_DOCOMP != 0;
    let mut effects = scene.list("compositor_effects")
        .filter(move |e| enabled && e.int("flags") & EFFECT_ENABLE_FOR_RENDER != 0)
        .filter_map(|e| e.follow("node_group").filter(|t| t.ty() == "bNodeTree"))
        .peekable();
    let fallback = (enabled && effects.peek().is_none()).then(|| {
        scene.follow("compositing_node_group").or_else(|| {
            if scene.field("use_nodes").is_none_or(|_| scene.int("use_nodes") != 0) {
                scene.follow("nodetree")
            } else { None }
        }).filter(|t| t.ty() == "bNodeTree")
    }).flatten();
    effects.chain(fallback)
}
