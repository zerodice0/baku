//! Render passes, view layers and compositor nodes.

use super::{COLLECTION_KINDS, NODE_TREE_KINDS, OBJECT_KINDS, SCENE_KINDS, is_pointer_field};
use super::{Handle, NativeEngine, Result, TargetCheck, Value};

pub(super) fn pointer_field(v: Value<'_>, key: &str) -> Option<String> {
    match (v.ty(), key) {
        ("Scene", "node_tree") if v.field("compositing_node_group").is_some() => {
            Some("compositing_node_group".to_owned())
        }
        ("bNode", "scene") if v.string("idname") == "CompositorNodeRLayers" => {
            Some("id".to_owned())
        }
        ("ViewLayer", "active_layer_collection") => Some("active_collection".to_owned()),
        ("ViewLayer", "layer_collection") => Some("layer_collections.first".to_owned()),
        ("Scene", "render.bake.cage_object") if is_pointer_field(v, "r.bake.cage_object") => {
            Some("r.bake.cage_object".to_owned())
        }
        ("Object", "receiver_collection" | "blocker_collection")
            if v.field(key).is_none() && v.field("light_linking").is_some() =>
        {
            Some(key.to_owned())
        }
        _ => None,
    }
}

pub(super) fn pointer_check(ty: &str, key: &str) -> Option<(TargetCheck, bool)> {
    let kinds = match (ty, key) {
        ("Scene", "compositing_node_group" | "node_tree" | "nodetree") => NODE_TREE_KINDS,
        ("bNode", "scene") => SCENE_KINDS,
        ("Scene", "render.bake.cage_object" | "r.bake.cage_object") => OBJECT_KINDS,
        ("Object" | "LightLinking", "receiver_collection" | "blocker_collection")
        | ("Object", "light_linking.receiver_collection" | "light_linking.blocker_collection") => {
            COLLECTION_KINDS
        }
        _ => return None,
    };
    Some((TargetCheck::Kinds(kinds), false))
}

pub(super) fn items(e: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    match (e.value(h)?.ty(), key) {
        ("Scene", "view_layers") | ("ViewLayer", "aovs" | "lightgroups") => {
            e.paths_list_handles(h, key).map(Some)
        }
        ("LayerCollection", "children") => e.paths_list_handles(h, "layer_collections").map(Some),
        ("ViewLayer", "objects") => {
            let layer = e.value(h)?;
            let mut excluded = std::collections::HashSet::new();
            let mut visible_collections = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let mut pending: Vec<_> = layer
                .list("layer_collections")
                .map(|lc| (lc, false))
                .collect();
            while let Some((lc, inherited)) = pending.pop() {
                let hidden = inherited || lc.int("flag") & (1 << 4) != 0;
                if !seen.insert((lc.old(), hidden)) {
                    continue;
                }
                if let Some(collection) = lc.follow("collection") {
                    if hidden {
                        excluded.extend(collection.list("gobject").map(|link| link.ptr("ob")));
                    } else {
                        visible_collections.push(collection);
                    }
                }
                pending.extend(lc.list("layer_collections").map(|child| (child, hidden)));
            }
            for collection in visible_collections {
                if excluded.is_empty() {
                    break;
                }
                for link in collection.list("gobject") {
                    excluded.remove(&link.ptr("ob"));
                }
            }
            layer
                .list("object_bases")
                .map(|base| base.ptr("object"))
                .filter(|old| !excluded.contains(old))
                .map(|old| e.handle(super::Key::id(old)))
                .collect::<Result<Vec<_>>>()
                .map(Some)
        }
        _ => Ok(None),
    }
}
