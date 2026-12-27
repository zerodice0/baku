use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::*;
use std::path::PathBuf;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const IMAGE_EDITOR: i64 = 6;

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
    op!("palette.color_add", has_palette, palette_add),
    op!("palette.color_delete", has_palette, palette_remove),
    op!("palette.sort", has_palette, palette_sort, "type"),
    op!("palette.color_move", has_palette, palette_move, "type"),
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
    let expanded = crate::expand_path(path, &e.file_path()).map_err(|err| ShimError::value(err.message))?;
    if expanded.is_empty() || (!cfg!(windows) && expanded.starts_with("//")) {
        return Err(ShimError::value(format!("invalid image filepath '{path}'")));
    }
    Ok(PathBuf::from(expanded))
}

fn image_pack(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    use ba_core::dom::media::image_udim_path;
    let image = context_image(e, t).ok_or_else(|| ShimError::missing("no image in the editor"))?;
    let value = e.value(image)?;
    let source = value.int("source");
    let ephemeral = e.image_is_ephemeral_packed(image);
    let dirty = e.image_is_dirty(image);
    let error = if value.ptr("id.lib") != 0 {
        Some("Image is not editable")
    } else if !dirty && source == 4 {
        Some("Unedited generated images do not support packing")
    } else if matches!(source, 2 | 3) {
        Some("Movies or image sequences do not support packing")
    } else if matches!(value.int("type"), 4 | 5) {
        Some("Render Result and Viewer Nodes cannot be packed")
    } else { None };
    if let Some(message) = error {
        reports.push(message.to_owned());
        return Ok(CANCELLED);
    }
    let packed = e.image_pack_entries(image)?;
    if !packed.is_empty() && !ephemeral && !dirty { return Ok(FINISHED); }
    if source != 6 && (source == 4 || ephemeral || dirty)
        && (value.int("flag") & (1 << 14) == 0 || value.int("views_format") != 0)
    {
        let float = value.int("gen_flag") & 1 != 0;
        let pixels = e.image_pixels(image)?;
        let format = if float || pixels.rgba.iter().any(|&v| !(0. ..=1.).contains(&v)) { "OPEN_EXR" } else { "PNG" };
        e.set_image_pixels_as(image, &pixels, format)?;
        e.image_clear_dirty(image, true);
        return Ok(FINISHED);
    }
    let filepath = e.image_filepath(image)?;
    let mut paths = Vec::new();
    if value.int("flag") & (1 << 14) != 0 && value.int("views_format") == 0 {
        paths.extend(value.list("views").map(|view| view.string("filepath")));
    }
    if paths.is_empty() { paths.push(&filepath); }
    let mut tiles: Vec<_> = if source == 6 {
        value.list("tiles").map(|tile| tile.int("tile_number")).collect()
    } else { Vec::new() };
    if tiles.is_empty() { tiles.push(1001); }
    let jail = super::super::scope::active_jail().filter(|j| j.root.is_some());
    let mut entries = Vec::with_capacity(paths.len() * tiles.len());
    for (view, path) in paths.into_iter().enumerate() {
        for &tile in &tiles {
            let path = if source == 6 { image_udim_path(path.to_owned(), tile as u32) } else { path.to_owned() };
            let view = view as i64;
            let bytes = if let Some(&(_, _, _, bytes)) = packed.iter().find(|&&(v, t, _, _)| v == view && t == tile) {
                bytes.to_vec()
            } else {
                let full = disk_path(e, &path)?;
                let checked = if let Some(jail) = &jail {
                    let s = full.to_str().ok_or_else(|| ShimError::value("image path is not UTF-8"))?;
                    jail.resolve("image.pack", s, false).map_err(ShimError::unsupported)?
                } else { full };
                super::super::rna::apidata::read_bounded(&checked)?
            };
            entries.push((view, tile, path, bytes));
        }
    }
    e.replace_image_pack_entries(image, &entries)?;
    Ok(FINISHED)
}

fn unpack_tile_pattern(original: &str, target: String, tile: i64) -> String {
    let (needle, token) = if original.contains("<UVTILE>") {
        let offset = tile.saturating_sub(1001);
        (format!("u{}_v{}", offset % 10 + 1, offset / 10 + 1), "<UVTILE>")
    } else { (tile.to_string(), "<UDIM>") };
    if let Some((head, tail)) = target.rsplit_once(&needle)
        && !tail.contains(['/', '\\'])
    {
        return format!("{head}{token}{tail}");
    }
    target
}

fn image_unpack(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let method = choice(k, "method", "USE_LOCAL", &["REMOVE", "USE_LOCAL", "WRITE_LOCAL", "USE_ORIGINAL", "WRITE_ORIGINAL"])?;
    let id = operator_string(k, "id", "")?;
    let Some(image) = (!id.is_empty()).then(|| e.find(Kind::Image, id).ok()).flatten().or_else(|| context_image(e, t))
        else { return Ok(CANCELLED); };
    let value = e.value(image)?;
    let packs = e.image_pack_entries(image)?;
    if packs.is_empty() { return Ok(CANCELLED); }
    if value.ptr("id.lib") != 0 {
        reports.push("Image is not editable".to_owned());
        return Ok(CANCELLED);
    }
    if matches!(value.int("source"), 2 | 3) {
        reports.push("Unpacking movies or image sequences not supported".to_owned());
        return Ok(CANCELLED);
    }
    if method == "REMOVE" {
        e.finish_image_unpack(image, &[], None)?;
        return Ok(FINISHED);
    }
    let tiled = value.int("source") == 6;
    let current = e.image_filepath(image)?;
    let name = value.id_name();
    let jail = super::super::scope::active_jail().filter(|j| j.root.is_some());
    let mut writes = Vec::new();
    let mut paths = Vec::with_capacity(packs.len());
    let mut final_path = None;
    for &(_, tile, path, bytes) in packs.iter().rev() {
        let generated;
        let original = if !path.is_empty() { path }
            else if !current.is_empty() { &current }
            else {
                let extension = ::image::guess_format(bytes).ok().and_then(|f| f.extensions_str().first().copied()).unwrap_or("");
                let stem: String = name.chars().map(|ch| if ch.is_control() || "/\\:*?\"<>|".contains(ch) { '_' } else { ch }).collect();
                generated = format!("//{stem}{}{}{}", if tiled { format!(".{tile}") } else { String::new() },
                    if extension.is_empty() { "" } else { "." }, extension);
                &generated
            };
        let filename = original.rsplit(['/', '\\']).next().filter(|s| !s.is_empty())
            .ok_or_else(|| ShimError::value("packed image has no filename"))?;
        let target = if method.ends_with("LOCAL") { format!("//textures/{filename}") } else { original.to_owned() };
        let expanded = disk_path(e, &target)?;
        let destination = expanded.to_str().ok_or_else(|| ShimError::value("image path is not UTF-8"))?;
        let checked = jail.as_ref().map(|j| j.resolve("image.unpack", destination, true))
            .transpose().map_err(ShimError::unsupported)?;
        if !method.starts_with("USE_") || !checked.as_deref().unwrap_or(&expanded).is_file() {
            let Some(jail) = &jail else {
                return Err(ShimError::unsupported(format!("'method'={method} would write '{}'; pass a script root containing the destination", expanded.display())));
            };
            writes.push((jail, destination.to_owned(), bytes));
        }
        paths.push((path.to_owned(), target.clone()));
        final_path = Some(if tiled { unpack_tile_pattern(&current, target, tile) } else { target });
    }
    for (jail, destination, bytes) in writes {
        jail.write("image.unpack", &destination, bytes, &mut |_| Ok(()))
            .map_err(|err| ShimError::unsupported(err.message))?;
    }
    e.finish_image_unpack(image, &paths, final_path.as_deref())?;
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
