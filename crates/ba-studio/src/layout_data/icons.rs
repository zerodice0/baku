// The atlas contains Blender Authors' GPL-2.0-or-later 5.3.1 artwork from
// release/datafiles/icons_svg (6dba84d904e6), using the Default theme palette.
use egui::{Atoms, Color32, Id, Image, Label, Rect, Response, Sense, TextureHandle, TextureOptions, Ui, Vec2, pos2};
use std::sync::LazyLock;

const COLS: usize = 32;
static ICONS: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| {
    include_str!("../blender_ui/icons.tsv").lines().map(|line| line.split_once('\t').unwrap()).collect()
});

pub(crate) fn shown(icon: &str) -> bool {
    !matches!(icon, "" | "NONE" | "BLANK1")
}

fn atlas(ui: &Ui, large: bool) -> TextureHandle {
    let id = Id::unique(("studio.blender_icons", large));
    if let Some(texture) = ui.data(|data| data.get_temp::<TextureHandle>(id)) {
        return texture;
    }
    let bytes: &[u8] = if large { include_bytes!("../blender_ui/icons-32.png") }
        else { include_bytes!("../blender_ui/icons-16.png") };
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .expect("embedded Blender icon atlas").into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    let texture = ui.ctx().load_texture("Blender UI icons", pixels, TextureOptions::LINEAR);
    ui.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

fn lookup(name: &str) -> Option<(usize, &'static str)> {
    let index = ICONS.binary_search_by_key(&name, |&(name, _)| name).ok()?;
    Some((index, ICONS[index].1))
}

fn color(ui: &Ui, kind: &str) -> Color32 {
    match kind {
        "COLOR" => Color32::WHITE,
        "SCENE" => Color32::from_gray(0xcc),
        "COLLECTION" => Color32::WHITE,
        "OBJECT" => Color32::from_rgb(0xe1, 0x96, 0x58),
        "OBJECT_DATA" => Color32::from_rgb(0x00, 0xd4, 0xa3),
        "MODIFIER" => Color32::from_rgb(0x74, 0xa2, 0xff),
        "SHADING" => Color32::from_rgb(0xcc, 0x66, 0x70),
        "FOLDER" => Color32::from_rgb(0xcc, 0xad, 0x63),
        _ => ui.visuals().text_color(),
    }
}

pub(crate) fn image(ui: &Ui, icon: &str) -> Option<Image<'static>> {
    if !shown(icon) { return None; }
    let (index, kind) = lookup(icon).or_else(|| lookup("NOT_FOUND"))?;
    let texture = atlas(ui, ui.pixels_per_point() > 1.0);
    let rows = ICONS.len().div_ceil(COLS) as f32;
    let x = (index % COLS) as f32;
    let y = (index / COLS) as f32;
    let uv = Rect::from_min_max(pos2(x / COLS as f32, y / rows), pos2((x + 1.) / COLS as f32, (y + 1.) / rows));
    let size = Vec2::splat(16.);
    Some(Image::from_texture((texture.id(), size)).fit_to_exact_size(size).uv(uv).tint(color(ui, kind)))
}

/// Blender Authors' GPL-2.0-or-later geometry icons from release/datafiles/icons.
pub(crate) fn tool(ui: &Ui, cell: usize, label: &'static str) -> Image<'static> {
    let id = Id::unique("studio.blender_tool_icons");
    let texture = ui.data(|data| data.get_temp::<TextureHandle>(id)).unwrap_or_else(|| {
        let image = image::load_from_memory_with_format(
            include_bytes!("../blender_ui/tool-icons.png"), image::ImageFormat::Png,
        ).expect("embedded Blender tool icon atlas").into_rgba8();
        let pixels = egui::ColorImage::from_rgba_unmultiplied([256,96],image.as_raw());
        let texture = ui.ctx().load_texture("Blender tool icons", pixels, TextureOptions::LINEAR);
        ui.data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    let x=(cell%8) as f32/8.;
    let y=(cell/8) as f32/3.;
    let size=Vec2::splat(23.);
    Image::from_texture((texture.id(),size)).fit_to_exact_size(size)
        .uv(Rect::from_min_size(pos2(x,y),Vec2::new(1./8.,1./3.))).alt_text(label)
}

pub(crate) fn rich<'a>(ui: &Ui, icon: &str, text: &'a str) -> Atoms<'a> {
    let mut atoms = Atoms::default();
    if let Some(image) = image(ui, icon) {
        atoms.push_right(if text.is_empty() { image.alt_text(icon) } else { image });
    }
    if !text.is_empty() { atoms.push_right(text); }
    atoms
}

pub(super) fn button<'a>(ui: &Ui, icon: &str, text: &'a str) -> egui::Button<'a> {
    egui::Button::new(rich(ui, icon, text)).wrap_mode(egui::TextWrapMode::Truncate)
        .gap(3.0).min_size(Vec2::new(crate::theme::UNIT, ui.spacing().interact_size.y))
}

pub(crate) fn label(ui: &mut Ui, icon: &str, text: &str) -> Response {
    labeled(ui, icon, text, Label::new(text), Sense::hover())
}

pub(crate) fn labeled(ui: &mut Ui, icon: &str, text: &str, label: Label, sense: Sense) -> Response {
    let Some(image) = image(ui, icon) else { return ui.add(label.sense(sense)); };
    let image = image.sense(sense);
    if text.is_empty() { return ui.add(image.alt_text(icon)); }
    ui.horizontal(|ui| ui.add(image).union(ui.add(label.sense(sense)))).inner
}
