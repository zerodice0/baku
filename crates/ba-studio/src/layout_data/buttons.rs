//! Buttons: property items, operators, menus and popovers.

use super::field::{self, Field, Item, Look};
use super::{Action, Kind, Renderer, Request, Style, geometry, icons};
use crate::client::Client;
use crate::editor::HostRequest;
use crate::theme;
use ba_protocol::ui::{Node, Value};
use egui::containers::menu::{MenuButton, MenuConfig, SubMenuButton};
use egui::{Button, PopupCloseBehavior, Response, Ui, vec2};
use serde_json::{Map, Value as Json, json};

/// How long a button with a hold menu is pressed before the menu opens.
const HOLD_SECONDS: f64 = 0.4;

/// A menu or, inside a menu, a submenu.
fn open(ui: &mut Ui, button: Button<'_>, stays: bool, content: impl FnOnce(&mut Ui)) -> Response {
    let config = stays.then(|| MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside));
    if egui::containers::menu::is_in_menu(ui) {
        let mut menu = SubMenuButton::from_button(button.right_text(SubMenuButton::arrow_atom(None)));
        if let Some(config) = config {
            menu = menu.config(config);
        }
        menu.ui(ui, content).0
    } else {
        let mut menu = MenuButton::from_button(button);
        if let Some(config) = config {
            menu = menu.config(config);
        }
        menu.ui(ui, content).0
    }
}

fn python_call(idname: &str, args: Option<&Value>) -> String {
    let arguments = args.map(Value::entries).unwrap_or_default().iter()
        .map(|(name, value)| format!("{name}={}", value.to_json()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("bpy.ops.{idname}({arguments})")
}

impl Renderer<'_, '_> {
    pub(super) fn property(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let owner = node.str("owner");
        let id = node.str("id");
        if owner.is_empty() {
            return self.local_property(ui, node, style);
        }
        if node.flag("missing", false) {
            ui.weak(node.get("text").and_then(Value::as_str).unwrap_or(id));
            return;
        }
        if node.get("value").is_none() {
            // Add-on layouts name properties without their values.
            let options = crate::fields::Options {
                label: node.get("text").and_then(Value::as_str),
                slider: node.flag("slider", false),
                expand: node.flag("expand", false),
                index: node.num("index").filter(|&i| i >= 0.0).map(|i| i as usize),
            };
            return crate::fields::property(ui, self.cx, owner, id, options);
        }
        let panel = node.str("panel");
        let menu = node.str("menu");
        if panel.is_empty() && menu.is_empty() {
            return self.field(ui, &Field { owner, id, node }, style);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let available = (ui.available_width() - theme::UNIT).max(0.0);
            let room = if style.kind == Kind::Header {
                super::draw::estimate(ui, node, style).width.min(available)
            } else {
                available
            };
            geometry::cell(ui, "field", room, geometry::vertical(), |ui| self.field(ui, &Field { owner, id, node }, style));
            if !panel.is_empty() {
                open(ui, Button::new("⏷"), true, |ui| {
                    ui.set_min_width(theme::UNIT * 11.0);
                    self.class_contents(ui, "class", panel, Kind::Popover, style);
                });
            } else {
                open(ui, Button::new("⏷"), false, |ui| {
                    self.class_contents(ui, "menu", menu, Kind::Menu, style);
                });
            }
        });
    }

    /// Blender pairs each component's value with its lock in split transform rows.
    pub(super) fn locked_vector(&mut self, ui: &mut Ui, values: &Node, locks: &Node, style: &Style) -> bool {
        let owner = values.str("owner");
        let Some(elements) = values.get("value").map(Value::list) else { return false };
        let Some(lock_values) = locks.get("value").map(Value::list) else { return false };
        if values.kind != "prop" || locks.kind != "prop" || owner.is_empty() || locks.str("owner") != owner
            || !matches!(values.str("type"), "FLOAT" | "INT") || locks.str("type") != "BOOLEAN"
            || !locks.str("id").starts_with("lock_") || !(2..=4).contains(&elements.len())
            || elements.len() != lock_values.len()
        {
            return false;
        }
        let field = Field { owner, id: values.str("id"), node: values };
        let lock = Field { owner, id: locks.str("id"), node: locks };
        let style = Style { decorate: values.flag("use_property_decorate", style.decorate), ..style.clone() };
        let caption = self.translate(values.get("text").and_then(Value::as_str).unwrap_or_else(|| values.str("label"))).to_owned();
        let axes = if matches!(values.str("subtype"), "QUATERNION" | "AXISANGLE") {
            ["W", "X", "Y", "Z"]
        } else {
            ["X", "Y", "Z", "W"]
        };
        ui.vertical(|ui| {
            if values.flag("search_miss", false) && locks.flag("search_miss", false) { ui.multiply_opacity(0.5); }
            ui.spacing_mut().item_spacing.y = 0.0;
            for (index, flag) in lock_values.iter().enumerate() {
                let axis = axes[index];
                let caption = if index == 0 && !caption.is_empty() { format!("{caption} {axis}") } else { axis.to_owned() };
                ui.push_id(index, |ui| self.labelled(ui, &caption, &style, |this, ui| {
                    let buttons = if style.decorate { 2.0 } else { 1.0 };
                    let width = (ui.available_width() - buttons * theme::UNIT).max(0.0);
                    let look = Look { index: Some(index), emboss: style.emboss, connected: Some((index, elements.len())), ..Look::default() };
                    let mut sink = this.locals.as_deref_mut();
                    geometry::cell(ui, "value", width, geometry::vertical(), |ui| {
                        field::widget(ui, this.cx, &mut sink, &field, &look);
                    });
                    let icon = if flag.as_bool().unwrap_or(false) { "LOCKED" } else { "UNLOCKED" };
                    geometry::cell(ui, "lock", theme::UNIT, geometry::vertical(), |ui| {
                        field::widget(ui, this.cx, &mut sink, &lock, &Look { icon, toggle: true, emboss: false, ..look });
                    });
                    if style.decorate { field::decorator(ui, this.cx, &field, Some(index)); }
                }));
            }
        });
        true
    }

    fn field(&mut self, ui: &mut Ui, field: &Field<'_>, style: &Style) {
        let node = field.node;
        let label = self.translate(node.get("text").and_then(Value::as_str).unwrap_or_else(|| node.str("label"))).to_owned();
        let icon = match node.str("icon") {
            icon if icons::shown(icon) => icon,
            _ if field.id == "use_preview_range" && style.kind == Kind::Header => "PREVIEW_RANGE",
            _ if field.id == "use_snap" && style.kind == Kind::Header => "SNAP_OFF",
            icon => icon,
        };
        let boolean = field.kind() == "BOOLEAN" && !matches!(node.get("value"), Some(Value::List(_)));
        let asked = node.num("toggle").map_or_else(|| node.flag("toggle", false).then_some(true), |t| (t >= 0.0).then_some(t > 0.0));
        let toggle = boolean && asked.unwrap_or_else(|| icons::shown(icon));
        let look = Look {
            label: &label,
            icon,
            slider: node.flag("slider", false) || node.str("subtype") == "FACTOR",
            expand: node.flag("expand", false),
            toggle,
            icon_only: node.flag("icon_only", false) ||
                style.kind == Kind::Header && node.get("text").and_then(Value::as_str) == Some("") &&
                (node.flag("expand", false) || boolean && icons::shown(icon)),
            emboss: style.emboss,
            invert: node.flag("invert_checkbox", false),
            index: node.num("index").filter(|&i| i >= 0.0).map(|i| i as usize),
            connected: None,
            driver_sampling: style.driver_sampling,
        };
        if !style.split {
            let mut sink = self.locals.as_deref_mut();
            if style.kind == Kind::Header {
                let width = match field.kind() {
                    "FLOAT" | "INT" => Some((if look.label.is_empty() { 4.0 } else { 4.5 }) * theme::UNIT * style.scale_x),
                    "ENUM" if !look.expand => Some(super::draw::estimate(ui, node, style).width),
                    "STRING" if field.id.contains("search") || field.id == "filter_text" => Some(6.0 * theme::UNIT * style.scale_x),
                    _ => None,
                };
                if let Some(width) = width {
                    geometry::cell(ui, "header-field", width, geometry::vertical(), |ui| {
                        field::widget(ui, self.cx, &mut sink, field, &look);
                    });
                    return;
                }
            }
            field::widget(ui, self.cx, &mut sink, field, &look);
            return;
        }
        if look.index.is_none() && matches!(field.kind(), "FLOAT" | "INT")
            && !matches!(node.str("subtype"), "COLOR" | "COLOR_GAMMA")
            && let Some(Value::List(elements)) = node.get("value")
            && (2..=4).contains(&elements.len())
        {
            let count = elements.len();
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for index in 0..count {
                    let axis = field::axis(field, index);
                    let caption = if index == 0 && !label.is_empty() { format!("{label} {axis}") } else { axis.to_owned() };
                    ui.push_id(index, |ui| self.labelled(ui, &caption, style, |this, ui| {
                        let width = (ui.available_width() - if style.decorate { theme::UNIT } else { 0.0 }).max(0.0);
                        let look = Look { label: "", index: Some(index), connected: Some((index, count)), ..look };
                        geometry::cell(ui, "item", width, geometry::vertical(), |ui| {
                            let mut sink = this.locals.as_deref_mut();
                            field::widget(ui, this.cx, &mut sink, field, &look);
                        });
                        if style.decorate { field::decorator(ui, this.cx, field, Some(index)); }
                    }));
                }
            });
            return;
        }
        // Checkboxes keep their text beside the box, under an empty label column.
        let checkbox = boolean && !toggle;
        let column = if checkbox { "" } else { label.as_str() };
        let inside = Look { label: if checkbox || style.property_heading { &label } else { "" }, ..look };
        self.labelled(ui, column, style, |this, ui| {
            let room = if style.decorate {
                (ui.available_width() - theme::UNIT).max(0.0)
            } else {
                ui.available_width()
            };
            let layout = if inside.expand && field.kind() == "ENUM" && style.row {
                egui::Layout::left_to_right(egui::Align::Min)
            } else {
                geometry::vertical()
            };
            geometry::cell(ui, "field", room, layout, |ui| {
                let mut sink = this.locals.as_deref_mut();
                field::widget(ui, this.cx, &mut sink, field, &inside);
            });
            if style.decorate {
                field::decorator(ui, this.cx, field, inside.index);
            }
        });
    }

    /// An operator's own property, described inline and kept in the dialog.
    fn local_property(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let id = node.str("id");
        let (Some(Value::Map(rna)), Some(values)) = (node.get("rna"), self.locals.as_deref()) else {
            ui.weak(node.get("text").and_then(Value::as_str).unwrap_or(id));
            return;
        };
        let mut local = node.clone();
        local.props.retain(|(key, _)| !matches!(key.as_str(), "rna" | "value"));
        let mut range = [Value::Float(f64::MIN), Value::Float(f64::MAX)];
        for (key, value) in rna {
            match key.as_str() {
                "name" => local.set("label", value.clone()),
                "min" => range[0] = value.clone(),
                "max" => range[1] = value.clone(),
                _ => local.set(key, value.clone()),
            }
        }
        if local.get("range").is_none() {
            local.set("range", Value::List(range.to_vec()));
        }
        if let Some(value) = values.get(id) {
            local.set("value", Value::from_json(value));
        }
        if local.get("text").and_then(Value::as_str) == Some("") {
            local.props.retain(|(key, _)| key != "text");
        }
        self.field(ui, &Field { owner: "", id, node: &local }, style);
    }

    pub(super) fn prop_enum(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        // Add-on records give the item as `value` and no current value.
        let (value, current) = match node.get("enum_value") {
            Some(value) => (value.as_str(), node.get("value")),
            None => (node.get("value").and_then(Value::as_str), None),
        };
        let value = value.unwrap_or_default();
        let field = Field { owner: node.str("owner"), id: node.str("id"), node };
        let item = field::items(&field).find(|item| item.id == value);
        let label = node.get("text").and_then(Value::as_str).unwrap_or_else(|| item.map_or(value, |item| item.name));
        let label = self.translate(label);
        let icon = match node.str("icon") {
            "" | "NONE" => item.map_or("", |item| item.icon),
            icon => icon,
        };
        let chosen = current.is_some_and(|current| current.as_str() == Some(value)
            || current.list().iter().any(|flag| flag.as_str() == Some(value)));
        let response = ui.add(Button::selectable(chosen, icons::rich(ui, icon, label))
            .frame(style.emboss && style.kind != Kind::Menu));
        response.context_menu(|ui| field::context_menu(ui, self.cx, &field, None));
        if response.clicked() {
            let next = match current {
                Some(Value::List(set)) => {
                    let mut set: Vec<Value> = set.iter().filter(|flag| flag.as_str() != Some(value)).cloned().collect();
                    if !chosen {
                        set.push(Value::Str(value.to_owned()));
                    }
                    Value::List(set)
                }
                _ => Value::Str(value.to_owned()),
            };
            let mut sink = self.locals.as_deref_mut();
            field.commit(ui, self.cx, &mut sink, None, next);
            if style.kind == Kind::Menu {
                ui.close();
            }
        }
        response.on_hover_ui(|ui| {
            if let Some(item) = item.filter(|item| !item.description.is_empty()) {
                ui.label(item.description);
            }
            ui.weak(format!("Python: {}.{} = '{value}'", field.owner, field.id));
        });
    }

    pub(super) fn enum_buttons(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let field = Field { owner: node.str("owner"), id: node.str("id"), node };
        let look = Look {
            expand: true,
            emboss: style.emboss || node.kind == "prop_tabs_enum",
            icon_only: node.flag("icon_only", false),
            ..Look::default()
        };
        let mut sink = self.locals.as_deref_mut();
        if node.kind == "prop_tabs_enum" && node.str("expand_as") != "ROW" {
            ui.horizontal_wrapped(|ui| field::widget(ui, self.cx, &mut sink, &field, &look));
        } else {
            field::widget(ui, self.cx, &mut sink, &field, &look);
        }
    }

    pub(super) fn prop_search(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let owner = node.str("owner");
        let id = node.str("id");
        let search = node.str("search_owner");
        let collection = node.str("search_property");
        let field = Field { owner, id, node };
        let key = field.id_for(self.cx.area, None);
        let value = field.current(ui, key, None);
        let current = value.get("pointer").and_then(Value::as_str).or(value.as_str()).unwrap_or_default().to_owned();
        let pointer = node.str("type") == "POINTER";
        let text = self.translate(node.get("text").and_then(Value::as_str).unwrap_or_else(|| node.str("label"))).to_owned();
        let shown = if current.is_empty() && !style.split { text.clone() } else { current.clone() };
        let icon = node.str("icon");
        self.labelled(ui, &text, style, |this, ui| {
            ui.horizontal(|ui| {
                let button = Button::new(icons::rich(ui, icon, &shown)).truncate().right_text("⏷");
                let (response, picked) = field::picker(ui, button, |ui, needle| {
                    if let Some(items) = node.get("search_items").filter(|items| !matches!(items, Value::Null)) {
                        return field::rows(ui, needle, &current, items.list().iter().filter_map(Value::as_str));
                    }
                    let key = format!("record:search:{search}.{collection}");
                    let source = format!("return Array.from({search}.{collection}??[],i=>i.name)");
                    match this.cx.client.query(&key, &source, Json::Null) {
                        Some(Ok(names)) => {
                            field::rows(ui, needle, &current, names.as_array().into_iter().flatten().filter_map(Json::as_str))
                        }
                        Some(Err(error)) => {
                            ui.weak("⚠").on_hover_text(error);
                            None
                        }
                        None => {
                            ui.spinner();
                            None
                        }
                    }
                });
                response.context_menu(|ui| field::context_menu(ui, this.cx, &field, None));
                response.on_hover_ui(|ui| field::tooltip(ui, &field, None));
                if let Some(name) = picked {
                    if pointer {
                        let path = format!("{search}.{collection}.get({})", Json::String(name));
                        this.cx.client.set_path(owner, id, &path);
                    } else {
                        this.cx.client.set(owner, id, name.into());
                    }
                }
                if !current.is_empty() && !field.readonly() && ui.small_button("✕").on_hover_text("Unlink").clicked() {
                    let mut sink = this.locals.as_deref_mut();
                    let empty = if pointer { Value::Null } else { Value::Str(String::new()) };
                    field.commit(ui, this.cx, &mut sink, None, empty);
                }
            });
        });
    }

    pub(super) fn decorator(&mut self, ui: &mut Ui, node: &Node, _style: &Style) {
        let owner = node.str("owner");
        if owner.is_empty() {
            ui.add_space(theme::UNIT);
            return;
        }
        let field = Field { owner, id: node.str("id"), node };
        let index = node.num("index").filter(|&i| i >= 0.0).map(|i| i as usize);
        field::decorator(ui, self.cx, &field, index);
    }

    /// Runs an operator button, or hands it to the menu's caller.
    pub(super) fn invoke(&mut self, node: &Node, idname: &str, args: Json, style: &Style) {
        let exec = match node.str("context") {
            "EXEC_DEFAULT" => "EXEC_DEFAULT",
            "EXEC_REGION_WIN" => "EXEC_REGION_WIN",
            "EXEC_REGION_CHANNELS" => "EXEC_REGION_CHANNELS",
            "EXEC_REGION_PREVIEW" => "EXEC_REGION_PREVIEW",
            "EXEC_AREA" => "EXEC_AREA",
            "EXEC_SCREEN" => "EXEC_SCREEN",
            "INVOKE_DEFAULT" => "INVOKE_DEFAULT",
            "INVOKE_REGION_CHANNELS" => "INVOKE_REGION_CHANNELS",
            "INVOKE_REGION_PREVIEW" => "INVOKE_REGION_PREVIEW",
            "INVOKE_AREA" => "INVOKE_AREA",
            "INVOKE_SCREEN" => "INVOKE_SCREEN",
            _ => "INVOKE_REGION_WIN",
        };
        let members: Map<String, Json> = style.members.iter()
            .map(|(name, path)| (name.clone(), path.as_str().map_or_else(|| path.clone(), Client::rna_path)))
            .collect();
        let members = Json::Object(members);
        if let Some(picked) = self.picked.as_deref_mut() {
            *picked = Some(Action { id: idname.to_owned(), args, exec, context: members });
            return;
        }
        // The window runs it, so that it records the operator for redo and adds the event.
        let members = if members.as_object().is_some_and(Map::is_empty) { Json::Null } else { members };
        self.cx.host.push(HostRequest::Operator { id: idname.to_owned(), args, exec, region: style.region, members });
    }

    pub(super) fn operator(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let idname = node.str("idname");
        let text = self.translate(node.get("text").and_then(Value::as_str).unwrap_or_else(|| node.str("label"))).to_owned();
        let menu = style.kind == Kind::Menu;
        let mut button = icons::button(ui, node.str("icon"), &text)
            .frame(style.emboss && !menu)
            .selected(node.flag("depress", false));
        let shortcut = crate::keymap::shortcut(ui.ctx(), idname);
        if menu && let Some(shortcut) = &shortcut {
            button = button.shortcut_text(shortcut.as_str());
        }
        let usable = node.flag("poll", true) && !node.flag("missing", false);
        let response = ui.add_enabled(usable, button);
        let tooltip = |ui: &mut Ui| {
            let description = node.str("desc");
            if !description.is_empty() {
                ui.label(description);
            }
            if let Some(shortcut) = &shortcut {
                ui.weak(format!("Shortcut: {shortcut}"));
            }
            if node.flag("missing", false) {
                ui.weak("Operator is not available");
            }
            ui.weak(format!("Python: {}", python_call(idname, node.get("args"))));
        };
        let response = if usable { response.on_hover_ui(tooltip) } else { response.on_disabled_hover_ui(tooltip) };
        response.context_menu(|ui| {
            if ui.button("Copy Python Command").clicked() {
                ui.ctx().copy_text(python_call(idname, node.get("args")));
                ui.close();
            }
            if ui.button("Copy Operator ID").clicked() {
                ui.ctx().copy_text(idname.to_owned());
                ui.close();
            }
        });
        // Holding the button opens its menu instead of running it.
        let hold = node.str("menu");
        let mut held = false;
        if node.kind == "operator_menu_hold" && !hold.is_empty() {
            let since = ui.input(|i| i.pointer.press_start_time()).map(|start| ui.input(|i| i.time) - start);
            let id = response.id.with("hold");
            let pressed = response.is_pointer_button_down_on() && since.is_some_and(|seconds| seconds >= HOLD_SECONDS);
            if response.is_pointer_button_down_on() && !pressed {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            if pressed {
                ui.data_mut(|data| data.insert_temp(id, true));
            }
            let opened = ui.data(|data| data.get_temp::<bool>(id)).unwrap_or(false);
            if opened {
                held = true;
                let popup = egui::Popup::from_response(&response)
                    .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| self.class_contents(ui, "menu", hold, Kind::Menu, style));
                let closed = popup.is_none_or(|popup| popup.response.clicked_elsewhere() || popup.response.should_close());
                if closed && !pressed && !response.is_pointer_button_down_on() {
                    ui.data_mut(|data| data.remove::<bool>(id));
                }
            }
        }
        if node.kind == "template_popup_confirm" {
            let cancel = node.str("cancel_text");
            if ui.button(if cancel.is_empty() { "Cancel" } else { cancel }).clicked() {
                ui.close();
            }
        }
        if response.clicked() && !held {
            let args = node.get("args").map_or_else(|| json!({}), Value::to_json);
            self.invoke(node, idname, args, style);
            if menu || node.kind == "template_popup_confirm" {
                ui.close();
            }
        }
    }

    pub(super) fn operator_enum(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let idname = node.str("idname");
        let property = node.str("property");
        let icons_only = node.flag("icon_only", false);
        let usable = node.flag("poll", true) && !node.flag("missing", false);
        let frame = style.emboss && style.kind != Kind::Menu;
        for item in node.get("items").map(Value::list).unwrap_or_default().iter().map(Item::read) {
            if item.id.is_empty() {
                if item.name.is_empty() { ui.separator(); } else { ui.weak(item.name); }
                continue;
            }
            let name = self.translate(item.name);
            let text = if icons_only && icons::shown(item.icon) { "" } else { name };
            let response = ui.add_enabled(usable, Button::new(icons::rich(ui, item.icon, text)).frame(frame));
            let clicked = response.clicked();
            response.on_hover_ui(|ui| {
                ui.label(if item.description.is_empty() { item.name } else { item.description });
                ui.weak(format!("Python: bpy.ops.{idname}({property}='{}')", item.id));
            });
            if clicked {
                let mut args = node.get("args").map_or_else(|| json!({}), Value::to_json);
                args[property] = item.id.into();
                self.invoke(node, idname, args, style);
                if style.kind == Kind::Menu {
                    ui.close();
                }
            }
        }
    }

    pub(super) fn operator_menu_enum(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let text = self.translate(node.get("text").and_then(Value::as_str).unwrap_or_else(|| node.str("label"))).to_owned();
        let button = Button::new(icons::rich(ui, node.str("icon"), &text)).frame(style.emboss && style.kind == Kind::Panel);
        let mut inner = style.clone();
        inner.kind = Kind::Menu;
        open(ui, button, false, |ui| self.operator_enum(ui, node, &inner));
    }

    /// The contents of a menu or popover class; false when it draws nothing.
    pub(super) fn class_contents(&mut self, ui: &mut Ui, what: &str, name: &str, kind: Kind, parent: &Style) -> bool {
        let request = Request::new(what, parent.region, name);
        let strings: Map<String, Json> = parent.members.iter().filter(|(_, v)| v.is_string())
            .map(|(k, v)| (k.clone(), v.clone())).collect();
        let Some(decoded) = super::record(self.cx, request, &strings) else {
            ui.spinner();
            return true;
        };
        match &*decoded {
            Ok(root) if !root.children.is_empty() => {
                let mut style = Style::root(kind, parent.region, &strings);
                self.root(ui, root, &mut style);
                true
            }
            Ok(_) => {
                ui.weak("(empty)");
                false
            }
            Err(error) => {
                ui.weak("⚠").on_hover_text(error);
                false
            }
        }
    }

    pub(super) fn menu(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let name = node.str("menu");
        let title = node.get("text").and_then(Value::as_str).unwrap_or_else(|| super::label(name).unwrap_or(name));
        let title = self.translate(title).to_owned();
        let icon = node.str("icon");
        let mut button = icons::button(ui, icon, &title)
            .frame_when_inactive(style.emboss && style.kind == Kind::Panel);
        if style.kind == Kind::Header {
            button = button.min_size(vec2(super::draw::header_menu_width(ui, &title, icon), theme::UNIT));
        }
        if node.flag("missing", false) {
            ui.add_enabled(false, button);
            return;
        }
        open(ui, button, false, |ui| {
            self.class_contents(ui, "menu", name, Kind::Menu, style);
        });
    }

    pub(super) fn popover(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let name = node.str("panel");
        let title = node.get("text").and_then(Value::as_str).unwrap_or_else(|| super::label(name).unwrap_or(""));
        let title = self.translate(title).to_owned();
        let icon = node.str("icon");
        let icon = if title.is_empty() && !icons::shown(icon) { "TRIA_DOWN" } else { icon };
        let button = icons::button(ui, icon, &title).frame(style.emboss);
        open(ui, button, true, |ui| {
            ui.set_min_width(theme::UNIT * 11.0);
            self.class_contents(ui, "class", name, Kind::Popover, style);
        });
    }

    /// One popover per panel of a region's category, as the tool header shows them.
    pub(super) fn popover_group(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let context = node.str("context");
        let contexts: &[&str] = if context.is_empty() { &[] } else { std::slice::from_ref(&context) };
        let mut request = Request::region(node.str("region_type"));
        request.space = node.str("space_type");
        request.category = node.str("category");
        request.contexts = contexts;
        let Some(decoded) = super::record(self.cx, request, &Map::new()) else {
            ui.spinner();
            return;
        };
        let Ok(root) = &*decoded else { return };
        for panel in root.children.iter().filter(|child| child.kind == "panel") {
            let name = panel.str("idname");
            let title = self.translate(panel.str("label")).to_owned();
            open(ui, Button::new(title), true, |ui| {
                ui.set_min_width(theme::UNIT * 11.0);
                self.class_contents(ui, "class", name, Kind::Popover, style);
            });
        }
    }
}
