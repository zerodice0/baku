use super::{Kind, Renderer, Request, Style, draw, record, sidebar_categories};
use crate::{editor::Cx, theme};
use egui::{Align, Color32, Layout, Pos2, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, pos2};
use serde_json::Map;

/// Draw the right-aligned UI region over its owner, including its category rail.
pub(crate) fn sidebar(ui: &mut Ui, cx: &mut Cx<'_>, request: Request<'_>, category: &mut String) {
    sidebar_with(ui, cx, request, category, &[], |_, _, _| {});
}

pub(crate) fn sidebar_with(ui: &mut Ui, cx: &mut Cx<'_>, request: Request<'_>, category: &mut String,
    extra: &[&str], draw_extra: impl FnOnce(&mut Ui, &mut Cx<'_>, &str))
{
    let (available, history) = sidebar_categories(cx, Request { category: "", ..request });
    let tabs: Vec<_> = extra.iter().copied().chain(available.iter().map(String::as_str)
        .filter(|tab| !extra.contains(tab))).collect();
    let key = ui.scope_id().with(("sidebar-category-pending", request.region));
    let revision = cx.client.revision();
    let pending = ui.data_mut(|data| {
        let (name, at) = data.get_temp::<(String, u64)>(key)?;
        if at != revision || history.first() == Some(&name) || !tabs.contains(&name.as_str()) {
            data.remove::<(String, u64)>(key);
            return None;
        }
        Some(name)
    });
    let active = pending.as_deref()
        .or_else(|| history.iter().map(String::as_str).find(|name| tabs.contains(name)))
        .or_else(|| tabs.first().copied());
    if let Some(active) = active && category.as_str() != active {
        active.clone_into(category);
    }
    let bounds = ui.available_rect_before_wrap();
    // File, Project and Preferences hide singleton category rails in Blender.
    let hide_singleton = matches!(request.space, "FILE_BROWSER" | "PROJECT" | "PREFERENCES");
    let rail_width = if tabs.len() > usize::from(hide_singleton) { theme::UNIT.min(bounds.width()) } else { 0.0 };
    let edge = bounds.right() - rail_width;
    let rail = Rect::from_min_max(pos2(edge, bounds.top()), bounds.max);
    if rail_width > 0.0 {
        cycle_tab(ui, &tabs, category, bounds);
        let mut strip = ui.new_child(UiBuilder::new().id_salt("panel-categories").max_rect(rail));
        strip.set_clip_rect(ui.clip_rect().intersect(rail));
        draw_tabs(&mut strip, &tabs, category, rail);
        if active != Some(category.as_str()) {
            ui.data_mut(|data| data.insert_temp(key, (category.clone(), revision)));
            select_sidebar_category(cx, request.region, category);
        }
    }
    let inner = Rect::from_min_max(bounds.min + Vec2::new(8.0, 2.0), pos2(edge - 8.0, bounds.bottom()));
    if !inner.is_positive() { return; }
    let mut pane = ui.new_child(UiBuilder::new().id_salt("panel-category-content").max_rect(inner)
        .layout(Layout::top_down(Align::Min)));
    pane.set_clip_rect(ui.clip_rect().intersect(inner));
    let area = cx.area;
    egui::ScrollArea::vertical().id_salt(("sidebar", area, category.as_str()))
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .auto_shrink([false, false]).show(&mut pane, |ui| {
            draw_extra(ui, cx, category);
            draw(ui, cx, Request { category: category.as_str(), ..request });
            let pinned: Vec<_> = cx.client.layouts.pinned.get(&(cx.client.window(), area)).into_iter()
                .flatten().filter(|(_, tab)| tab.as_str() != category.as_str() && tabs.contains(&tab.as_str()))
                .map(|(panel, tab)| (panel.clone(), tab.clone())).collect();
            for (panel, tab) in pinned {
                let members = Map::new();
                let Some(decoded) = record(cx, Request { category: &tab, ..request }, &members) else { continue };
                let Ok(root) = &*decoded else { continue };
                let Some(node) = root.children.iter().find(|node| node.str("idname") == panel) else { continue };
                ui.push_id(&panel, |ui| {
                    let mut style = Style::root(Kind::Panel, request.region, &members);
                    Renderer::new(ui, cx).node(ui, node, &mut style);
                });
            }
        });
}

pub(crate) fn select_sidebar_category(cx: &mut Cx<'_>, region: &str, category: &str) {
    let area = cx.area;
    let owner = format!("C.window.screen.areas[{area}].regions.find(r => r.type === '{region}')");
    cx.client.set(&owner, "active_panel_category", category.into());
}

fn cycle_tab(ui: &Ui, tabs: &[&str], category: &mut String, bounds: Rect) {
    if tabs.len() < 2 || !ui.rect_contains_pointer(bounds) || ui.ctx().egui_wants_keyboard_input() {
        return;
    }
    let (delta, wrap) = ui.input_mut(|input| {
        use egui::{Key, Modifiers};
        if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab) {
            (-1, true)
        } else if input.consume_key(Modifiers::CTRL, Key::Tab) {
            (1, true)
        } else {
            let wheel = input.events.iter().find_map(|event| match event {
                egui::Event::MouseWheel { delta, modifiers, .. } if modifiers.ctrl && delta.y != 0.0 =>
                    Some(if delta.y > 0.0 { -1 } else { 1 }),
                _ => None,
            });
            (wheel.unwrap_or_default(), false)
        }
    });
    if delta != 0 {
        let current = tabs.iter().position(|tab| *tab == category.as_str()).unwrap_or_default() as isize;
        let count = tabs.len() as isize;
        let next = current + delta;
        let next = if wrap { next.rem_euclid(count) } else { next.clamp(0, count - 1) };
        if next != current { *category = tabs[next as usize].to_owned(); }
    }
}

fn draw_tabs(ui: &mut Ui, tabs: &[&str], category: &mut String, rail: Rect) {
    let translations = theme::Translations::get(ui.ctx());
    egui::ScrollArea::vertical().scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.add_space(4.0);
            for &tab in tabs {
                let text = translations.as_ref().map_or(tab, |language| language.message("", tab));
                let active = category.as_str() == tab;
                let tint = if active { theme::FOREGROUND } else { theme::SUBDUED };
                let font = egui::TextStyle::Button.resolve(ui.style());
                let galley = ui.painter().layout_no_wrap(text.to_owned(), font, tint);
                let (rect, response) = ui.allocate_exact_size(egui::vec2((rail.width() - 3.0).max(0.0), galley.size().x.ceil() + 16.0), Sense::click());
                if ui.is_rect_visible(rect) {
                    let color = if active { theme::HEADER } else if response.hovered() { theme::HOVER } else { theme::TAB };
                    ui.painter().rect(rect, 4.0, color, Stroke::new(1.0, theme::EDGE), egui::StrokeKind::Inside);
                    let offset = galley.size();
                    let origin = rect.center() + egui::vec2(offset.y / 2.0, -offset.x / 2.0);
                    let mut shape = egui::epaint::TextShape::new(Pos2::new(origin.x, origin.y), galley, Color32::WHITE);
                    shape.angle = std::f32::consts::FRAC_PI_2;
                    ui.painter().add(shape);
                }
                response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, active, text));
                if response.clicked() { *category = tab.to_owned(); }
            }
        });
}
