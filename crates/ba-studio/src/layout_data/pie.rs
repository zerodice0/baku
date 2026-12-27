//! Pie menus: the slots of a menu's `menu_pie`, in Blender's order
//! (left, right, bottom, top, then the corners).

use super::{Action, Decoded, Kind, Renderer, Request, Style};
use crate::client::Write;
use crate::editor::Cx;
use ba_protocol::ui::{Node, Value};
use egui::Ui;
use serde_json::{Map, Value as Json, json};

/// What choosing a slot does.
pub(crate) enum Pick {
    Run(Action),
    Write(Write),
    /// The slot holds a layout of its own; this is its position in the pie.
    Draw(usize),
}

pub(crate) struct Menu {
    pub title: String,
    pub slots: Vec<Option<(String, Pick)>>,
    record: Decoded,
}

fn find(node: &Node) -> Option<&Node> {
    if node.kind == "menu_pie" {
        return Some(node);
    }
    node.children.iter().find_map(find)
}

/// The pie of the menu class `name`; `None` while its record is on the way.
pub(crate) fn menu(cx: &mut Cx<'_>, name: &str) -> Option<Menu> {
    let mut request = Request::class(name);
    request.what = "menu";
    let record = super::record(cx, request, &Map::new())?;
    let mut title = super::label(name).unwrap_or(name).to_owned();
    let mut slots = Vec::new();
    if let Ok(root) = &*record {
        if let Some(label) = root.get("label").and_then(Value::as_str).filter(|l| !l.is_empty()) {
            title = label.to_owned();
        }
        let pie = find(root).unwrap_or(root);
        for (position, node) in pie.children.iter().enumerate() {
            slot(node, position, &mut slots);
        }
    }
    Some(Menu { title, slots, record })
}

fn text(node: &Node, or: &str) -> String {
    node.get("text").and_then(Value::as_str).filter(|t| !t.is_empty())
        .or_else(|| node.get("label").and_then(Value::as_str))
        .unwrap_or(or)
        .to_owned()
}

fn run(node: &Node, id: &str, args: Json) -> Pick {
    let exec = if node.str("context").starts_with("EXEC") { "EXEC_DEFAULT" } else { "INVOKE_DEFAULT" };
    Pick::Run(Action { id: id.to_owned(), args, exec, context: Json::Null })
}

fn enum_slot(node: &Node, value: &str, label: String, slots: &mut Vec<Option<(String, Pick)>>) {
    let next = match node.get("value") {
        Some(Value::List(set)) => {
            let mut next: Vec<Json> = set.iter().filter(|v| v.as_str() != Some(value)).map(Value::to_json).collect();
            if next.len() == set.len() {
                next.push(value.into());
            }
            Json::Array(next)
        }
        _ => value.into(),
    };
    slots.push(Some((label, Pick::Write(Write::new(node.str("owner"), node.str("id"), next)))));
}

fn slot(node: &Node, position: usize, slots: &mut Vec<Option<(String, Pick)>>) {
    let items = || node.get("items").map(Value::list).unwrap_or_default().iter()
        .map(super::field::Item::read).filter(|item| !item.id.is_empty());
    match node.kind.as_str() {
        "separator" => slots.push(None),
        "context_pointer_set" | "context_string_set" => {}
        "operator" | "operator_menu_hold" => {
            if node.flag("missing", false) || !node.flag("poll", true) {
                slots.push(None);
                return;
            }
            let args = node.get("args").map_or_else(|| json!({}), Value::to_json);
            slots.push(Some((text(node, node.str("idname")), run(node, node.str("idname"), args))));
        }
        "operator_enum" => {
            for item in items() {
                let mut args = node.get("args").map_or_else(|| json!({}), Value::to_json);
                args[node.str("property")] = item.id.into();
                slots.push(Some((item.name.to_owned(), run(node, node.str("idname"), args))));
            }
        }
        "menu" => slots.push(Some((text(node, node.str("menu")),
            run(node, "wm.call_menu_pie", json!({"name": node.str("menu")}))))),
        "prop_enum" => {
            let value = node.get("enum_value").or_else(|| node.get("value")).and_then(Value::as_str).unwrap_or_default();
            let label = items().find(|item| item.id == value).map_or(value, |item| item.name);
            enum_slot(node, value, text(node, label), slots);
        }
        "props_enum" => {
            for item in items() {
                enum_slot(node, item.id, item.name.to_owned(), slots);
            }
        }
        "prop" if node.str("type") == "ENUM" && node.flag("expand", false) => {
            for item in items() {
                enum_slot(node, item.id, item.name.to_owned(), slots);
            }
        }
        "prop" if node.str("type") == "BOOLEAN" => {
            let on = node.get("value").and_then(Value::as_bool).unwrap_or(false);
            slots.push(Some((text(node, node.str("id")),
                Pick::Write(Write::new(node.str("owner"), node.str("id"), (!on).into())))));
        }
        _ => slots.push(Some((String::new(), Pick::Draw(position)))),
    }
}

/// Draws the layout of a `Pick::Draw` slot.
pub(crate) fn draw_slot(ui: &mut Ui, cx: &mut Cx<'_>, menu: &Menu, position: usize) {
    let Ok(root) = &*menu.record else { return };
    let Some(node) = find(root).unwrap_or(root).children.get(position) else { return };
    let mut style = Style::root(Kind::Popover, "WINDOW", &Map::new());
    egui::Frame::popup(ui.style()).show(ui, |ui| {
        Renderer::new(ui, cx).node(ui, node, &mut style);
    });
}
