use super::super::viewport::Viewport;
use super::{Handle, NativeEngine, Rna, ShimError, Targets};
use crate::handlers::render::operator::ViewportRender;
use ba_blend::Value;
use ba_core::preview_raster::{Camera, Projection};
use std::collections::{BTreeSet, HashSet};

pub(super) fn prepare(e: &NativeEngine, t: &Targets, scene: Handle, use_view: bool)
    -> Rna<(ViewportRender, Option<Handle>, &'static str)> {
    let mut render = ViewportRender { view:None,space:None,wireframe:false,clipping:None };
    let mut engine = "BLENDER_WORKBENCH";
    let mut camera = None;
    if let Some((1, space)) = t.area_space(e).filter(|_| use_view) {
        let view = Viewport::from_context(e, t)?;
        let data = e.value(space)?;
        render.space = Some(space);
        render.clipping = view.clip_planes.map(|planes| std::array::from_fn(|i| glam::Vec4::from_slice(&planes[i*4..i*4+4])));
        match data.int("shading.type") {
            2 => render.wireframe = true,
            4..=6 => engine = "BLENDER_EEVEE",
            _ => {}
        }
        if view.camera_frame.is_some() {
            if data.int("scenelock") == 0 { camera = view.camera; }
        } else {
            let inverse = view.inverse_view;
            let eye = inverse.w_axis.truncate();
            let [near, far] = view.clip_range;
            let data = e.value(scene)?;
            let aspect = data.int("r.xsch").max(1) as f32 / data.int("r.ysch").max(1) as f32;
            let viewport_aspect = view.size.x / view.size.y;
            // Viewport optics fit the longer dimension of the offscreen region.
            let y = view.window.y_axis.y * aspect.max(1.) / viewport_aspect.max(1.);
            let offset = if view.is_perspective { view.window.z_axis.truncate().truncate() }
                else { -view.window.w_axis.truncate().truncate() };
            render.view = Some(Camera {
                eye, target: eye - inverse.z_axis.truncate(), up: inverse.y_axis.truncate(),
                projection: if view.is_perspective { Projection::Perspective { vertical_fov: 2. * y.recip().atan() } }
                else { Projection::Orthographic { height: 2. / y } },
                shift: offset * 0.5, near, far, pixel_aspect: 1.,
            });
        }
    }
    Ok((render, camera, engine))
}

fn linked<'a>(record: Value<'a>, stack: &mut Vec<Value<'a>>) {
    stack.extend(["data", "key", "nodetree", "image", "mask", "clip", "particle_settings", "vfont", "vfontb", "vfonti", "vfontbi"]
        .into_iter().filter_map(|field| record.follow(field)));
    for old in record.pointers("mat") {
        stack.extend(record.file().get(old));
    }
    for node in record.list("nodes") {
        if let Some(id) = node.follow("id")
            && matches!(id.ty(), "Tex" | "Image" | "MovieClip" | "Mask" | "bNodeTree" | "Text") {
            stack.push(id);
        }
    }
    stack.extend(record.list("particlesystem").filter_map(|ps| ps.follow("part")));
}

pub(super) fn keyed_frames(e: &NativeEngine, t: &Targets, start: i32, end: i32) -> Rna<BTreeSet<i32>> {
    let mut keys = BTreeSet::from([start]);
    let mut owners = HashSet::new();
    let mut actions = HashSet::new();
    let mut stack = Vec::new();
    for object in t.selected(e)? { stack.push(e.value(object)?); }
    while let Some(owner) = stack.pop() {
        if !owners.insert(owner.old()) { continue; }
        linked(owner, &mut stack);
        if owner.ty() == "bGPdata" {
            keys.extend(owner.list("layers").flat_map(|layer| layer.list("frames"))
                .map(|frame| frame.int("framenum") as i32).filter(|frame| (start..=end).contains(frame)));
        }
        let Some(adt) = owner.follow("adt") else { continue; };
        let Some(action) = adt.follow("action") else { continue; };
        let field = if adt.field("slot_handle").is_some() { "slot_handle" } else { "action_slot_handle" };
        let slot = adt.int(field) as i32;
        if !actions.insert((action.old(), slot)) { continue; }
        let data = ba_blend::rig::action(action).ok_or_else(|| ShimError::invalid("invalid viewport render action"))?;
        for curve in data.fcurves.iter().filter(|_| data.layers.is_empty()).chain(data.slot_fcurves(slot)) {
            let Some(curve) = action.file().get(curve.old) else { continue; };
            if curve.ptr("driver") != 0 || curve.ptr("fpt") != 0 { continue; }
            for point in curve.array("bezt").take(curve.int("totvert").max(0) as usize) {
                let frame = point.floats::<9>("vec")[3].round() as i32;
                if (start..=end).contains(&frame) { keys.insert(frame); }
            }
        }
    }
    Ok(keys)
}
