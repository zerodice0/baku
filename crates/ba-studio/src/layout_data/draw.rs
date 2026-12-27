//! Containers: rows, columns, splits, grids, boxes and panels, as `UILayout` arranges them.

use super::{Kind, Renderer, Style, field, geometry::{self, Size}, icons, rects, set_open};
use crate::client::{Client, OpContext, Write};
use crate::theme;
use ba_protocol::ui::{Node, Value};
use egui::{Align, Layout, Sense, Ui, vec2};
use serde_json::{Map, Value as Json, json};
use std::{rc::Rc, sync::Arc};

/// A modifier or constraint panel being dragged to a new place in its stack.
#[derive(Clone)]
struct DraggedPanel {
    collection: String,
    name: String,
    index: i64,
}

#[derive(Clone)]
struct DraggedLayoutPanel {
    parent: egui::Id,
    panel: String,
}

/// Items that only set context and take no room.
fn invisible(node: &Node) -> bool {
    matches!(node.kind.as_str(), "context_pointer_set" | "context_string_set")
}

fn visible_children(node: &Node) -> impl Iterator<Item = (usize, &Node)> {
    node.children.iter().enumerate().filter(|(_, child)| !invisible(child))
}

fn row_spacer(node: &Node) -> bool {
    node.kind == "separator_spacer" ||
        node.kind == "row" && node.children.iter().any(row_spacer)
}

pub(super) fn text_width(ui: &Ui, text: &str) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let font = egui::TextStyle::Button.resolve(ui.style());
    ui.painter().layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE).size().x
}

pub(super) fn header_menu_width(ui: &Ui, text: &str, icon: &str) -> f32 {
    if text.is_empty() {
        return theme::UNIT;
    }
    let ppp = ui.pixels_per_point();
    let padding = if icons::shown(icon) { 1.10 } else { 0.75 };
    ((text_width(ui, text) * ppp).ceil() + (theme::UNIT * padding * ppp).ceil()) / ppp
}

pub(super) fn estimate(ui: &Ui, node: &Node, style: &Style) -> Size {
    estimate_with(ui, node, style, geometry::metrics(ui))
}

fn estimate_with(ui: &Ui, node: &Node, style: &Style, metrics: rects::Metrics) -> Size {
    let inner = style.inherit(node);
    let unit = metrics.points(metrics.unit);
    let h = metrics.points((metrics.unit as f32 * inner.scale_y) as i32);
    let known = |w, fixed| Size::new(w * inner.scale_x, h, fixed);
    let icon = node.str("icon");
    let text = node.get("text").and_then(Value::as_str).unwrap_or_else(|| node.str("label"));
    let variable = matches!(style.kind, Kind::Header | Kind::Menu) ||
        !node.str("alignment").is_empty() && node.str("alignment") != "EXPAND";
    let text_button = |padding| {
        if text.is_empty() && icons::shown(icon) { known(unit, true) }
        else if variable { known(text_width(ui, text) + padding, false) }
        else { known(unit * 10.0, false) }
    };
    let mut size = match node.kind.as_str() {
        "row" | "split" | "header" | "panel_header" | "panel_preset" => {
            let mut sizes = visible_children(node).map(|(_, child)| estimate_with(ui, child, &inner, metrics));
            if let Some(first) = sizes.next() {
                let space = metrics.points(metrics.spacing(if node.kind == "split" { geometry::ROW_SPACE } else { row_gap(node) }));
                sizes.fold(first, |size, next| Size::new(size.width + next.width + space,
                    size.height.max(next.height), size.fixed && next.fixed))
            } else { Size::new(0.0, 0.0, true) }
        }
        "column" | "box" | "layout" | "region" | "panel_body" | "column_flow" | "grid_flow" | "list_item" => {
            let mut size = Size::new(0.0, 0.0, true);
            let mut count = 0;
            for (_, child) in visible_children(node) {
                let child = estimate_with(ui, child, &inner, metrics);
                size = Size::new(size.width.max(child.width), size.height + child.height, size.fixed && child.fixed);
                count += 1;
            }
            if count > 1 { size.height += metrics.points(metrics.spacing(column_gap(node)) * (count - 1)); }
            if node.kind == "box" && style.kind != Kind::Header {
                size.width += 2.0 * f32::from(geometry::BOX_SPACE);
                size.height += 2.0 * f32::from(geometry::BOX_SPACE);
            }
            size
        }
        "label" if icon == "BLANK1" && text.is_empty() => known(unit, true),
        "label" => known(if icons::shown(icon) { unit } else { 0.0 } + text_width(ui, text) + 5.0, true),
        "separator" => Size::new(unit * 0.3 * factor(node), unit * 0.3 * factor(node), true),
        "separator_spacer" => Size::new(0.0, 0.0, false),
        "prop_decorator" => known(unit, true),
        "menu" if style.kind == Kind::Header => known(header_menu_width(ui, text, icon), true),
        "menu" | "popover" => text_button(if icons::shown(icon) { 22.0 } else { 12.0 }),
        "operator" | "operator_menu_hold" | "prop_enum" | "operator_menu_enum" => text_button(25.0),
        "prop" | "textbox" | "prop_menu_enum" | "prop_with_menu" | "prop_with_popover" => {
            match node.str("type") {
                "BOOLEAN" if node.flag("icon_only", false) || text.is_empty() => known(unit, true),
                "FLOAT" | "INT" if variable => known(if text.is_empty() { unit * 3.0 } else { unit * 5.0 }, false),
                "ENUM" if node.flag("expand", false) => {
                    let mut width = 0.0;
                    let mut count = 0;
                    for item in node.get("items").map(Value::list).unwrap_or_default() {
                        if item.list().first().and_then(Value::as_str).unwrap_or_default().is_empty() { continue; }
                        let text = item.list().get(1).and_then(Value::as_str).unwrap_or_default();
                        width += if node.flag("icon_only", false) { unit } else { text_width(ui, text) + unit };
                        count += 1;
                    }
                    if style.kind == Kind::Header { known(width.max(unit), true) }
                    else if style.row { known(unit * 10.0, false) }
                    else { Size::new(unit * 10.0, h * (count as f32).max(1.0), false) }
                }
                "ENUM" if node.flag("icon_only", false) => known(unit * 1.6, true),
                "ENUM" if variable => {
                    let item_width = |name: &str, icon: &str| text_width(ui, name)
                        + unit * if icons::shown(icon) { 2.0 } else { 1.75 };
                    let width = if text.is_empty() {
                        node.get("items").map(Value::list).unwrap_or_default().iter().map(field::Item::read)
                            .filter(|item| !item.id.is_empty())
                            .map(|item| item_width(item.name, item.icon)).fold(0.0, f32::max)
                    } else {
                        item_width(text, icon)
                    };
                    // A dynamic list may expose only its stored identifier.
                    let selected = node.get("value").and_then(Value::as_str).unwrap_or_default();
                    known(if width > 0.0 { width } else { item_width(selected, icon) }, false)
                }
                "STRING" if node.str("subtype") == "SEARCH" => known(unit * 6.0, true),
                _ => text_button(30.0),
            }
        }
        _ => known(unit * 10.0, false),
    };
    if !matches!(node.kind.as_str(), "row" | "split" | "header" | "panel_header" | "panel_preset" | "column" | "box"
        | "layout" | "region" | "panel_body" | "column_flow" | "grid_flow" | "list_item")
        && matches!(node.str("type"), "FLOAT" | "INT")
        && let Some(Value::List(elements)) = node.get("value")
        && !elements.is_empty()
    {
        size.height *= elements.len() as f32;
    }
    if let Some(units) = node.num("ui_units_x").filter(|units| *units > 0.0) {
        size.width = (units as f32 * unit).floor();
        size.fixed = true;
    }
    if let Some(units) = node.num("ui_units_y").filter(|units| *units > 0.0) {
        size.height = (units as f32 * unit).floor();
    }
    size
}

fn factor(node: &Node) -> f32 {
    node.num("factor").unwrap_or(1.0).max(0.0) as f32
}

fn row_gap(node: &Node) -> f32 {
    if node.flag("align", false) { 0.0 } else { geometry::ROW_SPACE }
}

fn column_gap(node: &Node) -> f32 {
    if node.flag("align", false) { 0.0 } else { geometry::COLUMN_SPACE }
}

#[derive(Clone, Default)]
struct HeaderMeasure {
    width: f32,
    spacer_ends: Vec<f32>,
}

impl Renderer<'_, '_> {
    pub(super) fn root(&mut self, ui: &mut Ui, root: &Node, style: &mut Style) {
        let mut style = style.inherit(root);
        let metrics = geometry::metrics(ui);
        ui.spacing_mut().interact_size.y = metrics.points(metrics.unit);
        if style.kind == Kind::Header {
            self.header_row(ui, root, &mut style);
        } else {
            if style.kind == Kind::Menu {
                ui.set_min_width(estimate(ui, root, &style).width.min(ui.ctx().content_rect().width()));
            }
            self.column(ui, root, &mut style);
        }
        if let Some(errors) = root.get("errors") {
            ui.weak("⚠").on_hover_ui(|ui| {
                for error in errors.list().iter().filter_map(Value::as_str) {
                    ui.label(error);
                }
            });
        }
    }

    pub(super) fn children(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let previous = style.panel_parent;
        let parent = ui.id().with("panel-order");
        let movable = |node: &Node| {
            node.kind == "panel" && !node.flag("hide_header", false) && !node.str("idname").is_empty()
                && node.get("drag").is_none()
        };
        let has_panels = style.kind == Kind::Panel && node.children.iter().any(movable);
        if has_panels {
            style.panel_parent = Some(parent);
        }
        let mut order = has_panels.then(|| ui.data(|data| data.get_temp::<Arc<Vec<String>>>(parent))).flatten();
        if has_panels && order.is_none() && ui.input(|i| i.pointer.primary_down()) {
            let initial = Arc::new(node.children.iter().filter(|child| movable(child))
                .map(|child| child.str("idname").to_owned()).collect());
            ui.data_mut(|data| data.insert_temp(parent, Arc::clone(&initial)));
            order = Some(initial);
        }
        let ordered = order.as_deref().map(|order| {
            order.iter().filter_map(move |id| node.children.iter().find(|child| movable(child) && child.str("idname") == id))
                .chain(node.children.iter().filter(move |child| movable(child) && !order.iter().any(|id| child.str("idname") == id)))
        });
        let mut ordered = ordered.into_iter().flatten();
        for (index, mut child) in node.children.iter().enumerate() {
            if has_panels && movable(child) {
                child = ordered.next().unwrap_or(child);
                let id = child.str("idname");
                ui.push_id(id, |ui| self.node(ui, child, style));
            } else if invisible(child) {
                self.node(ui, child, style);
            } else {
                ui.push_id(index, |ui| self.node(ui, child, style));
            }
        }
        style.panel_parent = previous;
    }

    pub(super) fn node(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        match node.kind.as_str() {
            "context_pointer_set" => {
                if let Some(data) = node.get("data").and_then(Value::as_str) {
                    Rc::make_mut(&mut style.members).insert(node.str("name").to_owned(), data.into());
                }
                return;
            }
            "context_string_set" => {
                // Members are expressions, so a string is quoted.
                let quoted = Json::String(node.str("value").to_owned()).to_string();
                Rc::make_mut(&mut style.members).insert(node.str("name").to_owned(), quoted.into());
                return;
            }
            _ => {}
        }
        let mut inner = style.inherit(node);
        let enabled = node.flag("enabled", true);
        let active = node.flag("active", true);
        let alert = node.flag("alert", false);
        let search_miss = node.flag("search_miss", false);
        let scale_x = node.num("scale_x").unwrap_or(0.0) as f32;
        let scale_y = node.num("scale_y").unwrap_or(0.0) as f32;
        let units_x = node.num("ui_units_x").unwrap_or(0.0) as f32;
        let units_y = node.num("ui_units_y").unwrap_or(0.0) as f32;
        if enabled && active && !alert && !search_miss && scale_x <= 0.0 && scale_y <= 0.0 && units_x <= 0.0 && units_y <= 0.0 {
            return self.item(ui, node, &mut inner);
        }
        ui.scope(|ui| {
            if search_miss {
                ui.multiply_opacity(0.5);
            }
            if !enabled {
                ui.disable();
            }
            if !active {
                ui.visuals_mut().override_text_color = Some(ui.visuals().weak_text_color());
            }
            if alert {
                let error = ui.visuals().error_fg_color;
                ui.visuals_mut().override_text_color = Some(error);
                ui.visuals_mut().widgets.inactive.weak_bg_fill = error.gamma_multiply(0.45);
            }
            if scale_y > 0.0 {
                let metrics = geometry::metrics(ui);
                ui.spacing_mut().interact_size.y = metrics.points((ui.spacing().interact_size.y * metrics.scale * scale_y) as i32);
            }
            if scale_x > 0.0 {
                ui.spacing_mut().interact_size.x *= scale_x;
                ui.spacing_mut().button_padding.x *= scale_x;
            }
            if units_y > 0.0 {
                let metrics = geometry::metrics(ui);
                ui.spacing_mut().interact_size.y = metrics.points((units_y * metrics.unit as f32) as i32);
            }
            if units_x > 0.0 {
                ui.set_width(units_x * theme::UNIT);
            }
            self.item(ui, node, &mut inner);
        });
    }

    fn item(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        match node.kind.as_str() {
            "header" | "panel_header" | "panel_preset" => self.header_row(ui, node, style),
            "row" | "list_item" => self.row(ui, node, style),
            "column" | "layout" | "region" | "panel_body" | "menu_pie" => self.column(ui, node, style),
            "column_flow" => self.flow(ui, node, style),
            "grid_flow" => self.grid(ui, node, style, node.flag("row_major", false)),
            "split" => self.split(ui, node, style),
            "box" => {
                let padding = if style.kind == Kind::Header { 0 } else { geometry::BOX_SPACE };
                egui::Frame::new().inner_margin(egui::Margin::same(padding))
                    .fill(theme::BOX).corner_radius(4).show(ui, |ui| self.column(ui, node, style));
            }
            "panel" => self.panel(ui, node, style),
            "label" if node.str("icon") == "BLANK1" && node.str("text").is_empty() => {
                ui.allocate_exact_size(vec2(theme::UNIT * style.scale_x, theme::UNIT * style.scale_y), Sense::hover());
            }
            "label" => self.label(ui, node),
            "link" => {
                let url = node.str("url");
                let text = node.str("text");
                ui.hyperlink_to(if text.is_empty() { url } else { self.translate(text) }, url);
            }
            "separator" => {
                let horizontal = ui.layout().is_horizontal();
                let metrics = geometry::metrics(ui);
                let ratio = if horizontal || style.kind == Kind::Menu { 0.3 } else { 0.45 };
                let width = metrics.points((metrics.unit as f32 * factor(node) * ratio) as i32);
                if node.str("type") == "LINE" || style.kind == Kind::Menu && !horizontal && node.str("type") != "SPACE" {
                    let (rect, _) = ui.allocate_exact_size(if horizontal {
                        vec2(width, ui.spacing().interact_size.y)
                    } else { vec2(ui.available_width(), width) }, Sense::hover());
                    let stroke = egui::Stroke::new(1.0, theme::EDGE);
                    if horizontal { ui.painter().vline(rect.center().x, rect.y_range(), stroke); }
                    else { ui.painter().hline(rect.x_range(), rect.center().y, stroke); }
                } else {
                    ui.add_space(width);
                }
            }
            "separator_spacer" => {
                ui.add_space(ui.spacing().item_spacing.x * 4.0);
            }
            "progress" => {
                let factor = node.num("factor").unwrap_or(0.0) as f32;
                if node.str("type") == "RING" {
                    ui.add(egui::Spinner::new());
                    ui.label(node.str("text"));
                } else {
                    ui.add(egui::ProgressBar::new(factor).text(node.str("text")));
                }
            }
            "prop" | "textbox" | "prop_menu_enum" | "prop_with_menu" | "prop_with_popover" => {
                self.property(ui, node, style);
            }
            "prop_enum" => self.prop_enum(ui, node, style),
            "props_enum" | "prop_tabs_enum" => self.enum_buttons(ui, node, style),
            "prop_search" => self.prop_search(ui, node, style),
            "prop_decorator" => {
                if style.decorate {
                    self.decorator(ui, node, style);
                }
            }
            "operator" | "operator_menu_hold" | "template_popup_confirm" => self.operator(ui, node, style),
            "operator_enum" => self.operator_enum(ui, node, style),
            "operator_menu_enum" => self.operator_menu_enum(ui, node, style),
            "menu" => self.menu(ui, node, style),
            "popover" => self.popover(ui, node, style),
            "popover_group" => self.popover_group(ui, node, style),
            "template_list" => self.list(ui, node, style),
            "error" => {
                ui.weak("⚠").on_hover_text(node.str("message"));
            }
            "project_splash_artwork" => super::project_splash::draw(ui, self.cx),
            kind if kind.starts_with("template_") => self.template(ui, node, style),
            _ => self.children(ui, node, style),
        }
    }

    fn label(&mut self, ui: &mut Ui, node: &Node) {
        let text = self.translate(node.str("text"));
        let label = egui::Label::new(text);
        let label = if node.flag("multiline", false) || node.flag("markdown", false) {
            label.wrap()
        } else {
            label.truncate()
        };
        icons::labeled(ui, node.str("icon"), text, label, Sense::hover());
    }

    /// Blender divides the region into equal segments, not the leftover width
    /// into equal gaps. For example, an Outliner search follows the region
    /// center regardless of how many controls occupy the left and right ends.
    fn header_row(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let viewport = ui.data(|data| data.get_temp::<f32>(ui.scope_id().with("header-width")));
        let spacers = node.children.iter().filter(|child| child.kind == "separator_spacer").count();
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.spacing_mut().button_padding = vec2(2.0, 1.0);
            let metrics = geometry::metrics(ui);
            ui.spacing_mut().interact_size.y = metrics.points(metrics.unit) * style.scale_y;
            ui.set_min_height(ui.spacing().interact_size.y);
            let id = ui.scope_id().with("header-measure");
            let mut measure = if spacers == 0 { HeaderMeasure::default() } else {
                ui.data_mut(|data| data.remove_temp::<HeaderMeasure>(id)).unwrap_or_default()
            };
            let valid = measure.spacer_ends.len() == spacers;
            measure.spacer_ends.resize(spacers, 0.0);
            let mut changed = !valid;
            let mut shift = 0.0;
            let mut spacer = 0;
            let start = ui.cursor().left();
            let mut gap = 0.0;
            for (index, child) in node.children.iter().enumerate() {
                if !invisible(child) {
                    ui.add_space(gap);
                    // The root header uses uiStyle.templatespace, not the row gap.
                    gap = if style.kind == Kind::Header && node.kind == "header" {
                        metrics.points(metrics.spacing(5.0))
                    } else { 0.0 };
                }
                if child.kind == "separator_spacer" {
                    let base = metrics.points((0.3 * metrics.unit as f32) as i32);
                    let end = ui.cursor().left() - start - shift + base;
                    let previous = measure.spacer_ends[spacer];
                    let step = if let Some(viewport) = viewport.filter(|width| valid && width.is_finite()) {
                        geometry::header_spacer_step(viewport, measure.width, previous,
                            measure.spacer_ends.get(spacer + 1).copied(), spacer, spacers, shift)
                    } else { 0.0 };
                    changed |= (end - previous).abs() >= 1.0;
                    measure.spacer_ends[spacer] = end;
                    spacer += 1;
                    shift += step;
                    ui.add_space(base + step);
                } else if invisible(child) {
                    self.node(ui, child, style);
                } else {
                    ui.push_id(index, |ui| self.node(ui, child, style));
                }
            }
            if spacers != 0 {
                let measured = (ui.cursor().left() - start - shift).max(0.0);
                changed |= (measured - measure.width).abs() >= 1.0;
                measure.width = measured;
                ui.data_mut(|data| data.insert_temp(id, measure));
                if changed { ui.ctx().request_repaint(); }
            }
        });
    }

    /// Allocate the shared property label column before reserving the decorator.
    pub(super) fn labelled(&mut self, ui: &mut Ui, label: &str, style: &Style, add: impl FnOnce(&mut Self, &mut Ui)) {
        if !style.split || style.property_heading {
            return add(self, ui);
        }
        let metrics = geometry::metrics(ui);
        let spacing = metrics.spacing(geometry::ROW_SPACE);
        let available = (metrics.size(ui.available_width()) - spacing - if style.decorate { metrics.unit } else { 0 }).max(0);
        let width = metrics.points(rects::split(available, 2, geometry::SPLIT_FACTOR).next().unwrap_or_default());
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let height = ui.spacing().interact_size.y;
            let (bounds, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            let mut caption = ui.new_child(egui::UiBuilder::new().id_salt("property_label").max_rect(bounds)
                .layout(Layout::right_to_left(Align::Center)));
            caption.set_clip_rect(ui.clip_rect().intersect(bounds));
            caption.add(egui::Label::new(label).truncate().selectable(false));
            ui.add_space(metrics.points(spacing));
            add(self, ui);
        });
    }

    fn row(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let heading = node.str("heading");
        if style.split && heading.is_empty() && node.flag("align", false)
            && let [values, locks] = node.children.as_slice()
            && self.locked_vector(ui, values, locks, style)
        {
            return;
        }
        if !heading.is_empty() {
            let heading = self.translate(heading).to_owned();
            if style.split && !style.property_heading {
                let mut inside = Style { property_heading: true, ..style.clone() };
                return self.labelled(ui, &heading, style, |this, ui| this.row_items(ui, node, &mut inside));
            }
            ui.label(heading);
        }
        self.row_items(ui, node, style);
    }

    fn row_items(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let mut style = Style { row: true, ..style.clone() };
        let style = &mut style;
        let metrics = geometry::metrics(ui);
        let alignment = match node.str("alignment") {
            "RIGHT" => rects::Alignment::Right, "CENTER" => rects::Alignment::Center,
            "" | "EXPAND" => rects::Alignment::Expand, _ => rects::Alignment::Left,
        };
        let gap = metrics.spacing(row_gap(node));
        if style.kind == Kind::Header {
            return ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = metrics.points(gap);
                self.children(ui, node, style);
            }).inner;
        }
        let mut sizes: Vec<_> = visible_children(node).map(|(_, child)| {
            let size = estimate_with(ui, child, style, metrics);
            let fixed_layout = size.fixed && matches!(child.kind.as_str(), "row" | "column" | "box" | "split" | "grid_flow" | "column_flow");
            rects::RowItem::new(metrics.size(size.width), size.fixed, fixed_layout)
        }).collect();
        if alignment == rects::Alignment::Expand && sizes.iter().all(|item| item.fixed) {
            for ((_, child), item) in visible_children(node).zip(&mut sizes) {
                if item.fixed_layout && matches!(child.str("alignment"), "RIGHT" | "CENTER") {
                    item.fixed = false;
                }
            }
        }
        let available = metrics.size(ui.available_width()).max(0);
        let joins = sizes.len().saturating_sub(1) as i32;
        let gap = if joins > 0 { gap.min(available / joins) } else { 0 };
        let room = available - gap * joins;
        let spacers = visible_children(node).filter(|(_, child)| row_spacer(child)).count();
        let resolved_align = if spacers == 0 { alignment } else { rects::Alignment::Left };
        let left = rects::row(&mut sizes, room, metrics.unit, resolved_align);
        if spacers != 0 {
            let mut extra = (room - sizes.iter().map(|item| item.width).sum::<i32>()).max(0);
            let mut remaining = spacers as i32;
            for ((_, child), item) in visible_children(node).zip(&mut sizes) {
                if row_spacer(child) {
                    let share = extra / remaining;
                    extra -= share;
                    remaining -= 1;
                    item.width += share;
                }
            }
        }
        let gap = metrics.points(gap);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(metrics.points(left));
            let mut widths = sizes.into_iter().map(|item| metrics.points(item.width.max(0)));
            for (index, child) in node.children.iter().enumerate() {
                if invisible(child) {
                    self.node(ui, child, style);
                } else if let Some(width) = widths.next() {
                    if child.kind == "separator_spacer" {
                        ui.add_space(width);
                    } else {
                        geometry::cell(ui, index, width, geometry::vertical(), |ui| self.node(ui, child, style));
                    }
                    if widths.len() != 0 { ui.add_space(gap); }
                }
            }
        });
    }

    pub(super) fn column(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let mut style = Style { row: false, ..style.clone() };
        let style = &mut style;
        let heading = self.translate(node.str("heading")).to_owned();
        let split_heading = style.split && !style.property_heading && !heading.is_empty();
        if !heading.is_empty() && !split_heading {
            ui.label(&heading);
        }
        let align = match node.str("alignment") { "RIGHT" => Align::Max, "CENTER" => Align::Center, _ => Align::Min };
        let justify = style.kind != Kind::Header && matches!(node.str("alignment"), "" | "EXPAND");
        let layout = Layout::top_down(align).with_cross_justify(justify);
        let draw = |this: &mut Self, ui: &mut Ui, style: &mut Style| {
            ui.with_layout(layout, |ui| {
                let metrics = geometry::metrics(ui);
                ui.spacing_mut().item_spacing.y = metrics.points(metrics.spacing(column_gap(node)));
                ui.spacing_mut().interact_size.y = metrics.points(metrics.size(ui.spacing().interact_size.y));
                this.children(ui, node, style);
            });
        };
        if split_heading {
            let mut inside = Style { property_heading: true, ..style.clone() };
            self.labelled(ui, &heading, style, |this, ui| draw(this, ui, &mut inside));
        } else {
            draw(self, ui, style);
        }
    }

    fn flow(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let metrics = geometry::metrics(ui);
        let width = metrics.size(ui.available_width()).max(0);
        let sizes: Vec<_> = visible_children(node).map(|(_, child)| {
            let size = estimate_with(ui, child, style, metrics);
            (metrics.size(size.width), metrics.size(size.height))
        }).collect();
        if sizes.is_empty() { return self.children(ui, node, style); }
        let max_width = sizes.iter().map(|size| size.0).max().unwrap_or(0).max(1);
        let wanted = node.num("columns").unwrap_or(0.0) as i32;
        let cols = if wanted > 0 { wanted } else { (width / max_width).clamp(1, sizes.len() as i32) };
        let height = sizes.iter().map(|size| size.1).sum::<i32>() / cols;
        let origin = ui.available_rect_before_wrap().min;
        let x_space = metrics.spacing(geometry::ROW_SPACE);
        let y_space = metrics.spacing(geometry::COLUMN_SPACE);
        let room = (width - x_space * (cols - 1)).max(0);
        let (mut column, mut x, mut y, mut max_h) = (0, 0, 0, 0);
        let mut widths_left = room;
        let mut col_width = widths_left / cols;
        let mut used_height = 0;
        let mut sizes = sizes.into_iter();
        for (index, child) in node.children.iter().enumerate() {
            if invisible(child) { self.node(ui, child, style); continue; }
            let Some((preferred, estimate)) = sizes.next() else { break };
            let width = if matches!(node.str("alignment"), "" | "EXPAND") { col_width } else { preferred.min(col_width) };
            let width = metrics.points(width);
            let at = origin + vec2(metrics.points(x), metrics.points(y));
            let bounds = egui::Rect::from_min_max(at, egui::pos2(at.x + width, ui.max_rect().bottom()));
            let mut cell = ui.new_child(egui::UiBuilder::new().id_salt(index).max_rect(bounds).layout(geometry::vertical()));
            cell.set_width(width);
            cell.set_clip_rect(ui.clip_rect().intersect(bounds));
            self.node(&mut cell, child, style);
            y += metrics.size(cell.min_rect().height()) + y_space;
            max_h = max_h.max(y);
            used_height += estimate;
            if column + 1 < cols && used_height >= height {
                x += col_width + x_space;
                y = 0;
                widths_left -= col_width;
                column += 1;
                col_width = widths_left / (cols - column);
                used_height = 0;
            }
        }
        ui.advance_cursor_after_rect(egui::Rect::from_min_size(origin, vec2(metrics.points(width), metrics.points(max_h))));
    }

    fn grid(&mut self, ui: &mut Ui, node: &Node, style: &mut Style, row_major: bool) {
        let metrics = geometry::metrics(ui);
        let sizes: Vec<_> = visible_children(node).map(|(_, child)| {
            let size = estimate_with(ui, child, style, metrics);
            (metrics.size(size.width) as f32, metrics.size(size.height))
        }).collect();
        let count = sizes.len();
        if count == 0 { return self.children(ui, node, style); }
        let width = metrics.size(ui.available_width()).max(0);
        let wanted = node.num("columns").unwrap_or(0.0) as i64;
        let weight: f32 = sizes.iter().map(|size| size.0).sum();
        let average = if weight == 0.0 { 0.0 } else {
            sizes.iter().map(|size| size.0 * size.0).sum::<f32>() / weight
        };
        let (columns, rows) = geometry::grid_axes(count, wanted, width as f32, average, row_major);
        let locate = |pos: usize| if row_major { (pos % columns, pos / columns) } else { (pos / rows, pos % rows) };
        let mut weights = vec![(0.0, 0.0); columns];
        let mut heights = vec![0; rows];
        for (position, (width, height)) in sizes.into_iter().enumerate() {
            let (col, row) = locate(position);
            weights[col].0 += width * width;
            weights[col].1 += width;
            heights[row] = heights[row].max(height);
        }
        if node.flag("even_rows", false) {
            let max = heights.iter().copied().max().unwrap_or(0);
            heights.fill(max);
        }
        let gap_x = metrics.spacing(geometry::ROW_SPACE);
        let gap_y = metrics.spacing(geometry::COLUMN_SPACE);
        let room = (width - gap_x * (columns - 1) as i32).max(0);
        let even = node.flag("even_columns", false);
        let column_weight = |&(square, sum): &(f32, f32)| if even || sum == 0.0 { 1.0 } else { square / sum };
        let total: f32 = weights.iter().map(column_weight).sum();
        let origin = ui.available_rect_before_wrap().min;
        let mut column_rects = Vec::with_capacity(columns);
        let mut x = 0;
        let mut remaining = room;
        for (col, weight) in weights.iter().enumerate() {
            let w = if even { remaining / (columns - col) as i32 }
                else if col + 1 == columns { remaining }
                else { (room as f32 * column_weight(weight) / total) as i32 };
            column_rects.push((origin.x + metrics.points(x), metrics.points(w)));
            x += w + gap_x;
            remaining -= w;
        }
        let mut row_y = Vec::with_capacity(rows);
        let mut y = 0;
        for &height in &heights {
            row_y.push(origin.y + metrics.points(y));
            y += height + gap_y;
        }
        let mut cursor = 0;
        for (index, child) in node.children.iter().enumerate() {
            if invisible(child) { self.node(ui, child, style); continue; }
            let (column, row) = locate(cursor);
            cursor += 1;
            let (x, width) = column_rects[column];
            let bounds = egui::Rect::from_min_size(egui::pos2(x, row_y[row]), vec2(width, metrics.points(heights[row])));
            let mut cell = ui.new_child(egui::UiBuilder::new().id_salt(index).max_rect(bounds).layout(geometry::vertical()));
            cell.set_clip_rect(ui.clip_rect().intersect(bounds));
            cell.set_width(width);
            self.node(&mut cell, child, style);
        }
        ui.allocate_exact_size(vec2(metrics.points(width), metrics.points(y - gap_y)), Sense::hover());
    }

    fn split(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let count = visible_children(node).count();
        if count == 0 { return self.children(ui, node, style); }
        let metrics = geometry::metrics(ui);
        let joins = (count - 1) as i32;
        let gap = metrics.spacing(geometry::ROW_SPACE);
        let room = metrics.size(ui.available_width()) - gap * joins;
        let gap = metrics.points(gap);
        let mut widths = rects::split(room, count, node.num("factor").unwrap_or(0.0) as f32);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (index, child) in node.children.iter().enumerate() {
                if invisible(child) { self.node(ui, child, style); continue; }
                if let Some(width) = widths.next() {
                    geometry::cell(ui, index, metrics.points(width), geometry::vertical(), |ui| self.node(ui, child, style));
                    if widths.len() > 0 { ui.add_space(gap); }
                }
            }
        });
    }

    fn panel(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let idname = node.str("idname");
        if self.skip.contains(&idname) {
            return;
        }
        let hidden = node.flag("hide_header", false);
        let open = node.flag("open", true);
        let search_match = node.flag("search_match", false);
        let header = node.children.iter().find(|child| child.kind == "panel_header");
        let preset = node.children.iter().find(|child| child.kind == "panel_preset");
        let body = node.children.iter().find(|child| child.kind == "panel_body");
        let nested = style.panel_depth != 0;
        let inline = idname.is_empty() && node.str("label").is_empty();
        let category = node.str("category");
        let can_pin = !nested && style.region == "UI" && !category.is_empty() && !idname.is_empty();
        let pin_region = (self.cx.client.window(), self.cx.area);
        let pinned = can_pin && self.cx.client.layouts.pinned.get(&pin_region).is_some_and(|pins| pins.contains_key(idname));
        let parent = style.panel_parent;
        // A panel whose open state is a property of the item it shows.
        let open_owner = match node.str("open_owner") {
            "" if idname.is_empty() || node.str("open_id").is_empty() => node.str("owner"),
            owner => owner,
        };
        let open_id = match node.str("open_id") {
            "" => node.str("id"),
            id => id,
        };
        let drag = node.get("drag").and_then(|drag| {
            Some(DraggedPanel {
                collection: drag.get("collection")?.as_str()?.to_owned(),
                name: drag.get("name")?.as_str()?.to_owned(),
                index: drag.get("index")?.as_i64()?,
            })
        });
        let framed = !hidden && !inline && style.kind == Kind::Panel;
        let outer = ui.next_widget_position();
        let width = ui.available_width();
        let background = framed.then(|| ui.painter().add(egui::Shape::Noop));
        let match_header = (framed && search_match && !nested).then(|| ui.painter().add(egui::Shape::Noop));
        let metrics = geometry::metrics(ui);
        let widget_unit = metrics.points(metrics.unit);
        let header_pixels = if inline { metrics.unit } else { metrics.unit * 5 / 4 };
        let header_height = metrics.points(header_pixels);
        let header_top = metrics.points((header_pixels - metrics.unit + 1) / 2);
        let header_bottom = header_height - header_top - widget_unit;
        let toggle = |this: &mut Self, ui: &Ui| {
            if !style.searching && !open_owner.is_empty() && !open_id.is_empty() {
                this.cx.client.write(open_id, vec![Write::new(open_owner, open_id, (!open).into())]);
            } else if !idname.is_empty() {
                set_open(this.cx, idname, !open, style.searching);
            }
            ui.ctx().request_repaint();
        };
        let response = ui.scope(|ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.0;
            if !hidden {
                let bounds = egui::Rect::from_min_size(outer, vec2(width, header_height));
                let (rect, header_response) = ui.allocate_exact_size(bounds.size(), Sense::click());
                let mut head = ui.new_child(egui::UiBuilder::new().id_salt("title")
                    .max_rect(egui::Rect::from_min_max(rect.left_top() + vec2(5.0, header_top),
                        rect.right_bottom() - vec2(5.0, header_bottom)))
                    .layout(Layout::left_to_right(Align::Center)));
                head.set_clip_rect(ui.clip_rect().intersect(rect));
                if style.searching && !search_match { head.multiply_opacity(0.5); }
                head.spacing_mut().item_spacing.x = 0.0;
                head.spacing_mut().button_padding = vec2(2.0, 1.0);
                head.set_min_height(widget_unit);
                let arrow = if open { "TRIA_DOWN" } else { "TRIA_RIGHT" };
                let mut clicked = head.add(egui::Button::new(icons::rich(&head, arrow, "")).frame(false)
                    .min_size(vec2(15.0, widget_unit))).clicked();
                let mut header_style = style.clone();
                header_style.kind = Kind::Header;
                header_style.split = false;
                header_style.emboss = false;
                if let Some(header) = header {
                    self.node(&mut head, header, &mut header_style);
                }
                let right = rect.right() - 5.0;
                let grip = !nested && !inline;
                let mut tail = ui.new_child(egui::UiBuilder::new().id_salt("header-end")
                    .max_rect(egui::Rect::from_min_max(egui::pos2(head.cursor().left(), rect.top() + header_top),
                        egui::pos2(right, rect.bottom() - header_bottom)))
                    .layout(Layout::right_to_left(Align::Center)));
                tail.set_clip_rect(ui.clip_rect().intersect(rect));
                if style.searching && !search_match { tail.multiply_opacity(0.5); }
                tail.spacing_mut().item_spacing.x = 0.0;
                tail.spacing_mut().button_padding = vec2(2.0, 1.0);
                if grip {
                    let response = tail.add(egui::Button::new(icons::rich(&tail, "GRIP", "")).frame(false).sense(Sense::drag()));
                    if let Some(drag) = &drag {
                        response.dnd_set_drag_payload(drag.clone());
                    } else if let Some(parent) = parent.filter(|_| response.drag_started()) {
                        response.dnd_set_drag_payload(DraggedLayoutPanel { parent, panel: idname.to_owned() });
                    }
                }
                if pinned && tail.add(egui::Button::new(icons::rich(&tail, "PINNED", "")).frame(false)).clicked() {
                    self.cx.client.layouts.pinned.entry(pin_region).or_default().remove(idname);
                }
                if let Some(preset) = preset {
                    let x = tail.cursor().right();
                    let estimate = estimate(&tail, preset, &header_style).width.max(theme::UNIT);
                    let left = (x - estimate).max(head.cursor().left());
                    let rect = egui::Rect::from_min_max(egui::pos2(left, tail.cursor().top()), egui::pos2(x, tail.cursor().bottom()));
                    let mut contents = tail.new_child(egui::UiBuilder::new().id_salt("preset").max_rect(rect)
                        .layout(Layout::left_to_right(Align::Center)));
                    contents.set_clip_rect(ui.clip_rect().intersect(rect));
                    self.node(&mut contents, preset, &mut header_style);
                    tail.advance_cursor_after_rect(rect);
                }
                let label = self.translate(node.str("label"));
                let label_bounds = egui::Rect::from_min_max(head.cursor().min,
                    egui::pos2(tail.cursor().right().max(head.cursor().left()), rect.bottom()));
                let mut title = head.new_child(egui::UiBuilder::new().id_salt("label").max_rect(label_bounds));
                title.set_clip_rect(ui.clip_rect().intersect(label_bounds));
                if !label.is_empty() {
                    clicked |= title.add(egui::Label::new(label).truncate().selectable(false).sense(Sense::click())).clicked();
                }
                if can_pin {
                    header_response.context_menu(|ui| {
                        let title = if pinned { "Unpin" } else { "Pin" };
                        if ui.button(title).clicked() {
                            let pins = self.cx.client.layouts.pinned.entry(pin_region).or_default();
                            if pinned { pins.remove(idname); }
                            else { pins.insert(idname.to_owned(), category.to_owned()); }
                            ui.close();
                        }
                    });
                }
                if clicked || header_response.clicked() {
                    if can_pin && ui.input(|i| i.modifiers.shift) {
                        let pins = self.cx.client.layouts.pinned.entry(pin_region).or_default();
                        if pinned { pins.remove(idname); }
                        else { pins.insert(idname.to_owned(), category.to_owned()); }
                        ui.ctx().request_repaint();
                    } else {
                        toggle(self, ui);
                    }
                }
            }
            if let Some(body) = body.filter(|_| open) {
                let pad = if hidden { 0 } else if nested { 7 } else { 8 };
                // Header-less Properties panels still reserve panelspace in the layout.
                let top = if hidden && style.region == "WINDOW" && idname.ends_with("_context") { 0 }
                    else if hidden && style.region != "WINDOW" { 0 }
                    else if inline { 2 } else { 8 };
                let bottom = if hidden && style.region == "WINDOW" { 8 } else { top };
                let mut body_style = style.clone();
                if idname == "VIEW3D_PT_transform" { body_style.driver_sampling = true; }
                if !hidden { body_style.panel_depth += 1; }
                egui::Frame::new().inner_margin(egui::Margin { left: pad, right: pad, top, bottom })
                    .show(ui, |ui| {
                        let width = ui.available_width();
                        geometry::cell(ui, "body", width, geometry::vertical(), |ui| self.node(ui, body, &mut body_style));
                    });
            }
        }).response;
        if !hidden && ui.rect_contains_pointer(response.rect) && !ui.ctx().egui_wants_keyboard_input()
            && ui.input_mut(|input| input.modifiers == egui::Modifiers::NONE
                && input.consume_key(egui::Modifiers::NONE, egui::Key::A))
        {
            toggle(self, ui);
        }
        if let Some(background) = background {
            let rect = egui::Rect::from_min_max(outer, egui::pos2(outer.x + width, response.rect.bottom()));
            let fill = if nested { if open { theme::PANEL_SUB_BODY } else { egui::Color32::TRANSPARENT } }
                else if open { theme::PANEL_BODY } else { theme::PANEL_HEADER };
            let stroke = if nested { egui::Stroke::NONE } else { egui::Stroke::new(1.0, theme::PANEL_OUTLINE) };
            ui.painter().set(background, egui::epaint::RectShape::new(rect, 4.0, fill, stroke, egui::StrokeKind::Inside));
        }
        if let Some(header) = match_header {
            let lower = if open { 0 } else { 4 };
            let radius = egui::CornerRadius { nw: 4, ne: 4, sw: lower, se: lower };
            ui.painter().set(header, egui::epaint::RectShape::filled(
                egui::Rect::from_min_size(outer, vec2(width, header_height)), radius, theme::SELECTED));
        }
        if let Some(parent) = parent.filter(|_| drag.is_none() && !nested && !inline) {
            let below = ui.input(|input| input.pointer.hover_pos().is_some_and(|pos| pos.y >= response.rect.center().y));
            if let Some(moved) = response.dnd_hover_payload::<DraggedLayoutPanel>()
                && moved.parent == parent && moved.panel != idname
            {
                let y = if below { response.rect.bottom() } else { response.rect.top() };
                ui.painter().hline(response.rect.x_range(), y, ui.visuals().selection.stroke);
            }
            if let Some(moved) = response.dnd_release_payload::<DraggedLayoutPanel>()
                && moved.parent == parent && moved.panel != idname
                && let Some(mut order) = ui.data(|data| data.get_temp::<Arc<Vec<String>>>(parent))
                && let Some(old) = order.iter().position(|item| *item == moved.panel)
            {
                let items = Arc::make_mut(&mut order);
                let item = items.remove(old);
                if let Some(at) = items.iter().position(|item| item == idname) {
                    items.insert(at + usize::from(below), item);
                    ui.data_mut(|data| data.insert_temp(parent, order));
                    ui.ctx().request_repaint();
                }
            }
        }
        let (Some(drag), Some(info)) = (drag, node.get("drag")) else { return };
        if let Some(moved) = response.dnd_hover_payload::<DraggedPanel>()
            && moved.collection == drag.collection
            && moved.index != drag.index
        {
            let y = if moved.index < drag.index { response.rect.bottom() } else { response.rect.top() };
            ui.painter().hline(response.rect.x_range(), y, ui.visuals().selection.stroke);
        }
        if let Some(moved) = response.dnd_release_payload::<DraggedPanel>()
            && moved.collection == drag.collection
            && moved.index != drag.index
        {
            let operator = info.get("move_op").and_then(Value::as_str).unwrap_or_default();
            let argument = info.get("move_arg").and_then(Value::as_str).unwrap_or_default();
            if operator.is_empty() || argument.is_empty() {
                return;
            }
            let mut args = json!({"index": drag.index});
            args[argument] = moved.name.clone().into();
            if operator.starts_with("constraint.") {
                args["owner"] = if drag.collection.contains("pose") { "BONE" } else { "OBJECT" }.into();
            }
            let item = format!("{}.get({})", drag.collection, Json::String(moved.name.clone()));
            let mut members = Map::new();
            members.insert(argument.to_owned(), Client::rna_path(&item));
            self.cx.client.op_in(operator, args, OpContext {
                area: self.cx.area, region: "WINDOW", exec: "EXEC_DEFAULT", members: Json::Object(members),
            });
        }
    }
}
