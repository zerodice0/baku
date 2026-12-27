//! Property buttons: the widget for each RNA type, Blender's state colours, tooltips,
//! the right-click menu, hover shortcuts and the gestures that span several fields.

use super::icons;
use crate::client::{Client, OpContext, Write};
use crate::editor::Cx;
use crate::fields::number;
use crate::theme;
use ba_protocol::ui::{Node, Value};
use egui::containers::menu::{MenuConfig, MenuButton, SubMenuButton};
use egui::{Align2, Button, Color32, Event, Id, Key, Modifiers, PointerButton, PopupCloseBehavior, Rect,
    Response, Sense, TextEdit, Ui, Vec2, vec2};
use serde_json::{Map, Value as Json, json};

/// A property a button shows: the expression for its data, its identifier and
/// the record node that carries its RNA description and value.
pub(crate) struct Field<'a> {
    pub owner: &'a str,
    pub id: &'a str,
    pub node: &'a Node,
}

/// How a `UILayout` call asked for the button to look.
#[derive(Clone, Copy, Default)]
pub(crate) struct Look<'a> {
    /// Text on the button; empty draws none.
    pub label: &'a str,
    pub icon: &'a str,
    pub slider: bool,
    pub expand: bool,
    pub toggle: bool,
    pub icon_only: bool,
    pub emboss: bool,
    pub invert: bool,
    pub connected: Option<(usize, usize)>,
    pub driver_sampling: bool,
    /// The array element shown.
    pub index: Option<usize>,
}

/// Where edits go when the property belongs to an operator's dialog.
pub(crate) type Sink<'a> = Option<&'a mut Map<String, Json>>;

/// A written value shown until the next record carries it.
#[derive(Clone)]
struct Pending {
    before: Value,
    value: Value,
    at: f64,
}

/// Toggles the pointer passed over while held: all get the first one's new value.
#[derive(Clone)]
struct Toggles {
    value: bool,
    touched: Vec<Id>,
    writes: Vec<(Id, Write, Value)>,
}

/// Number fields edited together: dragged over vertically, then changed sideways.
#[derive(Clone)]
struct Numbers {
    source: Id,
    delta: f64,
    sideways: bool,
    members: Vec<(Id, Write, f64)>,
}

const PENDING_SECONDS: f64 = 2.0;

fn toggles_id(ui: &Ui) -> Id { Id::new(("studio.toggle-gesture", ui.ctx().viewport_id())) }
fn numbers_id() -> Id { Id::new("studio.number-gesture") }

impl Field<'_> {
    pub(crate) fn kind(&self) -> &str { self.node.str("type") }

    pub(crate) fn readonly(&self) -> bool {
        self.node.flag("readonly", false) || self.owner.starts_with('@') || self.owner.starts_with("op:")
    }

    fn animatable(&self) -> bool {
        self.node.flag("animatable", false) && !self.readonly() && !self.owner.is_empty()
    }

    /// The key a write uses: custom properties are addressed as `["name"]`.
    fn key(&self) -> std::borrow::Cow<'_, str> {
        if self.id.starts_with('[')
            && let Ok(path) = serde_json::from_str::<Vec<String>>(self.id)
            && let [name] = path.as_slice()
        {
            return name.clone().into();
        }
        self.id.into()
    }

    pub(crate) fn id_for(&self, area: usize, index: Option<usize>) -> Id {
        Id::new(("studio.field", area, self.owner, self.id, index))
    }

    fn target(&self, index: Option<usize>, value: Json) -> Write {
        Write { index, ..Write::new(self.owner, &self.key(), value) }
    }

    /// `owner.property` as Blender's tooltips and Copy Data Path give it.
    fn path(&self, index: Option<usize>) -> String {
        let mut path = if self.id.starts_with('[') {
            format!("{}{}", self.owner, self.id)
        } else {
            format!("{}.{}", self.owner, self.id)
        };
        if let Some(index) = index {
            path.push_str(&format!("[{index}]"));
        }
        path
    }

    fn members(&self, index: Option<usize>) -> Json {
        json!({"button_pointer": Client::rna_path(self.owner), "button_prop": self.id,
            "button_prop_array_index": index.map_or(-1, |i| i as i64)})
    }

    fn original(&self, index: Option<usize>) -> &Value {
        static NULL: Value = Value::Null;
        let value = self.node.get("value").unwrap_or(&NULL);
        match index {
            Some(index) => value.list().get(index).unwrap_or(&NULL),
            None => value,
        }
    }

    /// The value to show: what was just written, else the record's.
    pub(crate) fn current(&self, ui: &Ui, id: Id, index: Option<usize>) -> Value {
        let original = self.original(index);
        if let Some(pending) = ui.data(|data| data.get_temp::<Pending>(id)) {
            if pending.before == *original && ui.input(|i| i.time) - pending.at < PENDING_SECONDS {
                return pending.value;
            }
            ui.data_mut(|data| data.remove::<Pending>(id));
        }
        original.clone()
    }

    fn pend(&self, ui: &Ui, id: Id, index: Option<usize>, value: Value) {
        let pending = Pending { before: self.original(index).clone(), value, at: ui.input(|i| i.time) };
        ui.data_mut(|data| data.insert_temp(id, pending));
    }

    pub(crate) fn commit(&self, ui: &Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, index: Option<usize>, value: Value) {
        if let Some(values) = sink {
            let json = value.to_json();
            match index {
                Some(index) => {
                    let array = values.entry(self.id.to_owned())
                        .or_insert_with(|| self.node.get("value").map_or_else(|| json!([]), Value::to_json));
                    if let Some(slot) = array.get_mut(index) {
                        *slot = json;
                    }
                }
                None => {
                    values.insert(self.id.to_owned(), json);
                }
            }
            return;
        }
        if self.readonly() {
            return;
        }
        self.pend(ui, self.id_for(cx.area, index), index, value.clone());
        cx.client.write(self.id, vec![self.target(index, value.to_json())]);
        if self.id == "search_filter" {
            // The region search lives in the session, not the authored revision.
            cx.client.invalidate(&format!("properties:tabs:{}", cx.area));
        }
    }

    fn point_at(&self, cx: &mut Cx<'_>, sink: &mut Sink<'_>, expression: String, name: &str) {
        match sink {
            Some(values) => {
                values.insert(self.id.to_owned(), name.into());
            }
            None => cx.client.set_path(self.owner, &self.key(), &expression),
        }
    }

    pub(crate) fn operate(&self, cx: &mut Cx<'_>, index: Option<usize>, operator: &str, args: Json) {
        cx.client.op_in(operator, args, OpContext {
            area: cx.area, region: "WINDOW", exec: "INVOKE_DEFAULT", members: self.members(index),
        });
    }
}

/// Commits the released toggle gesture after this window's widgets have processed input.
pub(crate) fn flush_gestures(ui: &Ui, client: &mut crate::client::Client) {
    if ui.input(|i| i.pointer.primary_down()) {
        return;
    }
    let id = toggles_id(ui);
    if let Some(gesture) = ui.data_mut(|data| data.remove_temp::<Option<Toggles>>(id)).flatten() {
        let time = ui.input(|i| i.time);
        let mut writes = Vec::with_capacity(gesture.writes.len());
        for (id, write, before) in gesture.writes {
            let pending = Pending { before, value: Value::Bool(gesture.value), at: time };
            ui.data_mut(|data| data.insert_temp(id, pending));
            writes.push(write);
        }
        let label = writes.first().map(|w| w.property.clone()).unwrap_or_default();
        client.write(&label, writes);
    }
}

fn lerp(a: Color32, b: Color32) -> Color32 {
    Color32::from_rgb((a.r() / 2) + (b.r() / 2), (a.g() / 2) + (b.g() / 2), (a.b() / 2) + (b.b() / 2))
}

/// The theme's animation, keyframe, driver and override colours, blended as Blender does.
fn state_color(node: &Node, index: Option<usize>) -> Option<Color32> {
    let state = node.get("state").and_then(|state| match state {
        Value::List(items) => match index {
            Some(index) => items.get(index).and_then(Value::as_str),
            None => items.iter().find_map(Value::as_str),
        },
        other => other.as_str(),
    });
    match state {
        Some("keyed") => Some(Color32::from_rgb(0xb3, 0xae, 0x36)),
        Some("animated") => Some(Color32::from_rgb(0x53, 0x99, 0x2e)),
        Some("driven") => Some(Color32::from_rgb(0x90, 0x00, 0xcc)),
        _ => node.flag("override", false).then_some(Color32::from_rgb(0x00, 0xc3, 0xc3)),
    }
}

fn tint(ui: &mut Ui, color: Color32) {
    let visuals = ui.visuals_mut();
    for widget in [&mut visuals.widgets.inactive, &mut visuals.widgets.hovered, &mut visuals.widgets.active,
        &mut visuals.widgets.open]
    {
        widget.weak_bg_fill = lerp(widget.weak_bg_fill, color);
        widget.bg_fill = lerp(widget.bg_fill, color);
    }
    let base = visuals.text_edit_bg_color.unwrap_or(visuals.extreme_bg_color);
    visuals.text_edit_bg_color = Some(lerp(base, color));
}

/// Draws the button of `field` and writes what the user changes.
pub(crate) fn widget(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>, look: &Look<'_>) -> Response {
    let index = look.index;
    let value = field.original(index);
    let readonly = field.readonly() && sink.is_none();
    ui.add_enabled_ui(!readonly, |ui| {
        let subtype = field.node.str("subtype");
        let array = matches!(value, Value::List(_));
        if let Some(color) = state_color(field.node, index).filter(|_| !array) {
            tint(ui, color);
        }
        match field.kind() {
            "BOOLEAN" if array => booleans(ui, cx, sink, field, look),
            "BOOLEAN" => boolean(ui, cx, sink, field, look, index, look.label),
            "INT" | "FLOAT" if array && matches!(subtype, "COLOR" | "COLOR_GAMMA") && matches!(value.list().len(), 3 | 4) => {
                color(ui, cx, sink, field)
            }
            "INT" | "FLOAT" if array => vector(ui, cx, sink, field, look),
            "INT" | "FLOAT" => numeric(ui, cx, sink, field, look, index, look.label),
            "ENUM" => enumeration(ui, cx, sink, field, look),
            "STRING" => string(ui, cx, sink, field, look),
            "POINTER" => pointer(ui, cx, sink, field, look),
            "COLLECTION" => ui.label(format!("{} items", value.get("length").and_then(Value::as_i64).unwrap_or(0))),
            _ => ui.label(value.as_str().unwrap_or(look.label)),
        }
    }).inner
}

/// The array indices a button acts on: its own element, or the whole property.
fn element_button(ui: &mut Ui, cx: &mut Cx<'_>, field: &Field<'_>, response: Response, index: Option<usize>) -> Response {
    if !field.owner.is_empty() {
        hover_keys(ui, cx, field, &response, index);
    }
    // An enum choice popup on this response already uses the default popup ID.
    egui::Popup::context_menu(&response).id(response.id.with("rna-context"))
        .show(|ui| context_menu(ui, cx, field, index));
    response.on_hover_ui(|ui| tooltip(ui, field, index))
}

pub(crate) fn tooltip(ui: &mut Ui, field: &Field<'_>, index: Option<usize>) {
    let description = field.node.str("desc");
    if !description.is_empty() {
        ui.label(description);
    }
    if let Some(shortcut) = crate::keymap::shortcut(ui.ctx(), "anim.keyframe_insert_button")
        && field.animatable()
    {
        ui.weak(format!("Insert Keyframe: {shortcut}"));
    }
    if field.readonly() {
        ui.weak("Read-only");
    }
    if !field.owner.is_empty() && !field.owner.starts_with('@') && !field.owner.starts_with("op:") {
        ui.weak(format!("Python: {}", field.path(index)));
    }
}

/// Blender's button shortcuts, taken while the pointer is over the button.
fn hover_keys(ui: &Ui, cx: &mut Cx<'_>, field: &Field<'_>, response: &Response, index: Option<usize>) {
    if !response.hovered() || ui.ctx().egui_wants_keyboard_input() {
        return;
    }
    let pressed = |modifiers, key| ui.input_mut(|i| i.consume_key(modifiers, key));
    let all = index.is_none();
    if field.animatable() {
        if pressed(Modifiers::ALT | Modifiers::SHIFT, Key::I) {
            field.operate(cx, index, "anim.keyframe_clear_button", json!({"all": all}));
        } else if pressed(Modifiers::ALT, Key::I) {
            field.operate(cx, index, "anim.keyframe_delete_button", json!({"all": all}));
        } else if pressed(Modifiers::NONE, Key::I) {
            field.operate(cx, index, "anim.keyframe_insert_button", json!({"all": all}));
        } else if pressed(Modifiers::COMMAND | Modifiers::ALT, Key::D) {
            field.operate(cx, index, "anim.driver_button_remove", json!({"all": all}));
        } else if pressed(Modifiers::COMMAND, Key::D) {
            field.operate(cx, index, "anim.driver_button_add", json!({}));
        } else if pressed(Modifiers::ALT, Key::K) {
            field.operate(cx, index, "anim.keyingset_button_remove", json!({"all": all}));
        } else if pressed(Modifiers::NONE, Key::K) {
            field.operate(cx, index, "anim.keyingset_button_add", json!({"all": all}));
        }
    }
    if pressed(Modifiers::NONE, Key::Backspace) {
        field.operate(cx, index, "ui.reset_default_button", json!({"all": all}));
    }
    if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::C) {
        ui.ctx().copy_text(field.path(index));
    }
    let copy = ui.input_mut(|i| {
        let count = i.events.len();
        i.events.retain(|event| !matches!(event, Event::Copy));
        count != i.events.len()
    });
    if copy {
        let value = field.current(ui, field.id_for(cx.area, index), index);
        ui.ctx().copy_text(match &value {
            Value::Str(text) => text.clone(),
            other => other.to_json().to_string(),
        });
    }
    let paste = ui.input_mut(|i| {
        let at = i.events.iter().position(|event| matches!(event, Event::Paste(_)))?;
        match i.events.remove(at) {
            Event::Paste(text) => Some(text),
            _ => None,
        }
    });
    if let Some(text) = paste
        && let Some(value) = parse(field, index, &text)
    {
        field.commit(ui, cx, &mut None, index, value);
    }
}

/// Pasted text as a value of the property's type.
fn parse(field: &Field<'_>, index: Option<usize>, text: &str) -> Option<Value> {
    let kind = field.kind();
    if matches!(field.original(index), Value::List(_)) {
        let json: Json = serde_json::from_str(text.trim()).ok()?;
        return (json.as_array()?.len() == field.original(index).list().len()).then(|| Value::from_json(&json));
    }
    match kind {
        "BOOLEAN" => match text.trim() {
            "1" | "true" | "True" => Some(Value::Bool(true)),
            "0" | "false" | "False" => Some(Value::Bool(false)),
            _ => None,
        },
        "INT" | "FLOAT" => Spec::new(field).parse(text),
        "ENUM" => items(field).find(|row| row.id == text || row.name == text).map(|row| Value::Str(row.id.to_owned())),
        "STRING" => Some(Value::Str(text.to_owned())),
        _ => None,
    }
}

pub(crate) fn context_menu(ui: &mut Ui, cx: &mut Cx<'_>, field: &Field<'_>, index: Option<usize>) {
    context_menu_with_sampling(ui, cx, field, index, false);
}

fn context_menu_with_sampling(ui: &mut Ui, cx: &mut Cx<'_>, field: &Field<'_>, index: Option<usize>, sampling: bool) {
    let all = field.original(None).list().len() > 1;
    let mut button = |ui: &mut Ui, title: &str, operator: &str, args: Json| {
        if ui.button(title).clicked() {
            field.operate(cx, index, operator, args);
            ui.close();
        }
    };
    let state = field.node.get("state");
    let has = |name: &str| state.is_some_and(|state| state.as_str() == Some(name)
        || state.list().iter().any(|item| item.as_str() == Some(name)));
    if field.animatable() {
        let suffix = if all { "s" } else { "" };
        if has("keyed") {
            button(ui, &format!("Replace Keyframe{suffix}"), "anim.keyframe_insert_button", json!({"all": true}));
            button(ui, &format!("Delete Keyframe{suffix}"), "anim.keyframe_delete_button", json!({"all": true}));
        } else {
            button(ui, &format!("Insert Keyframe{suffix}"), "anim.keyframe_insert_button", json!({"all": true}));
        }
        if all && index.is_some() {
            button(ui, "Insert Single Keyframe", "anim.keyframe_insert_button", json!({"all": false}));
        }
        if has("keyed") || has("animated") {
            button(ui, "Clear Keyframes", "anim.keyframe_clear_button", json!({"all": true}));
        }
        ui.separator();
        if has("driven") {
            button(ui, "Delete Driver", "anim.driver_button_remove", json!({"all": true}));
            button(ui, "Copy Driver", "anim.copy_driver_button", json!({}));
        } else {
            button(ui, "Add Driver", "anim.driver_button_add", json!({}));
            if sampling && !field.readonly() {
                button(ui, "Add Driver by Sampling", "ui.eyedropper_driver", json!({"mapping_type": "DIRECT"}));
            }
            button(ui, "Paste Driver", "anim.paste_driver_button", json!({}));
        }
        ui.separator();
        button(ui, "Add to Keying Set", "anim.keyingset_button_add", json!({"all": true}));
        button(ui, "Remove from Keying Set", "anim.keyingset_button_remove", json!({"all": true}));
        ui.separator();
    }
    button(ui, "Reset to Default Value", "ui.reset_default_button", json!({"all": all}));
    button(ui, "Unset", "ui.unset_property_button", json!({}));
    button(ui, "Copy to Selected", "ui.copy_to_selected_button", json!({"all": all}));
    button(ui, "Copy as New Driver", "ui.copy_as_driver_button", json!({}));
    button(ui, "Copy Data Path", "ui.copy_data_path_button", json!({"full_path": false}));
    button(ui, "Copy Full Data Path", "ui.copy_data_path_button", json!({"full_path": true}));
    if field.node.flag("override", false) {
        ui.separator();
        button(ui, "Remove Library Override", "ui.override_remove_button", json!({"all": true}));
    }
}

fn boolean(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>, look: &Look<'_>,
    index: Option<usize>, label: &str) -> Response
{
    let id = field.id_for(cx.area, index);
    let stored = field.current(ui, id, index).as_bool().unwrap_or(false);
    let gesture_id = toggles_id(ui);
    let gesture = ui.data(|data| data.get_temp::<Option<Toggles>>(gesture_id)).flatten();
    let dragging = gesture.is_some();
    let value = gesture.as_ref().filter(|g| g.touched.contains(&id)).map_or(stored, |g| g.value);
    let shown = value != look.invert;
    let response = if look.toggle || look.icon_only {
        let mut text = if look.icon_only { "" } else { label };
        let icon = if shown && look.icon=="SNAP_OFF" {"SNAP_ON"} else {look.icon};
        if text.is_empty() && !icons::shown(icon) {
            text = if label.is_empty() { "●" } else { label };
        }
        ui.add(icons::button(ui, icon, text).selected(shown).frame(look.emboss))
    } else {
        let mut checked = shown;
        theme::checkbox(ui, &mut checked, icons::rich(ui, look.icon, label))
    };
    // A press starts the gesture; holding the button over more toggles adds them.
    let (pressed, down) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
    if response.enabled() && sink.is_none() {
        if pressed && down && response.is_pointer_button_down_on() {
            let started = Toggles { value: !stored, touched: vec![id],
                writes: vec![(id, field.target(index, (!stored).into()), field.original(index).clone())] };
            ui.data_mut(|data| data.insert_temp(gesture_id, Some(started)));
        } else if down && !pressed && response.contains_pointer()
            && let Some(mut gesture) = gesture
            && !gesture.touched.contains(&id)
        {
            gesture.touched.push(id);
            gesture.writes.push((id, field.target(index, gesture.value.into()), field.original(index).clone()));
            ui.data_mut(|data| data.insert_temp(gesture_id, Some(gesture)));
        } else if response.clicked() && (!dragging || !response.clicked_by(PointerButton::Primary)) {
            field.commit(ui, cx, sink, index, Value::Bool(!stored));
        }
    } else if response.clicked() {
        field.commit(ui, cx, sink, index, Value::Bool(!stored));
    }
    element_button(ui, cx, field, response, index)
}

pub(super) fn axis(field: &Field<'_>, index: usize) -> &'static str {
    let names = match field.node.str("subtype") {
        "QUATERNION" | "AXISANGLE" => ["W", "X", "Y", "Z"],
        "COLOR" | "COLOR_GAMMA" => ["R", "G", "B", "A"],
        _ => ["X", "Y", "Z", "W"],
    };
    names.get(index).copied().unwrap_or("")
}

fn booleans(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>, look: &Look<'_>) -> Response {
    let count = field.original(None).list().len();
    // Layer masks are compact grids; short vectors are a row of axes.
    if count > 4 {
        let columns = if count % 10 == 0 { 10 } else if count % 8 == 0 { 8 } else { 4 };
        return ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = vec2(1.0, 1.0);
            for row in 0..count.div_ceil(columns) {
                ui.horizontal(|ui| {
                    for index in row * columns..count.min((row + 1) * columns) {
                        let toggle = Look { toggle: true, icon: "", index: Some(index), ..*look };
                        boolean(ui, cx, sink, field, &toggle, Some(index), "  ");
                    }
                });
            }
        }).response;
    }
    ui.horizontal(|ui| {
        for index in 0..count {
            let one = Look { index: Some(index), ..*look };
            boolean(ui, cx, sink, field, &one, Some(index), axis(field, index));
        }
    }).response
}

/// Range, step and unit of a number property.
struct Spec<'a> {
    integer: bool,
    min: f64,
    max: f64,
    soft_min: f64,
    soft_max: f64,
    step: f64,
    decimals: usize,
    unit: &'a str,
    /// Stored units per displayed unit.
    scale: f64,
}

impl<'a> Spec<'a> {
    fn new(field: &Field<'a>) -> Self {
        let node: &'a Node = field.node;
        let integer = field.kind() == "INT";
        let subtype = node.str("subtype");
        let unit = match (node.str("unit"), subtype) {
            ("TIME" | "TIME_ABSOLUTE", _) | (_, "TIME" | "TIME_ABSOLUTE") if integer => "NONE",
            ("" | "NONE", "ANGLE" | "EULER") => "ROTATION",
            ("" | "NONE", "DISTANCE" | "TRANSLATION") => "LENGTH",
            ("" | "NONE", "PERCENTAGE") => "PERCENTAGE",
            ("" | "NONE", "TIME_ABSOLUTE") => "TIME_ABSOLUTE",
            (unit, _) => unit,
        };
        let range = node.get("range").map(Value::list).unwrap_or_default();
        let bound = |index: usize, or: f64| range.get(index).and_then(Value::as_f64).unwrap_or(or);
        let (min, max) = (bound(0, f64::MIN), bound(1, f64::MAX));
        let step = bound(4, if integer { 1.0 } else { 3.0 });
        Self {
            integer,
            min,
            max,
            soft_min: bound(2, min),
            soft_max: bound(3, max),
            // RNA float steps are in hundredths.
            step: if integer { step.max(1.0) } else { step / 100.0 },
            decimals: if integer { 0 } else { node.num("precision").filter(|&p| p >= 0.0).map_or(3, |p| p as usize) },
            unit,
            scale: if unit == "ROTATION" { std::f64::consts::PI / 180.0 } else { 1.0 },
        }
    }

    fn clamp(&self, value: f64) -> f64 {
        let value = value.clamp(self.min, self.max);
        if self.integer { value.round() } else { value }
    }

    fn value(&self, value: f64) -> Value {
        if self.integer { Value::Int(self.clamp(value) as i64) } else { Value::Float(self.clamp(value)) }
    }

    fn text(&self, value: f64) -> String {
        let suffix = match self.unit {
            "ROTATION" => "°",
            "PERCENTAGE" => "%",
            "LENGTH" => " m",
            "AREA" => " m²",
            "VOLUME" => " m³",
            "TIME" | "TIME_ABSOLUTE" => " s",
            "VELOCITY" => " m/s",
            "ACCELERATION" => " m/s²",
            "MASS" => " kg",
            "POWER" => " W",
            "TEMPERATURE" => " K",
            "FREQUENCY" => " Hz",
            _ => "",
        };
        let mut formatted = format!("{:.*}", self.decimals, value / self.scale);
        if !suffix.is_empty() && formatted.contains('.') {
            formatted.truncate(formatted.trim_end_matches('0').trim_end_matches('.').len());
            if formatted == "-0" { formatted.remove(0); }
        }
        formatted.push_str(suffix);
        formatted
    }

    fn parse(&self, text: &str) -> Option<Value> {
        let text = text.trim();
        let text = match self.unit {
            "TIME" | "TIME_ABSOLUTE" => text.strip_suffix('s'),
            "AREA" => text.strip_suffix("m²"), "VOLUME" => text.strip_suffix("m³"),
            "VELOCITY" => text.strip_suffix("m/s"), "ACCELERATION" => text.strip_suffix("m/s²"),
            "MASS" => text.strip_suffix("kg"), "POWER" => text.strip_suffix('W'),
            "TEMPERATURE" => text.strip_suffix('K'), "FREQUENCY" => text.strip_suffix("Hz"),
            _ => None,
        }.map_or(text, str::trim);
        number::expression(text, self.scale, self.unit).map(|value| self.value(value))
    }

    fn slides(&self, look: &Look<'_>) -> bool {
        look.slider && self.soft_min.is_finite() && self.soft_max.is_finite() && self.soft_max > self.soft_min
            && (self.soft_max - self.soft_min) < 1e12
    }
}

fn vector(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>, look: &Look<'_>) -> Response {
    let count = field.original(None).list().len();
    let elements = |ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, range: std::ops::Range<usize>| {
        for index in range {
            let label = if count > 4 {
                String::new()
            } else if index == 0 && !look.label.is_empty() {
                format!("{} {}", look.label, axis(field, index))
            } else {
                axis(field, index).to_owned()
            };
            ui.scope(|ui| {
                if let Some(color) = state_color(field.node, Some(index)) {
                    tint(ui, color);
                }
                let connected = (count <= 4 && ui.layout().is_vertical()).then_some((index, count));
                let one = Look { index: Some(index), connected, ..*look };
                numeric(ui, cx, sink, field, &one, Some(index), &label);
            });
        }
    };
    if count > 4 {
        // Matrices and long vectors are a grid.
        let columns = if count == 9 { 3 } else { 4 };
        return ui.vertical(|ui| {
            for row in 0..count.div_ceil(columns) {
                ui.horizontal(|ui| elements(ui, cx, sink, row * columns..count.min((row + 1) * columns)));
            }
        }).response;
    }
    if ui.layout().is_horizontal() && !ui.layout().cross_justify() {
        ui.horizontal(|ui| elements(ui, cx, sink, 0..count)).response
    } else {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            elements(ui, cx, sink, 0..count);
        }).response
    }
}

fn numeric(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>, look: &Look<'_>,
    index: Option<usize>, label: &str) -> Response
{
    let spec = Spec::new(field);
    let id = field.id_for(cx.area, index);
    let stored = field.current(ui, id, index).as_f64().unwrap_or_default();
    let height = ui.spacing().interact_size.y;
    let justified = ui.layout().cross_justify() || ui.layout().is_vertical();
    let width = if justified { ui.available_width() } else { ui.available_width().min(5.0 * theme::UNIT) }.max(0.0);
    let edit_id = id.with("edit");
    if let Some(mut text) = ui.data(|data| data.get_temp::<String>(edit_id)) {
        let response = ui.add(TextEdit::singleline(&mut text).id(edit_id)
            .margin(egui::Margin::symmetric(4, 0)).desired_width((width - 8.0).max(0.0)).min_size(vec2(width, height)));
        if response.lost_focus() {
            ui.data_mut(|data| data.remove::<String>(edit_id));
            if !ui.input(|i| i.key_pressed(Key::Escape))
                && let Some(value) = spec.parse(&text)
                && value.as_f64() != Some(stored)
            {
                field.commit(ui, cx, sink, index, value);
            }
        } else {
            if !response.has_focus() {
                response.request_focus();
            }
            ui.data_mut(|data| data.insert_temp(edit_id, text));
        }
        return response;
    }
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    if !response.enabled() {
        response = response.on_disabled_hover_ui(|ui| tooltip(ui, field, index));
    }
    let drag_id = id.with("drag");
    let mut gesture: Option<Numbers> = ui.data(|data| data.get_temp(numbers_id()));
    let mut shown = stored;
    if response.drag_started_by(PointerButton::Primary) {
        ui.data_mut(|data| data.insert_temp(drag_id, (stored, stored)));
        let started = Numbers { source: id, delta: 0.0, sideways: false, members: Vec::new() };
        ui.data_mut(|data| data.insert_temp(numbers_id(), started.clone()));
        gesture = Some(started);
    }
    if let Some((start, mut raw)) = ui.data(|data| data.get_temp::<(f64, f64)>(drag_id)) {
        let fine = ui.input(|i| i.modifiers.shift);
        let snap = ui.input(|i| i.modifiers.command);
        if let Some(active) = gesture.as_mut().filter(|g| g.source == id) {
            let total = response.total_drag_delta().unwrap_or_default();
            active.sideways |= total.x.abs() > 4.0 && total.x.abs() >= total.y.abs();
            if active.sideways {
                let speed = if spec.slides(look) {
                    (spec.soft_max - spec.soft_min) / f64::from(width)
                } else {
                    spec.step * spec.scale.max(if spec.integer { 0.1 } else { 0.0 })
                };
                let speed = if spec.integer && !spec.slides(look) { 0.1 } else { speed };
                raw += f64::from(response.drag_delta().x) * speed * if fine { 0.1 } else { 1.0 };
                // Dragging stays within the soft range unless it starts outside.
                let low = if start < spec.soft_min { spec.min } else { spec.soft_min };
                let high = if start > spec.soft_max { spec.max } else { spec.soft_max };
                raw = raw.clamp(low.min(high), high.max(low));
            }
            let mut value = raw;
            if snap {
                let grid = if spec.integer { 10.0 } else { spec.scale * if spec.unit == "ROTATION" { 5.0 } else { 0.1 } };
                value = (value / grid).round() * grid;
            }
            shown = spec.clamp(value);
            active.delta = shown - start;
        }
        if response.drag_stopped() {
            ui.data_mut(|data| data.remove::<(f64, f64)>(drag_id));
            ui.data_mut(|data| data.remove::<Numbers>(numbers_id()));
            if let Some(done) = gesture.take().filter(|g| g.source == id && g.sideways) {
                if done.members.is_empty() {
                    if shown != start {
                        field.commit(ui, cx, sink, index, spec.value(shown));
                    }
                } else if sink.is_none() {
                    field.pend(ui, id, index, spec.value(shown));
                    let mut writes = vec![field.target(index, spec.value(shown).to_json())];
                    for (_, mut write, from) in done.members {
                        let value = from + done.delta;
                        write.value = if write.value.is_i64() { json!(value.round() as i64) } else { json!(value) };
                        writes.push(write);
                    }
                    cx.client.write(field.id, writes);
                }
            }
        } else {
            ui.data_mut(|data| data.insert_temp(drag_id, (start, raw)));
            if let Some(active) = &gesture {
                ui.data_mut(|data| data.insert_temp(numbers_id(), active.clone()));
            }
        }
    } else if let Some(mut active) = gesture.filter(|g| g.source != id) {
        // Another field is being dragged: join it while it moves vertically.
        if !active.sideways && response.enabled() && response.contains_pointer()
            && !active.members.iter().any(|m| m.0 == id)
        {
            let template = if spec.integer { json!(0) } else { json!(0.0) };
            active.members.push((id, field.target(index, template), stored));
            ui.data_mut(|data| data.insert_temp(numbers_id(), active.clone()));
        }
        if let Some((_, _, from)) = active.members.iter().find(|m| m.0 == id) {
            shown = spec.clamp(from + active.delta);
        }
    }
    let arrow = if spec.slides(look) { 0.0 } else { (rect.width() / 3.0).min(height * 0.7).floor() };
    if response.clicked_by(PointerButton::Primary) {
        let at = response.interact_pointer_pos().map_or(rect.center().x, |p| p.x);
        let step = if spec.integer { 1.0 } else { spec.step * spec.scale };
        if at < rect.left() + arrow {
            field.commit(ui, cx, sink, index, spec.value(stored - step));
        } else if at > rect.right() - arrow {
            field.commit(ui, cx, sink, index, spec.value(stored + step));
        } else {
            let text = format!("{:.*}", spec.decimals, stored / spec.scale);
            ui.data_mut(|data| data.insert_temp(edit_id, text));
        }
        ui.ctx().request_repaint();
    }
    if response.hovered() && response.enabled() {
        let notch = ui.input_mut(|i| {
            let at = i.events.iter().position(|event| matches!(event,
                Event::MouseWheel { modifiers, delta, .. } if modifiers.command && delta.y != 0.0))?;
            match i.events.remove(at) {
                Event::MouseWheel { delta, .. } => Some(delta.y.signum()),
                _ => None,
            }
        });
        if let Some(notch) = notch {
            let step = if spec.integer { 1.0 } else { spec.step * spec.scale };
            field.commit(ui, cx, sink, index, spec.value(stored + f64::from(notch) * step));
        }
    }
    if ui.is_rect_visible(rect) {
        let visuals = *ui.style().interact(&response);
        let painter = ui.painter_at(rect);
        let hovered = response.hovered() && response.enabled();
        let palette = ui.visuals().widgets.inactive;
        let background = if response.dragged() { Color32::from_gray(0x22) }
            else if hovered { palette.weak_bg_fill.gamma_multiply(1.18) } else { palette.weak_bg_fill };
        let radius = (height * 0.2).round() as u8;
        let rounding = look.connected.map_or_else(|| egui::CornerRadius::same(radius), |(index, count)| {
            let top = if index == 0 { radius } else { 0 };
            let bottom = if index + 1 == count { radius } else { 0 };
            egui::CornerRadius { nw: top, ne: top, sw: bottom, se: bottom }
        });
        if look.emboss {
            painter.rect(rect, rounding, background, palette.bg_stroke, egui::StrokeKind::Inside);
        }
        if spec.slides(look) {
            let fraction = ((shown - spec.soft_min) / (spec.soft_max - spec.soft_min)).clamp(0.0, 1.0) as f32;
            let filled = Rect::from_min_size(rect.min, vec2(rect.width() * fraction, rect.height()));
            painter.rect_filled(filled, visuals.corner_radius, ui.visuals().selection.bg_fill);
        }
        let font = egui::TextStyle::Button.resolve(ui.style());
        let color = ui.visuals().override_text_color.unwrap_or(visuals.fg_stroke.color);
        let value = spec.text(shown);
        let pad = if hovered { arrow.max(5.0) } else { 5.0 };
        if label.is_empty() {
            painter.text(rect.center(), Align2::CENTER_CENTER, value, font, color);
        } else {
            let used = painter.text(rect.right_center() - vec2(pad, 0.0), Align2::RIGHT_CENTER, value, font.clone(), color);
            let room = (used.left() - rect.left() - pad - 4.0).max(0.0);
            let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, color, room);
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            let galley = painter.layout_job(job);
            painter.galley(rect.left_center() + vec2(pad, -galley.size().y * 0.5), galley, color);
        }
        if hovered && arrow > 0.0 {
            for (x, direction) in [(rect.left() + arrow * 0.48, -1.0), (rect.right() - arrow * 0.48, 1.0)] {
                let center = egui::pos2(x, rect.center().y);
                let triangle = vec![center + vec2(direction * 2.0, 0.0),
                    center + vec2(-direction * 1.5, -3.0), center + vec2(-direction * 1.5, 3.0)];
                painter.add(egui::Shape::convex_polygon(triangle, color, egui::Stroke::NONE));
            }
            ui.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }
    if look.driver_sampling && !field.owner.is_empty() {
        hover_keys(ui, cx, field, &response, index);
        response.context_menu(|ui| context_menu_with_sampling(ui, cx, field, index, true));
        response.on_hover_ui(|ui| tooltip(ui, field, index))
    } else {
        element_button(ui, cx, field, response, index)
    }
}

fn color(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>) -> Response {
    let id = field.id_for(cx.area, None);
    let held = id.with("colour");
    let stored = field.current(ui, id, None);
    let gamma = field.node.str("subtype") == "COLOR_GAMMA";
    let edited = ui.data(|data| data.get_temp::<[f32; 4]>(held));
    let mut rgba = edited.unwrap_or_else(|| {
        let mut rgba = [0.0, 0.0, 0.0, 1.0];
        for (out, value) in rgba.iter_mut().zip(stored.list()) {
            *out = value.as_f64().unwrap_or_default() as f32;
        }
        if gamma {
            for channel in &mut rgba[..3] {
                *channel = egui::ecolor::linear_from_gamma(*channel);
            }
        }
        rgba
    });
    let count = stored.list().len().min(4);
    ui.spacing_mut().interact_size.x = ui.available_width().min(240.0);
    let response = if count == 3 {
        let mut rgb = [rgba[0], rgba[1], rgba[2]];
        let response = ui.color_edit_button_rgb(&mut rgb);
        rgba[..3].copy_from_slice(&rgb);
        response
    } else {
        ui.color_edit_button_rgba_unmultiplied(&mut rgba)
    };
    if response.changed() {
        ui.data_mut(|data| data.insert_temp(held, rgba));
    }
    // One write when the picker is let go.
    if (edited.is_some() || response.changed()) && !ui.input(|i| i.pointer.primary_down()) {
        ui.data_mut(|data| data.remove::<[f32; 4]>(held));
        if gamma {
            for channel in &mut rgba[..3] {
                *channel = egui::ecolor::gamma_from_linear(*channel);
            }
        }
        let values = rgba[..count].iter().map(|&c| Value::Float(f64::from(c))).collect();
        field.commit(ui, cx, sink, None, Value::List(values));
    }
    element_button(ui, cx, field, response, None)
}

/// One enum item of the record: `[identifier, name, description, icon, value]`.
#[derive(Clone, Copy)]
pub(crate) struct Item<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub icon: &'a str,
}

impl<'a> Item<'a> {
    pub(crate) fn read(row: &'a Value) -> Self {
        let row = row.list();
        let at = |index: usize| row.get(index).and_then(Value::as_str).unwrap_or_default();
        Self { id: at(0), name: at(1), description: at(2), icon: at(3) }
    }
}

pub(crate) fn items<'a>(field: &Field<'a>) -> impl Iterator<Item = Item<'a>> {
    let node: &'a Node = field.node;
    node.get("items").map(Value::list).unwrap_or_default().iter().map(Item::read)
}

/// The set after clicking `id` in a flag enum: shift keeps the others.
fn flags(current: &Value, id: &str, extend: bool) -> Value {
    let mut next: Vec<Value> = if extend {
        current.list().iter().filter(|flag| flag.as_str() != Some(id)).cloned().collect()
    } else {
        Vec::new()
    };
    if !extend || !current.list().iter().any(|flag| flag.as_str() == Some(id)) {
        next.push(Value::Str(id.to_owned()));
    }
    Value::List(next)
}

fn enumeration(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>, look: &Look<'_>) -> Response {
    let id = field.id_for(cx.area, None);
    let value = field.current(ui, id, None);
    let flag = matches!(value, Value::List(_));
    let selected = |item: &str| match &value {
        Value::List(set) => set.iter().any(|flag| flag.as_str() == Some(item)),
        other => other.as_str() == Some(item),
    };
    let mut pick = None;
    let response = if look.expand {
        let horizontal = ui.layout().is_horizontal();
        let mut buttons = |ui: &mut Ui| {
            ui.spacing_mut().item_spacing[usize::from(!horizontal)] = 0.0;
            let finite_row = horizontal && ui.available_width().is_finite();
            let mut remaining = if finite_row { items(field).filter(|item| !item.id.is_empty()).count() } else { 0 };
            for item in items(field) {
                if item.id.is_empty() {
                    if !item.name.is_empty() { ui.label(item.name); }
                    else { ui.add_space(ui.spacing().interact_size.y * 0.4); }
                    continue;
                }
                let text = if look.icon_only && icons::shown(item.icon) { "" } else { item.name };
                let mut atoms = icons::rich(ui, item.icon, text);
                if !horizontal && !text.is_empty() { atoms.push_right(egui::Atom::grow()); }
                let width = if remaining > 0 {
                    let width = (ui.available_width() / remaining as f32).floor();
                    remaining -= 1;
                    width
                } else if horizontal { theme::UNIT } else { ui.available_width() };
                let size = vec2(width, ui.spacing().interact_size.y);
                let button = Button::new(atoms).gap(3.0).min_size(size).truncate()
                    .selected(selected(item.id)).frame(look.emboss);
                let response = if finite_row { ui.add_sized(size, button) } else { ui.add(button) };
                if response.clicked() {
                    pick = Some(if flag {
                        flags(&value, item.id, ui.input(|i| i.modifiers.shift))
                    } else {
                        Value::Str(item.id.to_owned())
                    });
                }
                response.on_hover_ui(|ui| {
                    ui.label(item.name);
                    if !item.description.is_empty() {
                        ui.weak(item.description);
                    }
                    if !field.owner.is_empty() {
                        ui.weak(format!("Python: {} = '{}'", field.path(None), item.id));
                    }
                });
            }
        };
        if horizontal {
            ui.horizontal(buttons).response
        } else {
            ui.vertical(&mut buttons).response
        }
    } else {
        let current = items(field).find(|item| selected(item.id));
        let icon = if icons::shown(look.icon) { look.icon } else { current.map_or("", |item| item.icon) };
        let name = match current {
            _ if look.icon_only => "",
            _ if flag && value.list().len() != 1 => look.label,
            Some(item) => item.name,
            None => value.as_str().unwrap_or_default(),
        };
        let mut atoms = icons::rich(ui, icon, name);
        if let Some(arrow) = icons::image(ui, "DOWNARROW_HLT") {
            atoms.push_right(arrow.fit_to_exact_size(vec2(9.0, 9.0)));
        }
        let button = Button::new(atoms).gap(3.0).wrap_mode(egui::TextWrapMode::Truncate).frame(look.emboss);
        let mut choices = |ui: &mut Ui| {
            for item in items(field) {
                if item.id.is_empty() {
                    if item.name.is_empty() { ui.separator(); } else { ui.weak(item.name); }
                    continue;
                }
                let response = if flag {
                    let mut on = selected(item.id);
                    theme::checkbox(ui, &mut on, icons::rich(ui, item.icon, item.name))
                } else {
                    ui.add(Button::selectable(selected(item.id), icons::rich(ui, item.icon, item.name)))
                };
                if response.clicked() {
                    if flag {
                        pick = Some(flags(&value, item.id, true));
                    } else {
                        pick = Some(Value::Str(item.id.to_owned()));
                        ui.close();
                    }
                }
                if !item.description.is_empty() {
                    response.on_hover_text(item.description);
                }
            }
        };
        if egui::containers::menu::is_in_menu(ui) {
            SubMenuButton::from_button(button).ui(ui, &mut choices).0
        } else {
            MenuButton::from_button(button).ui(ui, &mut choices).0
        }
    };
    // Ctrl-wheel steps through the items, as Blender's menu buttons do.
    if !flag && response.hovered() {
        let notch = ui.input_mut(|i| {
            let at = i.events.iter().position(|event| matches!(event,
                Event::MouseWheel { modifiers, delta, .. } if modifiers.command && delta.y != 0.0))?;
            match i.events.remove(at) {
                Event::MouseWheel { delta, .. } => Some(delta.y.signum()),
                _ => None,
            }
        });
        if let Some(notch) = notch {
            let ids: Vec<&str> = items(field).map(|item| item.id).filter(|id| !id.is_empty()).collect();
            if let Some(at) = ids.iter().position(|&item| selected(item)) {
                let next = if notch > 0.0 { at.saturating_sub(1) } else { (at + 1).min(ids.len() - 1) };
                if next != at {
                    pick = Some(Value::Str(ids[next].to_owned()));
                }
            }
        }
    }
    if let Some(value) = pick {
        field.commit(ui, cx, sink, None, value);
    }
    element_button(ui, cx, field, response, None)
}

/// Whether the property asks to be written while it is typed, as search filters do.
fn live_text(node: &Node) -> bool {
    node.get("flag").is_some_and(|flag| flag.as_str() == Some("TEXTEDIT_UPDATE")
        || flag.list().iter().any(|item| item.as_str() == Some("TEXTEDIT_UPDATE")))
}

fn string(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>, look: &Look<'_>) -> Response {
    let id = field.id_for(cx.area, None);
    let stored = field.current(ui, id, None);
    let stored = stored.as_str().unwrap_or_default();
    let subtype = field.node.str("subtype");
    let search = subtype == "SEARCH" || matches!(field.id, "search_filter" | "filter_search" | "filter_text");
    let input_id = id.with("text");
    let typed = ui.data(|data| data.get_temp::<String>(input_id));
    if !look.emboss && !search && typed.is_none() {
        // A name in a list: a label until it is double-clicked.
        let response = icons::labeled(ui, look.icon, stored, egui::Label::new(stored).truncate().selectable(false),
            Sense::click());
        if response.double_clicked() && !field.readonly() {
            ui.data_mut(|data| data.insert_temp(input_id, stored.to_owned()));
            ui.memory_mut(|memory| memory.request_focus(input_id));
            ui.ctx().request_repaint();
        }
        return response;
    }
    let path = matches!(subtype, "FILE_PATH" | "DIR_PATH" | "FILE_NAME");
    let mut input = typed.unwrap_or_else(|| stored.to_owned());
    let response = ui.horizontal(|ui| {
        if !search && icons::shown(look.icon) {
            icons::label(ui, look.icon, "");
        }
        let button = if path && subtype != "FILE_NAME" { theme::UNIT + ui.spacing().item_spacing.x } else { 0.0 };
        let width = ui.available_width() - button;
        let width = if width.is_finite() { width.max(0.0) } else { 6.0 * theme::UNIT };
        let clear = search && !input.is_empty();
        let margin = egui::Margin { left: if search { 21 } else { 4 }, right: if clear { 20 } else { 4 }, top: 0, bottom: 0 };
        let hint = if search && look.label.is_empty() { "Search" } else { look.label };
        let edit = TextEdit::singleline(&mut input).id(input_id).hint_text(hint)
            .password(subtype == "PASSWORD").margin(margin)
            .min_size(vec2(width, ui.spacing().interact_size.y))
            .desired_width((width - margin.sum().x).max(0.0));
        let mut response = ui.add(edit);
        if search && let Some(icon) = icons::image(ui, "VIEWZOOM") {
            icon.paint_at(ui, Rect::from_center_size(response.rect.left_center() + vec2(10.0, 0.0), Vec2::splat(16.0)));
        }
        if clear {
            let rect = Rect::from_center_size(response.rect.right_center() - vec2(10.0, 0.0), Vec2::splat(16.0));
            let button = ui.interact(rect, input_id.with("clear"), Sense::click());
            button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Clear Search"));
            if let Some(icon) = icons::image(ui, "X") { icon.paint_at(ui, rect); }
            if button.clicked() {
                input.clear();
                response.mark_changed();
                response.request_focus();
            }
        }
        // A request by an editor or the keymap to type into its filter.
        let focus = egui::Id::new(("studio.focus-filter", cx.area));
        if matches!(field.id, "search_filter" | "filter_search" | "filter_text" | "find_text")
            && ui.data_mut(|data| data.remove_temp::<bool>(focus)).is_some()
        {
            response.request_focus();
        }
        if button > 0.0 && ui.add(icons::button(ui, "FILE_FOLDER", "")).on_hover_text("Browse").clicked() {
            let operator = if subtype == "DIR_PATH" { "buttons.directory_browse" } else { "buttons.file_browse" };
            field.operate(cx, None, operator, json!({}));
        }
        response
    }).inner;
    if response.lost_focus() {
        ui.data_mut(|data| data.remove::<String>(input_id));
        if input != stored && !ui.input(|i| i.key_pressed(Key::Escape)) {
            field.commit(ui, cx, sink, None, Value::Str(input));
        }
    } else if response.has_focus() {
        if response.changed() && (search || live_text(field.node)) {
            field.commit(ui, cx, sink, None, Value::Str(input.clone()));
        }
        ui.data_mut(|data| data.insert_temp(input_id, input));
    } else if !look.emboss {
        ui.data_mut(|data| data.remove::<String>(input_id));
    }
    element_button(ui, cx, field, response, None)
}

/// A button that opens a filtered list; returns the row the user picked.
pub(crate) fn picker(ui: &mut Ui, button: Button<'_>, rows: impl FnOnce(&mut Ui, &str) -> Option<String>)
    -> (Response, Option<String>)
{
    let config = MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside);
    let mut picked = None;
    let content = |ui: &mut Ui| {
        ui.set_min_width(200.0);
        let id = ui.id().with("search");
        let mut filter = ui.data(|data| data.get_temp::<String>(id)).unwrap_or_default();
        ui.add(TextEdit::singleline(&mut filter).hint_text("Search"));
        let needle = filter.to_lowercase();
        ui.data_mut(|data| data.insert_temp(id, filter));
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            picked = rows(ui, &needle);
        });
        if picked.is_some() {
            ui.data_mut(|data| data.remove::<String>(id));
            ui.close();
        }
    };
    let response = if egui::containers::menu::is_in_menu(ui) {
        SubMenuButton::from_button(button).config(config).ui(ui, content).0
    } else {
        MenuButton::from_button(button).config(config).ui(ui, content).0
    };
    (response, picked)
}

/// The rows of `names` that match the search, virtualised.
pub(crate) fn rows<'a>(ui: &mut Ui, needle: &str, current: &str, names: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut picked = None;
    for name in names.filter(|name| needle.is_empty() || name.to_lowercase().contains(needle)) {
        if ui.add(Button::selectable(current == name, name)).clicked() {
            picked = Some(name.to_owned());
        }
    }
    picked
}

/// The names in a `bpy.data` collection, asked only while a list is open.
pub(crate) fn names<'c>(cx: &'c mut Cx<'_>, collection: &str) -> Option<&'c Vec<Json>> {
    let key = format!("record:names:{collection}");
    cx.client.query(&key, "return Array.from(D[params.collection]??[],id=>id.name)", json!({"collection": collection}))
        .and_then(|result| result.as_ref().ok())
        .and_then(Json::as_array)
}

fn pointer(ui: &mut Ui, cx: &mut Cx<'_>, sink: &mut Sink<'_>, field: &Field<'_>, look: &Look<'_>) -> Response {
    let id = field.id_for(cx.area, None);
    let value = field.current(ui, id, None);
    let name = value.get("pointer").and_then(Value::as_str).or(value.as_str()).unwrap_or_default().to_owned();
    let collection = field.node.str("collection");
    if collection.is_empty() {
        let response = icons::label(ui, look.icon, &name);
        return element_button(ui, cx, field, response, None);
    }
    let response = ui.horizontal(|ui| {
        let shown = if name.is_empty() { look.label } else { &name };
        let button = Button::new(icons::rich(ui, look.icon, shown)).truncate().right_text("⏷");
        let (response, picked) = picker(ui, button, |ui, needle| match names(cx, collection) {
            Some(list) => rows(ui, needle, &name, list.iter().filter_map(Json::as_str)),
            None => {
                ui.spinner();
                None
            }
        });
        if let Some(picked) = picked {
            let expression = format!("D.{collection}.get({})", Json::String(picked.clone()));
            field.pend(ui, id, None, Value::Map(vec![("pointer".to_owned(), Value::Str(picked.clone()))]));
            field.point_at(cx, sink, expression, &picked);
        }
        if !name.is_empty() && !field.readonly() && ui.small_button("✕").on_hover_text("Unlink").clicked() {
            field.commit(ui, cx, sink, None, Value::Null);
        }
        response
    }).inner;
    element_button(ui, cx, field, response, None)
}

#[cfg(test)]
mod display_tests {
    use super::Spec;

    #[test]
    fn dimensional_numbers_drop_fraction_padding_but_scale_keeps_it() {
        let mut spec = Spec { integer: false, min: -100.0, max: 100.0, soft_min: -100.0, soft_max: 100.0,
            step: 0.03, decimals: 3, unit: "LENGTH", scale: 1.0 };
        assert_eq!(spec.text(0.0), "0 m");
        assert_eq!(spec.text(2.0), "2 m");
        assert_eq!(spec.text(-1.25), "-1.25 m");
        spec.unit = "ROTATION";
        spec.scale = std::f64::consts::PI / 180.0;
        assert_eq!(spec.text(-0.0), "0°");
        assert_eq!(spec.text(std::f64::consts::FRAC_PI_2), "90°");
        spec.unit = "NONE";
        spec.scale = 1.0;
        assert_eq!(spec.text(1.0), "1.000");
    }
}

/// The keyframe dot Blender draws after animatable properties in split layouts.
pub(crate) fn decorator(ui: &mut Ui, cx: &mut Cx<'_>, field: &Field<'_>, index: Option<usize>) {
    if !field.animatable() {
        ui.add_space(theme::UNIT);
        return;
    }
    let state = field.node.get("state");
    let has = |name: &str| state.is_some_and(|state| state.as_str() == Some(name)
        || state.list().iter().any(|item| item.as_str() == Some(name)));
    let (icon, operator) = if has("driven") {
        ("DECORATE_DRIVER", "")
    } else if has("keyed") {
        ("DECORATE_KEYFRAME", "anim.keyframe_delete_button")
    } else if has("animated") {
        ("DECORATE_ANIMATE", "anim.keyframe_insert_button")
    } else {
        ("DECORATE", "anim.keyframe_insert_button")
    };
    let response = super::geometry::cell(ui, ("decorate", index), theme::UNIT, super::geometry::vertical(),
        |ui| ui.add(icons::button(ui, icon, "").frame(false)));
    let clicked = response.clicked();
    response.on_hover_text("Insert or delete a keyframe");
    if clicked && !operator.is_empty() {
        field.operate(cx, index, operator, json!({"all": true}));
    }
}
