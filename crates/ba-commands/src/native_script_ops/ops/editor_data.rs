use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::*;
use std::path::PathBuf;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const IMAGE_EDITOR: i64 = 6;
const OUTLINER: i64 = 3;
const CLIP_EDITOR: i64 = 20;

macro_rules! op {
    ($id:literal, $poll:expr, $run:expr $(, $key:literal)*) => {
        Op { id: $id, keys: &[$($key),*], poll: $poll, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    op!("asset.mark", has_asset_ids, mark_asset::<false>),
    op!("asset.mark_single", has_asset_id, mark_asset::<true>),
    op!("asset.clear", has_asset_ids, clear_assets, "set_fake_user"),
    op!("image.change_frame", area::<IMAGE_EDITOR>, image_change_frame, "frame"),
    op!("image.pack", has_image, image_pack),
    op!("image.unpack", has_image, image_unpack, "method", "id"),
    op!("mask.new", mask_editor, mask_new, "name"),
    op!("mask.add_vertex", mask_editor, mask_add_vertex, "location"),
    op!("palette.color_add", has_palette, palette_add),
    op!("palette.color_delete", has_palette, palette_remove),
    op!("palette.sort", has_palette, palette_sort, "type"),
    op!("palette.color_move", has_palette, palette_move, "type"),
    op!("outliner.collection_new", area::<OUTLINER>, collection_new, "nested"),
    op!("texture.new", |_, _, _| true, texture_new),
    op!("paint.texture_paint_toggle", mesh_mode, toggle_mesh_mode::<16>),
    op!("paint.vertex_paint_toggle", mesh_mode, toggle_mesh_mode::<4>),
    op!("paint.weight_paint_toggle", mesh_mode, toggle_mesh_mode::<8>),
    op!("sculpt.sculptmode_toggle", mesh_mode, toggle_mesh_mode::<2>),
];

fn area<const TYPE: i64>(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| ty == TYPE)
}

fn has_asset_ids(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    t.selected_ids.as_ref().map_or_else(|| has_asset_id(e, t, mode), |ids| !ids.is_empty())
}

fn has_asset_id(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.id.is_some_and(|id| e.value(id).is_ok_and(|v| v.ptr("id.lib") == 0))
}

fn asset_ids(t: &Targets, single: bool) -> &[Handle] {
    if single { t.id.as_slice() } else { t.selected_ids.as_deref().unwrap_or_else(|| t.id.as_slice()) }
}

fn mark_asset<const SINGLE: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut changed = false;
    for &id in asset_ids(t, SINGLE) {
        if e.value(id)?.ptr("id.asset_data") == 0 {
            e.asset_mark(id)?;
            changed |= e.value(id)?.ptr("id.asset_data") != 0;
        }
    }
    if !changed { return Err(ShimError::value("selected data-blocks are already assets or cannot be marked")); }
    Ok(FINISHED)
}

fn clear_assets(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let fake_user = operator_bool(k, "set_fake_user", false)?;
    let mut changed = false;
    for &id in asset_ids(t, false) {
        let v = e.value(id)?;
        if v.ptr("id.asset_data") == 0 || v.ptr("id.lib") != 0 { continue; }
        e.asset_clear(id)?;
        if fake_user { e.set_bool(id, "use_fake_user", true)?; }
        changed = true;
    }
    Ok(if changed { FINISHED } else { CANCELLED })
}

fn context_image(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.image.or_else(|| {
        let (ty, space) = t.area_space(e)?;
        (ty == IMAGE_EDITOR).then(|| e.ptr(space, "image").ok().flatten()).flatten()
    })
}

fn has_image(e: &NativeEngine, t: &Targets, _: &str) -> bool { context_image(e, t).is_some() }

fn image_change_frame(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    super::editor_navigation::jump(e, scene, operator_int(k, "frame", 0)?)
}

fn disk_path(e: &NativeEngine, path: &str) -> Rna<PathBuf> {
    let expanded = crate::expand_path(path, &e.file_path()).map_err(|err| ShimError::unsupported(err.message))?;
    if expanded.is_empty() || (!cfg!(windows) && expanded.starts_with("//")) {
        return Err(ShimError::value(format!("invalid image filepath '{path}'")));
    }
    Ok(PathBuf::from(expanded))
}

fn image_pack(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let image = context_image(e, t).ok_or_else(|| ShimError::missing("no image in the editor"))?;
    let value = e.value(image)?;
    let source = value.int("source");
    let ephemeral = e.image_is_ephemeral_packed(image);
    let dirty = e.image_is_dirty(image);
    if !matches!(source, 1 | 4) {
        return Err(ShimError::unsupported(format!("image source {source} cannot be packed by this operator")));
    }
    if e.image_packed_bytes(image)?.is_some() && !ephemeral && !dirty { return Ok(FINISHED); }
    if source == 4 || ephemeral || dirty {
        let float = value.int("gen_flag") & 1 != 0;
        let pixels = e.image_pixels(image)?;
        let format = if float || pixels.rgba.iter().any(|&v| !(0. ..=1.).contains(&v)) { "OPEN_EXR" } else { "PNG" };
        e.set_image_pixels_as(image, &pixels, format)?;
    } else {
        let path = e.image_filepath(image)?;
        let full = disk_path(e, &path)?;
        let bytes = if let Some(jail) = super::super::scope::active_jail().filter(|j| j.root.is_some()) {
            let s = full.to_str().ok_or_else(|| ShimError::value("image path is not UTF-8"))?;
            let checked = jail.resolve("image.pack", s, false).map_err(ShimError::unsupported)?;
            super::super::rna::apidata::read_bounded(&checked)?
        } else { super::super::rna::apidata::read_bounded(&full)? };
        e.set_image_packed_bytes(image, &bytes)?;
    }
    e.image_clear_dirty(image, true);
    Ok(FINISHED)
}

fn image_unpack(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let method = choice(k, "method", "USE_LOCAL", &["REMOVE", "USE_LOCAL", "WRITE_LOCAL", "USE_ORIGINAL", "WRITE_ORIGINAL"])?;
    let id = operator_string(k, "id", "")?;
    let image = if id.is_empty() { context_image(e, t).ok_or_else(|| ShimError::missing("no image in the editor"))? } else { e.find(Kind::Image, id)? };
    let value = e.value(image)?;
    if value.list("packedfiles").nth(1).is_some() || value.int("source") == 6 {
        return Err(ShimError::unsupported(format!("'method'={method} does not support tiles or multiple packed views")));
    }
    let Some(bytes) = e.image_packed_bytes(image)? else { return Ok(CANCELLED); };
    if method == "REMOVE" {
        e.remove_image_packed_bytes(image)?;
        return Ok(FINISHED);
    }
    let current = e.image_filepath(image)?;
    let value = e.value(image)?;
    let packed = value.list("packedfiles").next().map_or("", |item| item.string("filepath"));
    let original = if packed.is_empty() { &current } else { packed };
    let full_original = disk_path(e, original)?;
    let filename = full_original.file_name().and_then(|s| s.to_str()).ok_or_else(|| ShimError::value("packed image has no filename"))?;
    let target = if method.ends_with("LOCAL") { format!("//textures/{filename}") }
        else { full_original.to_str().ok_or_else(|| ShimError::value("image path is not UTF-8"))?.to_owned() };
    let expanded = disk_path(e, &target)?;
    let jail = super::super::scope::active_jail().filter(|j| j.root.is_some());
    let destination = expanded.to_str().ok_or_else(|| ShimError::value("image path is not UTF-8"))?;
    let checked = jail.as_ref().map(|j| j.resolve("image.unpack", destination, true))
        .transpose().map_err(ShimError::unsupported)?;
    let no_write = method.starts_with("USE_") && checked.as_deref().unwrap_or(&expanded).is_file();
    if !no_write && jail.as_ref().is_none_or(|j| j.root.is_none()) {
        return Err(ShimError::unsupported(format!("'method'={method} would write '{}'; pass a script root containing the destination", expanded.display())));
    }
    e.set_image_filepath(image, &target)?;
    e.remove_image_packed_bytes(image)?;
    if !no_write {
        jail.unwrap().write("image.unpack", destination, &bytes, &mut |_| Ok(()))
            .map_err(|err| ShimError::unsupported(err.message))?;
    }
    Ok(FINISHED)
}

fn mask_editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, space)| {
        matches!(ty, IMAGE_EDITOR | CLIP_EDITOR) && e.value(space).is_ok_and(|v| v.field("mask_info.mask").is_some())
    })
}

fn mask_new(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let editor = t.area_space(e).ok_or_else(|| ShimError::missing("no mask editor"))?.1;
    let mask = e.vse_mask_new(operator_string(k, "name", "")?)?;
    e.vse_mask_editor_assign(editor, mask)?;
    Ok(FINISHED)
}

fn mask_add_vertex(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut position = [0.; 2];
    if let Some(value) = k.get("location") {
        let p = value.as_array().filter(|a| a.len() == 2).ok_or_else(|| ShimError::value("'location' expects two coordinates"))?;
        for (dst, n) in position.iter_mut().zip(p) {
            *dst = n.as_f64().map(|n| n as f32).filter(|n| n.is_finite()).ok_or_else(|| ShimError::value("'location' expects finite coordinates"))?;
        }
    }
    let editor = t.area_space(e).ok_or_else(|| ShimError::missing("no mask editor"))?.1;
    let mask = match t.mask.or(e.ptr(editor, "mask")?) {
        Some(mask) => mask,
        None => {
            let mask = e.vse_mask_new("")?;
            e.vse_mask_editor_assign(editor, mask)?;
            mask
        }
    };
    e.vse_mask_start_spline(mask, position)?;
    Ok(FINISHED)
}

fn context_palette(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    let settings = e.ptr(t.scene(e)?, "tool_settings")?.ok_or_else(|| ShimError::missing("no tool settings"))?;
    e.apidata_paint_pointer(settings, "image_paint.palette")?.flatten().ok_or_else(|| ShimError::missing("no active paint palette"))
}

fn has_palette(e: &NativeEngine, t: &Targets, _: &str) -> bool { context_palette(e, t).is_ok() }

fn palette_add(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let palette = context_palette(e, t)?;
    let color = e.apidata_palette_color(palette, "new", None)?;
    e.apidata_palette_color(palette, "set_active", color)?;
    Ok(FINISHED)
}

fn palette_remove(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let palette = context_palette(e, t)?;
    let Some(color) = e.apidata_palette_color(palette, "active", None)? else { return Ok(CANCELLED); };
    e.apidata_palette_color(palette, "remove", Some(color))?;
    Ok(FINISHED)
}

fn hsv([r, g, b]: [f32; 3]) -> [f32; 3] {
    let v = r.max(g).max(b);
    let d = v - r.min(g).min(b);
    let h = if d == 0. { 0. } else if v == r { ((g - b) / d).rem_euclid(6.) }
        else if v == g { (b - r) / d + 2. } else { (r - g) / d + 4. };
    [h, if v == 0. { 0. } else { d / v }, v]
}

fn palette_move(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let palette=context_palette(e,t)?;
    let delta=match operator_string(k,"type","UP")?{
        "UP"=>-1,"DOWN"=>1,v=>return Err(ShimError::value(format!("invalid 'type'={v:?}"))),
    };
    let mut colors=e.collection_items(palette,"colors")?;
    let index=e.value(palette)?.int("active_color");
    let next=index+delta;
    if index<0||next<0||index as usize>=colors.len()||next as usize>=colors.len(){return Ok(CANCELLED);}
    colors.swap(index as usize,next as usize);
    e.apidata_palette_reorder(palette,&colors)?;
    e.apidata_palette_color(palette,"set_active",Some(colors[next as usize]))?;
    Ok(FINISHED)
}

fn palette_sort(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(k, "type", "HSV", &["HSV", "SVH", "VHS", "LUMINANCE"])?;
    let palette = context_palette(e, t)?;
    let mut order = Vec::new();
    for h in e.collection_items(palette, "colors")? {
        let rgb = e.value(h)?.floats::<3>("color");
        let [hue, sat, val] = hsv(rgb);
        let sort = match mode {
            "SVH" => [sat, -val, hue],
            "VHS" => [-val, hue, sat],
            "LUMINANCE" => [-rgb.iter().sum::<f32>(), 0., 0.],
            _ => [hue, sat, -val],
        };
        order.push((sort, h));
    }
    order.sort_by(|a, b| a.0.iter().zip(b.0).map(|(a, b)| a.total_cmp(&b)).find(|o| !o.is_eq()).unwrap_or(std::cmp::Ordering::Equal));
    e.apidata_palette_reorder(palette, &order.into_iter().map(|(_, h)| h).collect::<Vec<_>>())?;
    Ok(FINISHED)
}

fn collection_new(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let root = e.ptr(scene, "collection")?.ok_or_else(|| ShimError::missing("scene collection"))?;
    let parent = if operator_bool(k, "nested", false)? {
        t.collection.or(t.id).filter(|&id| e.kind(id).is_ok_and(|kind| kind == Kind::Collection)).unwrap_or(root)
    } else { root };
    let count = e.collection_items(parent, "children")?.len();
    let child = e.create(Kind::Collection, &format!("Collection {}", count + 1))?;
    e.link_child(parent, child)?;
    Ok(FINISHED)
}

fn texture_new(e: &mut NativeEngine, _: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let texture = e.create(Kind::Texture, "Texture")?;
    e.apidata_add_initial_user(texture)?;
    Ok(FINISHED)
}

fn mesh_mode(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("type") == 1 && v.ptr("id.lib") == 0))
}

fn toggle_mesh_mode<const MODE: i32>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = t.active(e).ok_or_else(|| ShimError::missing("no active mesh"))?;
    e.toggle_authored_object_mode(h, MODE, false)?;
    Ok(FINISHED)
}
