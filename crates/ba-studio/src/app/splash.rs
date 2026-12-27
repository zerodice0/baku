use super::Action;
use crate::editor::Cx;
use crate::layout_data::{self, Request, icons, project_splash};
use egui::{Align2, Button, Color32, Context, CornerRadius, FontId, Frame, Id, Image, Margin, Modal, Sense, TextureHandle, TextureOptions, Ui, vec2};
use serde_json::json;
use ba_core::dom::APP_TEMPLATES;

fn artwork(ctx: &Context, size: egui::Vec2) -> Image<'static> {
    let id = Id::unique("studio.splash_artwork");
    let cached = ctx.data(|data| data.get_temp::<TextureHandle>(id));
    let texture = cached.unwrap_or_else(|| {
        // Blender 5.3.1 release/datafiles/splash.png (6dba84d904e6).
        let decoded = image::load_from_memory_with_format(
            include_bytes!("../blender_ui/splash.png"), image::ImageFormat::Png,
        ).expect("embedded Blender splash artwork").into_rgb8();
        let colors = egui::ColorImage::from_rgb([decoded.width() as usize, decoded.height() as usize], decoded.as_raw());
        let texture = ctx.load_texture("Blender release splash", colors, TextureOptions::LINEAR);
        ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    Image::from_texture((texture.id(), size)).fit_to_exact_size(size).corner_radius(CornerRadius {
        nw: 5, ne: 5, ..CornerRadius::ZERO
    }).sense(Sense::click()).alt_text("Blender Studio release artwork")
}

fn row(ui: &mut Ui, icon: &str, label: &str) -> bool {
    ui.add(Button::new(icons::rich(ui, icon, label))
        .frame_when_inactive(false).min_size(vec2(0., 22.)).truncate()).clicked()
}

pub(super) fn show(ctx: &Context, cx: &mut Cx<'_>, quick_setup: bool, recent: &[String]) -> (bool, Option<Action>) {
    let area=cx.area;
    let width = 495_f32.min(ctx.content_rect().width() * 0.7);
    let size = vec2(width, (width / 2.).floor());
    let project = project_splash::preview(ctx, cx);
    let art = match &project {
        project_splash::Preview::Ready(texture) => Image::from_texture((texture.id(), size)).fit_to_exact_size(size)
            .corner_radius(CornerRadius { nw: 5, ne: 5, ..CornerRadius::ZERO })
            .sense(Sense::click()).alt_text("Project splash artwork"),
        _ => artwork(ctx, size),
    };
    let mut selected = None;
    let op = |id, args| Action::new(id, args, area, "EXEC_DEFAULT");
    let invoke = |id, args| Action::new(id, args, area, "INVOKE_DEFAULT");
    let preset = |kind| op("wm.url_open_preset", json!({"type":kind}));
    let id = Id::unique("studio.splash");
    let modal = Modal::new(id)
        .area(Modal::default_area(id).order(egui::Order::Middle))
        .backdrop_color(Color32::TRANSPARENT)
        .frame(Frame::new().fill(Color32::from_gray(0x18)).corner_radius(5))
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            ui.set_width(width);
            let banner = ui.add(art);
            if matches!(project, project_splash::Preview::Ready(_)) { project_splash::paint_logo(ui, banner.rect); }
            ui.painter().text(banner.rect.right_top() + vec2(-8., 7.), Align2::RIGHT_TOP,
                "5.3.1", FontId::proportional(11.), Color32::WHITE);
            let inset=if quick_setup{26}else{32};
            Frame::new().inner_margin(Margin { left:inset, right:inset, top:14, bottom:if quick_setup{0}else{22} })
                .show(ui, |ui| {
                    ui.set_min_width(width - 2.*f32::from(inset));
                    if quick_setup {
                        ui.spacing_mut().item_spacing.y=2.;
                        layout_data::draw(ui,cx,Request::class("WM_MT_splash_quick_setup"));
                        return;
                    }
                    ui.columns(2, |cols| {
                        cols[0].weak("New File");
                        for &(label, name, icon) in APP_TEMPLATES {
                            if row(&mut cols[0], icon, label) {
                                selected = Some(invoke("wm.read_homefile", json!({"app_template":name})));
                            }
                        }
                        if recent.is_empty() {
                            cols[1].weak("Getting Started");
                            if row(&mut cols[1], "URL", "Manual") { selected = Some(preset("MANUAL")); }
                            for (label, path) in [("Support", "support"), ("User Communities", "community"), ("Get Involved", "get-involved")] {
                                if row(&mut cols[1], "URL", label) {
                                    selected = Some(op("wm.url_open", json!({"url":format!("https://www.blender.org/{path}/")})));
                                }
                            }
                            if row(&mut cols[1], "URL", "Blender Website") { selected = Some(preset("BLENDER")); }
                        } else {
                            cols[1].weak("Recent Files");
                            for file in recent.iter().take(5) {
                                let label = std::path::Path::new(file).file_name().and_then(|p| p.to_str()).unwrap_or(file);
                                if row(&mut cols[1], "FILE_BLEND", label) {
                                    selected = Some(op("wm.open_mainfile", json!({"filepath":file})));
                                }
                            }
                            if row(&mut cols[1], "VIEWZOOM", "More…") {
                                selected = Some(invoke("wm.search_single_menu", json!({"menu_idname":"TOPBAR_MT_file_open_recent"})));
                            }
                        }
                    });
                    ui.add_space(12.);
                    ui.separator();
                    ui.add_space(12.);
                    ui.columns(2, |cols| {
                        if row(&mut cols[0], "FILE_FOLDER", "Open…") {
                            selected = Some(invoke("wm.open_mainfile", json!({})));
                        }
                        if row(&mut cols[0], "RECOVER_LAST", "Recover Last Session") {
                            selected = Some(op("wm.recover_last_session", json!({})));
                        }
                        if row(&mut cols[1], "URL", "What's New") { selected = Some(preset("RELEASE_NOTES")); }
                        if row(&mut cols[1], "FUND", "Donate to Blender") { selected = Some(preset("FUND")); }
                    });
                });
            banner.clicked()
        });
    (modal.should_close() || modal.inner || selected.is_some(), selected)
}
