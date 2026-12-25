use super::{Op, choice};
use ba_core::dom::{NativeEngine, ShimError};

fn editable_scene(e: &NativeEngine) -> bool {
    e.active_scene().and_then(|s| e.value(s)).is_ok_and(|s| s.ptr("id.lib") == 0)
}

pub(super) const OPS: &[Op] = &[
    Op {
        id: "scene.render_view_add",
        keys: &[],
        poll: |e, _, _| editable_scene(e),
        run: |e, _, _, _| {
            e.add_active_render_view(e.active_scene()?)?;
            Ok("FINISHED")
        },
    },
    Op {
        id: "scene.render_view_remove",
        keys: &[],
        poll: |e, _, _| editable_scene(e) && e.active_scene()
            .and_then(|s| e.active_removable_render_view(s)).is_ok_and(|v| v.is_some()),
        run: |e, _, _, _| {
            let scene = e.active_scene()?;
            let Some(view) = e.active_removable_render_view(scene)? else { return Ok("CANCELLED"); };
            e.remove_render_view(scene, view)?;
            Ok("FINISHED")
        },
    },
    Op {
        id: "scene.view_layer_add",
        keys: &["type"],
        poll: |e, _, _| editable_scene(e),
        run: |e, args, _, _| {
            let kind = choice(args, "type", "NEW", &["NEW", "EMPTY", "COPY"])?;
            if kind == "COPY" {
                return Err(ShimError::unsupported("copying view layer settings is not supported"));
            }
            e.add_active_view_layer(kind == "EMPTY")?;
            Ok("FINISHED")
        },
    },
    Op {
        id: "scene.view_layer_remove",
        keys: &[],
        poll: |e, _, _| editable_scene(e) && e.active_scene()
            .and_then(|s| e.value(s)).is_ok_and(|s| s.list("view_layers").nth(1).is_some()),
        run: |e, _, _, _| {
            e.remove_view_layer(e.active_scene()?, e.view_layer()?)?;
            Ok("FINISHED")
        },
    },
];
