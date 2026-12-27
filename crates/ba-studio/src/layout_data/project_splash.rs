use crate::editor::Cx;
use base64::Engine as _;
use egui::{Color32, ColorImage, Context, Id, Image, Pos2, Rect, TextureHandle, TextureOptions, Ui, pos2, vec2};
use serde_json::json;
use std::time::Duration;

const SIZE: [usize; 2] = [1000, 500];
const READ: &str = "const p=D.project; return p ? p._studio_splash_preview(params.stamp) : {stamp:''};";

#[derive(Clone)]
pub(crate) enum Preview {
    Pending,
    Empty,
    Failed,
    Ready(TextureHandle),
}

#[derive(Clone)]
struct Cached {
    serial: u64,
    stamp: String,
    preview: Preview,
}

pub(crate) fn preview(ctx: &Context, cx: &mut Cx<'_>) -> Preview {
    let window = cx.client.window();
    let id = Id::new(("studio.project_splash", window));
    let tick = id.with("refresh");
    let now = ctx.input(|input| input.time);
    let refresh = ctx.data_mut(|data| {
        if data.get_temp::<f64>(tick).is_some_and(|last| now - last < 1.0) { return false; }
        data.insert_temp(tick, now);
        true
    });
    ctx.request_repaint_after(Duration::from_secs(1));
    let cached = ctx.data(|data| data.get_temp::<Cached>(id));
    let params = json!({"stamp": cached.as_ref().map_or("", |cache| cache.stamp.as_str())});
    let Some((serial, answer)) = cx.client.poll_query("project:splash", READ, params, refresh) else { return Preview::Pending; };
    if let Some(old) = &cached && old.serial == serial { return old.preview.clone(); }
    let (stamp, preview) = match answer {
        Ok(value) if value.is_null() => return cached.map_or(Preview::Empty, |old| old.preview),
        Ok(value) => {
            let stamp = value["stamp"].as_str().unwrap_or_default().to_owned();
            let view = value["rgba"].as_str().map_or(Preview::Empty, |encoded| {
                let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else { return Preview::Failed; };
                if bytes.len() != SIZE[0] * SIZE[1] * 4 { return Preview::Failed; }
                let pixels = ColorImage::from_rgba_unmultiplied(SIZE, &bytes);
                Preview::Ready(ctx.load_texture("Project splash", pixels, TextureOptions::LINEAR))
            });
            (stamp, view)
        }
        Err(_) => (String::new(), Preview::Failed),
    };
    ctx.data_mut(|data| data.insert_temp(id, Cached { serial, stamp, preview: preview.clone() }));
    preview
}

pub(crate) fn paint_logo(ui: &Ui, image: Rect) {
    let id = Id::new("studio.project_splash.logo");
    let logo = ui.data(|data| data.get_temp::<TextureHandle>(id)).unwrap_or_else(|| {
        // Blender Authors' GPL-2.0-or-later 5.3.1 artwork: icons_svg/blender_logo_large.svg.
        let pixels = image::load_from_memory_with_format(
            include_bytes!("../blender_ui/project-splash-logo.png"), image::ImageFormat::Png,
        ).expect("embedded Blender project splash logo").into_rgba8();
        let size = [pixels.width() as usize, pixels.height() as usize];
        let colors = ColorImage::from_rgba_unmultiplied(size, pixels.as_raw());
        let texture = ui.ctx().load_texture("Blender logo", colors, TextureOptions::LINEAR);
        ui.data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    let width = image.width();
    let at = image.left_top() + vec2(width * 0.025, width * 0.02);
    let size = vec2(width * 0.127, width * 0.127 * logo.aspect_ratio().recip());
    ui.painter().image(logo.id(), Rect::from_min_size(at, size),
        Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)), Color32::WHITE);
}

pub(super) fn draw(ui: &mut Ui, cx: &mut Cx<'_>) {
    match preview(ui.ctx(), cx) {
        Preview::Ready(texture) => {
            let width = ui.available_width().min(SIZE[0] as f32);
            let size = vec2(width, width / 2.0);
            let artwork = ui.add(Image::from_texture((texture.id(), size)).alt_text("Project splash artwork"));
            paint_logo(ui, artwork.rect);
        }
        Preview::Pending => { ui.spinner(); }
        Preview::Empty | Preview::Failed => { super::icons::label(ui, "ERROR", "Failed to load splash image"); }
    }
}
