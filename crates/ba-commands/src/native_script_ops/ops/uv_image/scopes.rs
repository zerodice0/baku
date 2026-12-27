use super::*;
use crate::native_script_ops::rna::render::{image_editor_pixels,image_user_pixels,studio_sample_line};
use glam::Vec2;
use std::collections::BTreeSet;

fn current(e: &NativeEngine, t: &Targets) -> Option<(Handle, Handle, i64)> {
    let h = space(e, t)?;
    Some((h, e.ptr(h, "image").ok().flatten()?, e.value(h).ok()?.int("iuser.framenr").max(1)))
}

pub(super) fn pixels(run: &Run<'_>, space: Handle, image: Handle, frame: i64, tile: Option<i64>) -> Rna<std::sync::Arc<ba_core::dom::media::ImagePixels>> {
    image_editor_pixels(run, space, image, frame, tile)
}

fn tile_offset(e: &NativeEngine, image: Handle, at: Vec2) -> Rna<(Option<i64>, Vec2)> {
    let v = e.value(image)?;
    if v.int("source") != 6 { return Ok((None, Vec2::ZERO)); }
    let xy = at.floor();
    if xy.x >= 0. && xy.x < 10. && xy.y >= 0. {
        let tile = 1001 + xy.x as i64 + xy.y as i64 * 10;
        if v.list("tiles").any(|t| t.int("tile_number") == tile) { return Ok((Some(tile), xy)); }
    }
    Ok((v.follow("tiles.first").map(|v| v.int("tile_number")), Vec2::ZERO))
}

pub(super) fn sample_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    space(e,t).is_some_and(|h| if mode == "EDIT" { !super::uv_selection::poll(e,t,mode) } else { e.value(h).is_ok_and(|v| v.int("mode") == 0) })
}
pub(super) fn curve_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool { super::view::window(e, t, mode) && mode != "EDIT" }

fn linear(c: f32) -> f32 { if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) } }
fn srgb(c: f32) -> f32 { if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1. / 2.4) - 0.055 } }

pub(super) fn sample<const CURVE: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let Some((space, img, frame)) = current(run.engine, t) else { return Ok("CANCELLED"); };
    let Some(position) = event_position(t)? else { return Ok("CANCELLED"); };
    let (x, y) = axes(run.engine, t)?;
    let at = Vec2::new(x.view(position[0]), y.view(position[1]));
    let (tile, offset) = tile_offset(run.engine, img, at)?;
    let px = pixels(run, space, img, frame, tile)?;
    let at = (at - offset) * Vec2::new(px.width as f32, px.height as f32);
    let x = at.x as i64;
    let y = at.y as i64;
    if at.x < 0. || at.y < 0. || x >= i64::from(px.width) || y >= i64::from(px.height) {
        if !CURVE { run.engine.set_image_editor_sample_overlay(space,None); }
        return Ok("CANCELLED");
    }
    let sample_size = operator_int(k, "size", 1)?.clamp(1, 128);
    let radius = i64::from(sample_size / 2);
    let mut count = 0;
    let mut rgba = [0.; 4];
    let mut rgb = [0.; 3];
    let colorspace = run.engine.value(img)?.string("colorspace_settings.name");
    let convert = px.depth <= 32 && !colorspace.starts_with("Linear") && !matches!(colorspace, "Non-Color" | "Raw");
    for sy in 0.max(y - radius)..=(i64::from(px.height) - 1).min(y + radius) {
        for sx in 0.max(x - radius)..=(i64::from(px.width) - 1).min(x + radius) {
            let i = (sy as usize * px.width as usize + sx as usize) * 4;
            for (sum, value) in rgba.iter_mut().zip(&px.rgba[i..i+4]) { *sum += value; }
            for (sum, &value) in rgb.iter_mut().zip(&px.rgba[i..i+3]) { *sum += if convert { linear(value) } else { value }; }
            count += 1;
        }
    }
    if CURVE {
        let white = choice(k, "point", "BLACK_POINT", &["BLACK_POINT", "WHITE_POINT"])? == "WHITE_POINT";
        if !run.engine.image_editor_curve_point(t.scene(run.engine)?, white, rgb.map(|v| v / count as f32))? {
            return Ok("CANCELLED");
        }
    } else {
        let c = rgba.map(|v| v / count as f32);
        run.engine.set_image_editor_sample_overlay(space,Some(ba_core::dom::media::EditorImageSample {
            image:img,tile,pixel:[x as u32,y as u32],region_position:position,sample_size:sample_size as u32,
            rgba:c,linear_rgb:rgb.map(|v|v/count as f32),
        }));
        reports.push(format!("Image sample ({x}, {y}): R {:.6}, G {:.6}, B {:.6}, A {:.6}", c[0], c[1], c[2], c[3]));
    }
    Ok("FINISHED")
}

pub(super) fn line(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((space, img, frame)) = current(run.engine, t) else { return Ok("CANCELLED"); };
    let map = region_mapping(run.engine, t)?;
    let origin = Vec2::from_array(map([operator_int(k, "xstart", 0)? as f32, operator_int(k, "ystart", 0)? as f32]));
    let end = Vec2::from_array(map([operator_int(k, "xend", 0)? as f32, operator_int(k, "yend", 0)? as f32]));
    let (tile, offset) = tile_offset(run.engine, img, origin)?;
    let (a, b) = (origin - offset, end - offset);
    let px = pixels(run, space, img, frame, tile)?;
    let display = if px.depth > 32 {
        Some(crate::native_assets_ops::image::display_view(run.engine.value(t.scene(run.engine)?)?, run.engine.value(img)?.id_name())
            .map_err(|e| ShimError::value(e.message))?)
    } else { None };
    let data=if a.is_finite() && b.is_finite() {
        studio_sample_line(&px,a.to_array(),b.to_array(),display.as_ref())
    } else { [[0.; 256]; 5] };
    run.engine.image_editor_sample_line(space, [a.x, a.y, b.x, b.y], &data)?;
    Ok("FINISHED")
}

pub(super) fn extract_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    space(e, t).is_some() && super::image::has_pixels(e, t, mode)
}
fn hsv(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let mx = r.max(g).max(b);
    let range = mx - r.min(g).min(b);
    let hue = if range == 0. { 0. } else if mx == r { (g - b) / range } else if mx == g { 2. + (b - r) / range } else { 4. + (r - g) / range };
    [(hue / 6.).rem_euclid(1.), if mx == 0. { 0. } else { range / mx }, -mx]
}
pub(super) fn extract(run: &mut Run<'_>, k: &Kw, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    operator_int(k, "threshold", 1)?;
    let Some((_, img, frame)) = current(run.engine, t) else { return Ok("CANCELLED"); };
    let v = run.engine.value(img)?;
    let name = v.id_name().to_owned();
    let space = v.string("colorspace_settings.name");
    let already_srgb = !space.starts_with("Linear") && !matches!(space, "Non-Color" | "Raw");
    let p = image_user_pixels(run, img, Some(frame), None)?;
    if p.depth > 32 { return Ok("CANCELLED"); }
    let mut colors = BTreeSet::new();
    for rgba in p.rgba.as_chunks::<4>().0 {
        let quantize = |n| {
            let v = if already_srgb { n } else { srgb(n) };
            ((v * 10.).trunc() * 25.5).floor().clamp(0., 255.) as u8
        };
        colors.insert([quantize(rgba[0]), quantize(rgba[1]), quantize(rgba[2])]);
    }
    let mut colors: Vec<_> = colors.into_iter().map(|rgb| rgb.map(|v| f32::from(v) / 255.)).collect();
    colors.sort_by(|&a, &b| {
        let a = hsv(a); let b = hsv(b);
        a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])).then(a[2].total_cmp(&b[2]))
    });
    let h = run.engine.create(Kind::Palette, &name)?;
    run.engine.image_editor_add_palette_rows(h, colors.into_iter().map(|rgb| (rgb.map(linear), 0.)))?;
    reports.push("Palette created".to_owned());
    Ok("FINISHED")
}

fn palette(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    let h = e.ptr(t.scene(e)?, "tool_settings")?.ok_or_else(|| ShimError::missing("no tool settings"))?;
    let mode = t.active(e).and_then(|o| e.value(o).ok()).map_or(0, |v| v.int("mode"));
    let path = if space(e,t).is_some() { "image_paint.palette" } else {
        match mode {
            2 => "sculpt.palette", 4 => "vertex_paint.palette", 8 => "weight_paint.palette",
            256 => "gpencil_paint.palette", 512 => "gpencil_sculpt_paint.palette",
            1024 => "gpencil_weight_paint.palette", 2048 => "gpencil_vertex_paint.palette",
            4096 => "curves_sculpt.palette", _ => "image_paint.palette",
        }
    };
    Ok(e.apidata_paint_pointer(h, path)?.flatten())
}
pub(super) fn join_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    palette(e, t).ok().flatten().and_then(|h| e.value(h).ok()).is_some_and(|v| v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0)
}
pub(super) fn join(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(dst) = palette(e, t)? else { return Ok("CANCELLED"); };
    let name = operator_string(k, "palette", "")?;
    let Ok(src) = e.find(Kind::Palette, name) else { return Ok("CANCELLED"); };
    if src == dst { return Ok("CANCELLED"); }
    e.image_editor_join_palette(dst, src)?;
    Ok("FINISHED")
}
