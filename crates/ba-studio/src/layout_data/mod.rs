//! Blender's interface: the daemon runs the `bl_ui` classes and returns one packed
//! layout record per region, header, menu or panel; this module draws records.

use crate::editor::{Cx, HostRequest};
use crate::fields;
use ba_protocol::ui::{Node, Value};
use base64::Engine;
use egui::Ui;
use serde_json::{Map, Value as Json, json};
use std::{
    collections::{BTreeMap, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::{Arc, LazyLock},
};

mod buttons;
mod draw;
mod geometry;
pub(crate) mod rects;
pub(crate) mod field;
mod graphs;
pub(crate) mod icons;
pub(crate) mod project_splash;
mod lists;
pub(crate) mod pie;
mod sidebar;
mod stacks;
mod templates;
pub(crate) use field::flush_gestures;
pub(crate) use sidebar::{select_sidebar_category, sidebar, sidebar_with};
pub(crate) use templates::SPACES;

/// What to draw: a region's panels, a header, or one class by name.
#[derive(Clone, Copy)]
pub(crate) struct Request<'a> {
    pub what: &'a str,
    /// Space type when it is not the area's own (global areas, borrowed regions).
    pub space: &'a str,
    pub region: &'a str,
    pub name: &'a str,
    /// Properties tab; empty follows the area.
    pub context: &'a str,
    /// Sidebar tab; empty selects the first.
    pub category: &'a str,
    /// `LEFT`/`RIGHT` for the two halves of the top bar.
    pub alignment: &'a str,
    pub search: &'a str,
    /// Panel contexts, for regions that filter by one (preferences).
    pub contexts: &'a [&'a str],
    /// Panels the editor draws itself.
    pub skip: &'a [&'a str],
}

impl<'a> Request<'a> {
    fn new(what: &'a str, region: &'a str, name: &'a str) -> Self {
        Self { what, space: "", region, name, context: "", category: "", alignment: "", search: "", contexts: &[], skip: &[] }
    }
    pub(crate) fn region(region: &'a str) -> Self { Self::new("region", region, "") }
    pub(crate) fn header() -> Self { Self::new("header", "HEADER", "") }
    pub(crate) fn class(name: &'a str) -> Self { Self::new("class", "WINDOW", name) }
}

type Decoded = Arc<Result<Node, String>>;

/// The layout last shown for a request whose next record is still on its way.
pub(crate) type Shown = Option<Decoded>;

/// Decoded records and the panel open states the user set, kept with the client.
#[derive(Default)]
pub(crate) struct Store {
    records: HashMap<(Option<u64>, u64), (Arc<str>, u64, Decoded)>,
    /// Per area: a change counter and the panels whose state differs from the default.
    open: HashMap<usize, (u64, BTreeMap<String, bool>)>,
    search_open: HashMap<usize, (String, (u64, BTreeMap<String, bool>))>,
    pinned: HashMap<(Option<u64>, usize), HashMap<String, String>>,
}

pub(super) fn set_open(cx: &mut Cx<'_>, idname: &str, open: bool, searching: bool) {
    let layouts = &mut cx.client.layouts;
    let state = if searching {
        &mut layouts.search_open.entry(cx.area).or_default().1
    } else {
        layouts.open.entry(cx.area).or_default()
    };
    state.0 += 1;
    state.1.insert(idname.to_owned(), open);
}

/// The current record of `request`, decoded once per query result.
fn record(cx: &mut Cx<'_>, request: Request<'_>, members: &Map<String, Json>) -> Option<Decoded> {
    let window = cx.client.window();
    let mut hasher = DefaultHasher::new();
    (cx.area, request.what, request.space, request.region, request.name, request.context).hash(&mut hasher);
    (request.category, request.alignment, request.search, request.contexts).hash(&mut hasher);
    let layouts = &cx.client.layouts;
    let open = if request.what == "property_search" {
        None
    } else if request.search.is_empty() {
        layouts.open.get(&cx.area)
    } else {
        layouts.search_open.get(&cx.area).map(|(_, state)| state)
    };
    open.map_or(0, |open| open.0).hash(&mut hasher);
    for (name, value) in members {
        name.hash(&mut hasher);
        match value.as_str() {
            Some(text) => text.hash(&mut hasher),
            None => value.to_string().hash(&mut hasher),
        }
    }
    let slot = (window, hasher.finish());
    let key: Arc<str> = match cx.client.layouts.records.get(&slot) {
        Some(record) => record.0.clone(),
        None => format!("record:{:x}", slot.1).into(),
    };
    let params = cx.client.stale(&key).then(|| {
        let open = open.map(|open| &open.1);
        let given = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        let mut params = json!({"area": cx.area, "what": request.what, "region": request.region,
            "name": request.name, "context": given(request.context), "category": given(request.category),
            "alignment": given(request.alignment), "open": open, "members": members});
        if !request.space.is_empty() {
            params["space"] = request.space.into();
        }
        if !request.contexts.is_empty() {
            params["contexts"] = request.contexts.into();
        }
        if !request.search.is_empty() {
            params["search"] = request.search.into();
        }
        params
    });
    let serial = cx.client.ui_query(&key, params)?.0;
    if let Some((_, seen, decoded)) = cx.client.layouts.records.get(&slot)
        && *seen == serial
    {
        return Some(decoded.clone());
    }
    // The result borrows the client, so decode before storing.
    let result = cx.client.ui_query(&key, None).map(|(_, result)| {
        result.as_ref().map_err(Clone::clone).and_then(|packed| {
            let packed = packed.as_str().ok_or("not a packed record")?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(packed).map_err(|e| e.to_string())?;
            ba_protocol::ui::decode(&bytes).map_err(|e| e.to_string())
        })
    });
    let decoded: Decoded = Arc::new(result?);
    cx.client.layouts.records.insert(slot, (key, serial, decoded.clone()));
    Some(decoded)
}

/// An operator a menu picked, for the caller to run in the menu's region.
pub(crate) struct Action {
    pub id: String,
    pub args: Json,
    pub exec: &'static str,
    pub context: Json,
}

/// Where a layout is shown; it changes how containers and buttons look.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Panel,
    Header,
    Menu,
    Popover,
}

/// Layout state that items inherit from their containers.
#[derive(Clone)]
pub(super) struct Style {
    pub kind: Kind,
    pub region: &'static str,
    pub split: bool,
    pub row: bool,
    pub property_heading: bool,
    pub driver_sampling: bool,
    pub searching: bool,
    pub decorate: bool,
    pub enabled: bool,
    pub emboss: bool,
    pub scale_x: f32,
    pub scale_y: f32,
    pub panel_depth: usize,
    panel_parent: Option<egui::Id>,
    /// Context members `context_pointer_set` added for menus and operators.
    pub members: Rc<Map<String, Json>>,
}

impl Style {
    fn root(kind: Kind, region: &str, members: &Map<String, Json>) -> Self {
        let region = ["HEADER", "TOOL_HEADER", "UI", "TOOLS", "PREVIEW", "CHANNELS", "EXECUTE", "FOOTER", "NAV_BAR"]
            .into_iter()
            .find(|&name| name == region)
            .unwrap_or("WINDOW");
        Self { kind, region, split: false, row: kind == Kind::Header, property_heading: false, driver_sampling: false,
            searching: false, decorate: true, enabled: true, emboss: true,
            scale_x: 1.0, scale_y: 1.0, panel_depth: 0, panel_parent: None, members: Rc::new(members.clone()) }
    }

    pub(super) fn inherit(&self, node: &Node) -> Self {
        Self {
            split: node.flag("use_property_split", self.split),
            decorate: node.flag("use_property_decorate", self.decorate),
            enabled: self.enabled && node.flag("enabled", true),
            emboss: node.get("emboss").map_or(self.emboss, |e| e.as_str() != Some("NONE") && e.as_bool() != Some(false)),
            scale_x: self.scale_x * node.num("scale_x").filter(|scale| *scale > 0.0).unwrap_or(1.0) as f32,
            scale_y: self.scale_y * node.num("scale_y").filter(|scale| *scale > 0.0).unwrap_or(1.0) as f32,
            members: self.members.clone(),
            ..*self
        }
    }
}

pub(super) struct Renderer<'a, 'b> {
    pub cx: &'a mut Cx<'b>,
    skip: &'a [&'a str],
    /// Menus hand picked operators back instead of running them.
    pub picked: Option<&'a mut Option<Action>>,
    /// Values of operator properties that belong to no data-block (operator dialogs).
    pub locals: Option<&'a mut Map<String, Json>>,
    pub language: Option<Arc<crate::theme::Translations>>,
}

impl<'a, 'b> Renderer<'a, 'b> {
    fn new(ui: &Ui, cx: &'a mut Cx<'b>) -> Self {
        Self { cx, skip: &[], picked: None, locals: None, language: crate::theme::Translations::get(ui.ctx()) }
    }

    pub(super) fn translate<'t>(&'t self, text: &'t str) -> &'t str {
        match &self.language {
            Some(language) if !text.is_empty() => language.message("", text),
            _ => text,
        }
    }
}

/// Draws `request` and runs what it picks; false while its record is not yet here.
pub(crate) fn draw(ui: &mut Ui, cx: &mut Cx<'_>, request: Request<'_>) -> bool {
    let kind = if request.what == "header" { Kind::Header } else { Kind::Panel };
    draw_with(ui, cx, request, kind, &Map::new(), None)
}

fn draw_with(ui: &mut Ui, cx: &mut Cx<'_>, request: Request<'_>, kind: Kind, members: &Map<String, Json>,
    picked: Option<&mut Option<Action>>) -> bool
{
    let Some(decoded) = record(cx, request, members) else {
        fields::busy(ui, ui.spacing().interact_size.y);
        return false;
    };
    match &*decoded {
        Ok(root) => {
            let mut style = Style::root(kind, request.region, members);
            style.searching = !request.search.is_empty();
            let mut renderer = Renderer::new(ui, cx);
            renderer.skip = request.skip;
            renderer.picked = picked;
            renderer.root(ui, root, &mut style);
            if request.context == "MODIFIER" && crate::redraw_trace::enabled("properties") {
                crate::redraw_trace::properties(ui, cx.area, root);
            }
        }
        Err(error) => {
            ui.weak("Interface unavailable").on_hover_text(error);
        }
    }
    true
}

/// Draws a menu, returning the picked operator. False when Blender's class draws
/// nothing here.
pub(crate) fn menu(ui: &mut Ui, cx: &mut Cx<'_>, name: &str) -> (bool, Option<Action>) {
    menu_in(ui, cx, name, "WINDOW")
}

pub(crate) fn menu_in(ui: &mut Ui, cx: &mut Cx<'_>, name: &str, region: &'static str) -> (bool, Option<Action>) {
    let request = Request::new("menu", region, name);
    let Some(decoded) = record(cx, request, &Map::new()) else {
        ui.spinner();
        return (true, None);
    };
    let Ok(root) = &*decoded else { return (false, None) };
    if root.children.is_empty() {
        return (false, None);
    }
    let mut picked = None;
    let mut style = Style::root(Kind::Menu, region, &Map::new());
    let mut renderer = Renderer::new(ui, cx);
    renderer.picked = Some(&mut picked);
    renderer.root(ui, root, &mut style);
    (true, picked)
}

/// Whether a panel's class polls and draws something in this area.
pub(crate) fn available(cx: &mut Cx<'_>, name: &str) -> bool {
    record(cx, Request::class(name), &Map::new())
        .is_some_and(|decoded| decoded.as_ref().as_ref().is_ok_and(|root| !root.children.is_empty()))
}

/// Search the visible Properties tabs without changing the active context.
pub(crate) fn property_search(cx: &mut Cx<'_>, tabs: &[&str], search: &str) -> Shown {
    if search.is_empty() {
        cx.client.layouts.search_open.remove(&cx.area);
        return None;
    }
    let state = cx.client.layouts.search_open.entry(cx.area).or_default();
    if state.0 != search {
        state.0.clear();
        state.0.push_str(search);
        state.1 = (0, BTreeMap::new());
    }
    let request = Request { space: "PROPERTIES", contexts: tabs, search,
        ..Request::new("property_search", "WINDOW", "") };
    record(cx, request, &Map::new())
}

/// The sidebar tabs and its persisted selection history, from the same region record.
pub(crate) fn sidebar_categories(cx: &mut Cx<'_>, request: Request<'_>) -> (Vec<String>, Vec<String>) {
    let Some(decoded) = record(cx, request, &Map::new()) else { return (Vec::new(), Vec::new()) };
    let Ok(root) = &*decoded else { return (Vec::new(), Vec::new()) };
    let names = |key| root.get(key).map(Value::list).unwrap_or_default().iter()
        .filter_map(Value::as_str).map(str::to_owned).collect();
    (names("categories"), names("category_history"))
}

/// The sidebar tabs of a region, in Blender's order.
pub(crate) fn categories(cx: &mut Cx<'_>, request: Request<'_>) -> Vec<String> {
    sidebar_categories(cx, request).0
}

/// Draws an add-on panel layout given in the record's JSON form.
pub(crate) fn layout(ui: &mut Ui, cx: &mut Cx<'_>, tree: &Json) {
    if let Some(root) = Node::from_json(tree) {
        let mut style = Style::root(Kind::Panel, "WINDOW", &Map::new());
        Renderer::new(ui, cx).root(ui, &root, &mut style);
    }
}

/// Draws the properties of operator `idname` as Blender's redo panel lays them out for
/// `values`; edits go back to `values`.
pub(crate) fn operator(ui: &mut Ui, cx: &mut Cx<'_>, idname: &str, values: &mut Map<String, Json>, shown: &mut Shown) {
    let mut request = Request::class(idname);
    request.what = "operator";
    let mut members = Map::new();
    members.insert("operator_values".to_owned(), Json::Object(values.clone()));
    if let Some(decoded) = record(cx, request, &members) {
        *shown = Some(decoded);
    }
    let Some(decoded) = shown.clone() else {
        fields::busy(ui, ui.spacing().interact_size.y);
        return;
    };
    match &*decoded {
        Ok(root) => {
            let mut style = Style::root(Kind::Popover, "WINDOW", &Map::new());
            let mut renderer = Renderer::new(ui, cx);
            renderer.locals = Some(values);
            renderer.root(ui, root, &mut style);
        }
        Err(error) => {
            ui.weak("Interface unavailable").on_hover_text(error);
        }
    }
}

/// Draws an operator's own `draw` layout; edits of its properties go to `values`.
pub(crate) fn dialog(ui: &mut Ui, cx: &mut Cx<'_>, tree: &Json, values: &mut Map<String, Json>) {
    if let Some(root) = Node::from_json(tree) {
        let mut style = Style::root(Kind::Popover, "WINDOW", &Map::new());
        let mut renderer = Renderer::new(ui, cx);
        renderer.locals = Some(values);
        renderer.root(ui, &root, &mut style);
    }
}

/// The area's `TOOL_HEADER` region, when the space shows it.
pub(crate) fn tool_header(ui: &mut Ui, cx: &mut Cx<'_>) {

    const SHOWN: &str = "return C.window.screen.areas[params.area]?.spaces.active?.show_region_tool_header===true";
    let area = cx.area;
    let shown = cx.client.panel_query(&format!("record:tool-header:{area}"), SHOWN, json!({"area": area}),crate::client::PanelReadScope::SelectionInvariant)
        .and_then(|result| result.as_ref().ok())
        .and_then(Json::as_bool);
    if shown != Some(true) {
        return;
    }
    let mut request = Request::header();
    request.region = "TOOL_HEADER";
    let size = egui::vec2((ui.available_width() - 16.0).max(0.0), crate::theme::UNIT);
    let (bounds, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), size.y), egui::Sense::hover());
    let controls = egui::Rect::from_center_size(bounds.center(), size);
    let mut header = ui.new_child(egui::UiBuilder::new().max_rect(controls)
        .layout(egui::Layout::left_to_right(egui::Align::Center)));
    header.set_clip_rect(ui.clip_rect().intersect(bounds));
    scroll_header(&mut header, cx, request, ("tool-header", area));
}

/// Draw a header with its visible View2D width for expanding spacers.
pub(crate) fn draw_header(ui: &mut Ui, cx: &mut Cx<'_>, request: Request<'_>, width: f32) {
    let salt = ui.scope_id().with("header-width");
    ui.data_mut(|data| data.insert_temp(salt, width));
    draw(ui, cx, request);
}

/// One View2D strip, including its visible width for expanding spacers.
pub(crate) fn scroll_header(ui: &mut Ui, cx: &mut Cx<'_>, request: Request<'_>, id: impl egui::AsIdSalt) {
    let viewport = ui.available_rect_before_wrap();
    let id = ui.make_persistent_id(id);
    let drag = id.with("pan");
    let offset = id.with("offset");
    let (pressed, holding, delta) = ui.input(|input| {
        (input.pointer.button_pressed(egui::PointerButton::Middle),
            input.pointer.button_down(egui::PointerButton::Middle), input.pointer.delta().x)
    });
    if pressed && ui.rect_contains_pointer(viewport) {
        ui.data_mut(|data| data.insert_temp(drag, true));
    }
    let mut scroll = egui::ScrollArea::horizontal().id_salt(id).auto_shrink([false, true])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
    if holding && ui.data(|data| data.get_temp::<bool>(drag)).unwrap_or(false) {
        let last = ui.data(|data| data.get_temp::<f32>(offset)).unwrap_or_default();
        scroll = scroll.horizontal_scroll_offset((last - delta).max(0.0));
        ui.set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if !holding {
        ui.data_mut(|data| data.remove::<bool>(drag));
    }
    let result = scroll.show(ui, |ui| {
        // The View2D clips the strip; it never compresses the strip's controls.
        let mut strip = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_max(
            ui.available_rect_before_wrap().min, egui::pos2(f32::INFINITY, viewport.bottom()),
        )));
        draw_header(&mut strip, cx, request, viewport.width());
        ui.advance_cursor_after_rect(strip.min_rect());
    });
    ui.data_mut(|data| data.insert_temp(offset, result.state.clamped_offset().x));
}

/// Class labels by idname, for menu titles before a record arrives.
pub(crate) fn label(id: &str) -> Option<&'static str> {
    static LABELS: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
        include_str!("../ui_labels.tsv").lines().filter_map(|line| line.split_once('\t')).collect()
    });
    LABELS.get(id).copied()
}
