//! `template_list` with its filter box and resize grip, and the tree templates.

use super::{Renderer, Style, icons};
use crate::client::Write;
use crate::theme;
use ba_protocol::ui::{Node, Value};
use egui::{Button, Layout, Align, Sense, Ui, UiBuilder, pos2, vec2};
use serde_json::{Value as Json, json};

#[derive(Clone, Default)]
struct ListState {
    options: bool,
    filter: String,
    invert: bool,
    alphabetical: bool,
    reverse: bool,
    /// The height the grip was dragged to.
    rows: Option<f32>,
}

/// The name a row shows: its `name` field, else its first text.
fn row_name(node: &Node) -> Option<&str> {
    if node.kind.starts_with("prop") && node.str("id") == "name" {
        return node.get("value").and_then(Value::as_str);
    }
    node.children.iter().find_map(row_name)
        .or_else(|| (node.kind == "label").then(|| node.str("text")).filter(|text| !text.is_empty()))
}

impl Renderer<'_, '_> {
    pub(super) fn list(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let active_owner = node.str("active_owner");
        let active_id = node.str("active_id");
        let active = node.num("active_index").map(|index| index as i64);
        let id = egui::Id::new(("studio.list", self.cx.area, node.str("listtype_name"), node.str("list_id"),
            node.str("owner"), node.str("id")));
        let mut state = ui.data(|data| data.get_temp::<ListState>(id)).unwrap_or_default();
        let needle = state.filter.to_lowercase();
        let mut shown: Vec<&Node> = node.children.iter()
            .filter(|row| needle.is_empty()
                || row_name(row).unwrap_or_default().to_lowercase().contains(&needle) != state.invert)
            .collect();
        if state.alphabetical {
            shown.sort_by_cached_key(|row| row_name(row).unwrap_or_default().to_lowercase());
        }
        if state.reverse {
            shown.reverse();
        }
        let grid = node.str("type") == "GRID";
        let line = ui.spacing().interact_size.y + 2.0;
        let least = node.num("rows").filter(|&rows| rows > 0.0).unwrap_or(5.0) as f32;
        let most = node.num("maxrows").filter(|&rows| rows > 0.0).map_or(least.max(5.0), |rows| rows as f32);
        let rows = state.rows.unwrap_or_else(|| (shown.len() as f32).clamp(least, most.max(least)));
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let scroll = egui::ScrollArea::vertical().id_salt(id).max_height(rows * line).auto_shrink([false, false]);
            if grid {
                scroll.show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for row in &shown {
                            let index = row.num("index").unwrap_or(-1.0) as i64;
                            ui.allocate_ui_with_layout(vec2(theme::UNIT * 4.0, line), Layout::top_down(Align::Center), |ui| {
                                let chosen = active == Some(index);
                                let name = row_name(row).unwrap_or_default();
                                if ui.add(Button::selectable(chosen, name).truncate()).clicked() && !active_owner.is_empty() {
                                    self.cx.client.write(active_id, vec![Write::new(active_owner, active_id, index.into())]);
                                }
                            });
                        }
                    });
                });
                return;
            }
            scroll.show_rows(ui, line - ui.spacing().item_spacing.y, shown.len(), |ui, range| {
                for row in &shown[range] {
                    let index = row.num("index").unwrap_or(-1.0) as i64;
                    let (rect, response) = ui.allocate_exact_size(
                        vec2(ui.available_width(), line - ui.spacing().item_spacing.y), Sense::click());
                    if active == Some(index) {
                        ui.painter().rect_filled(rect, 3.0, ui.visuals().selection.bg_fill);
                    } else if response.hovered() {
                        ui.painter().rect_filled(rect, 3.0, ui.visuals().faint_bg_color);
                    }
                    // Widgets added after the row take the pointer before it does.
                    let mut content = ui.new_child(UiBuilder::new().id_salt(("row", index)).max_rect(rect)
                        .layout(Layout::left_to_right(Align::Center)));
                    content.set_clip_rect(rect.intersect(ui.clip_rect()));
                    let mut inner = style.inherit(row);
                    self.children(&mut content, row, &mut inner);
                    if response.clicked() && !active_owner.is_empty() {
                        self.cx.client.write(active_id, vec![Write::new(active_owner, active_id, index.into())]);
                    }
                }
            });
        });
        ui.horizontal(|ui| {
            let arrow = if state.options { "⏷" } else { "⏵" };
            if ui.add(Button::new(arrow).frame(false)).on_hover_text("Show filtering options").clicked() {
                state.options = !state.options;
            }
            let width = ui.available_width();
            let (rect, grip) = ui.allocate_exact_size(vec2(width, 8.0), Sense::drag());
            let ink = ui.style().interact(&grip).fg_stroke;
            for offset in [-2.0, 2.0] {
                let y = rect.center().y + offset;
                ui.painter().line_segment([pos2(rect.center().x - 12.0, y), pos2(rect.center().x + 12.0, y)], ink);
            }
            if grip.hovered() || grip.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            if grip.dragged() {
                state.rows = Some((rows + grip.drag_delta().y / line).max(1.0));
            }
        });
        if state.options {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut state.filter).hint_text("Search").desired_width(ui.available_width() - 80.0));
                ui.toggle_value(&mut state.invert, "⇆").on_hover_text("Invert the name filter");
                ui.toggle_value(&mut state.alphabetical, "A↓").on_hover_text("Sort by name");
                ui.toggle_value(&mut state.reverse, "⇅").on_hover_text("Reverse the order");
            });
        }
        ui.data_mut(|data| data.insert_temp(id, state));
    }

    /// Bone collections, shape keys, Grease Pencil layers and the other trees:
    /// rows of `list_item` with a depth and an open state.
    pub(super) fn tree(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let rows: Vec<&Node> = node.children.iter().filter(|child| child.kind == "list_item").collect();
        if rows.is_empty() {
            if node.children.is_empty() {
                return self.rows(ui, &node.kind);
            }
            return self.children(ui, node, style);
        }
        let kind = node.kind.as_str();
        let interface = format!("C.window.screen.areas[{}].spaces.active.edit_tree.interface.active", self.cx.area);
        let active = match kind {
            "template_bone_collection_tree" => "C.object.data.collections.active",
            "template_shape_key_tree" => "C.object.active_shape_key",
            "template_grease_pencil_layer_tree" => "C.object.data.layers.active??C.object.data.layer_groups.active",
            "template_node_tree_interface" => interface.as_str(),
            _ => "",
        };
        let items: Vec<&str> = rows.iter().map(|row| row.get("item").and_then(Value::as_str).unwrap_or("")).collect();
        let chosen = if active.is_empty() {
            Vec::new()
        } else {
            let key = format!("record:tree:{}:{kind}:{}", self.cx.area, items.len());
            let source = "const safe=e=>{try{return eval(e)}catch{return null}};const a=safe(params.active);\
                return params.items.map(e=>a!=null&&safe(e)===a)";
            self.cx.client.query(&key, source, json!({"active": active, "items": items}))
                .and_then(|result| result.as_ref().ok())
                .and_then(Json::as_array)
                .map(|flags| flags.iter().map(|flag| flag == true).collect())
                .unwrap_or_default()
        };
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (position, (row, item)) in rows.iter().zip(&items).enumerate() {
                let depth = row.num("depth").unwrap_or(0.0) as f32;
                let open = row.get("open").and_then(Value::as_bool);
                ui.push_id(position, |ui| {
                    let response = ui.horizontal(|ui| {
                        ui.add_space(depth * 12.0);
                        match open {
                            Some(open) => {
                                if ui.add(Button::new(if open { "⏷" } else { "⏵" }).frame(false)).clicked() {
                                    self.cx.client.write("is_expanded", vec![Write::new(item, "is_expanded", (!open).into())]);
                                }
                            }
                            None => ui.add_space(theme::UNIT * 0.8),
                        }
                        if chosen.get(position) == Some(&true) {
                            ui.visuals_mut().override_text_color = Some(ui.visuals().selection.stroke.color);
                        }
                        let mut inner = style.inherit(row);
                        if row.children.is_empty() {
                            let name = row.str("name");
                            icons::labeled(ui, row.str("icon"), name, egui::Label::new(name).selectable(false), Sense::hover());
                        } else {
                            self.children(ui, row, &mut inner);
                        }
                        let rest = ui.available_width().max(1.0);
                        ui.allocate_exact_size(vec2(rest, ui.spacing().interact_size.y), Sense::click()).1
                    });
                    if response.inner.clicked() && !item.is_empty() {
                        self.activate(kind, item);
                    }
                });
            }
        });
    }

    pub(super) fn activate(&mut self, kind: &str, item: &str) {
        let code = match kind {
            "template_bone_collection_tree" => "const i=eval(params.item);i.id_data.collections.active=i",
            "template_shape_key_tree" => {
                "const i=eval(params.item),o=C.object;\
                 o.active_shape_key_index=Array.from(o.data.shape_keys.key_blocks).indexOf(i)"
            }
            "template_grease_pencil_layer_tree" => {
                "const i=eval(params.item),d=i.id_data;\
                 if(Array.from(d.layers).includes(i))d.layers.active=i;else d.layer_groups.active=i"
            }
            "template_node_tree_interface" => "const i=eval(params.item);i.id_data.interface.active=i",
            _ => return,
        };
        self.cx.client.perform("Select", code, json!({"item": item}));
    }
}
