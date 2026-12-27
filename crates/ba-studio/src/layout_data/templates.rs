//! `template_*` layout items. Widgets Blender builds in C arrive as ordinary child
//! nodes; this draws the rest: selectors, browsers, the status bar and the like.

use super::field::{self, Field};
use super::{Kind, Renderer, Style, icons};
use crate::client::{OpContext, Write};
use crate::editor::HostRequest;
use crate::editors::image::{Scope, ScopeMode};
use crate::theme;
use ba_protocol::ui::{Node, Value};
use egui::{Button, Color32, Sense, Ui, vec2};
use serde_json::{Value as Json, json};
use std::sync::{Arc, Mutex};

/// The editor types of the area header's selector: label, `ui_type`, icon, column.
pub(crate) const SPACES: &[(&str, &str, &str, &str)] = &[
    ("3D Viewport", "VIEW_3D", "VIEW3D", "General"),
    ("Image Editor", "IMAGE_EDITOR", "IMAGE", "General"),
    ("UV Editor", "UV", "UV", "General"),
    ("Compositor", "CompositorNodeTree", "NODE_COMPOSITING", "General"),
    ("Texture Node Editor", "TextureNodeTree", "NODE_TEXTURE", "General"),
    ("Geometry Node Editor", "GeometryNodeTree", "GEOMETRY_NODES", "General"),
    ("Shader Editor", "ShaderNodeTree", "NODE_MATERIAL", "General"),
    ("Video Sequencer", "SEQUENCE_EDITOR", "SEQUENCE", "General"),
    ("Movie Clip Editor", "CLIP_EDITOR", "TRACKER", "General"),
    ("Dope Sheet", "DOPESHEET", "ACTION", "Animation"),
    ("Timeline", "TIMELINE", "TIME", "Animation"),
    ("Graph Editor", "FCURVES", "GRAPH", "Animation"),
    ("Drivers", "DRIVERS", "DRIVER", "Animation"),
    ("Nonlinear Animation", "NLA_EDITOR", "NLA", "Animation"),
    ("Text Editor", "TEXT_EDITOR", "TEXT", "Scripting"),
    ("Python Console", "CONSOLE", "CONSOLE", "Scripting"),
    ("Info", "INFO", "INFO", "Scripting"),
    ("Outliner", "OUTLINER", "OUTLINER", "Data"),
    ("Properties", "PROPERTIES", "PROPERTIES", "Data"),
    ("File Browser", "FILES", "FILEBROWSER", "Data"),
    ("Asset Browser", "ASSETS", "ASSET_MANAGER", "Data"),
    ("Spreadsheet", "SPREADSHEET", "SPREADSHEET", "Data"),
    ("Preferences", "PREFERENCES", "PREFERENCES", "Data"),
    ("Project", "PROJECT", "PROJECT", "Data"),
];

/// Seconds a report stays in the status bar.
const REPORT_SECONDS: f64 = 6.0;

const ACTIVE_MODE: &str = r#"
const o=C.active_object,t=C.scene.tool_settings;
if(!o)return null;
if(o.type!=='MESH')return null;
if(o.mode==='EDIT')return {mode:o.mode,selection:Array.from(t.mesh_select_mode)};
if(!['VERTEX_PAINT','WEIGHT_PAINT','TEXTURE_PAINT'].includes(o.mode))return null;
return {mode:o.mode,face:o.data.use_paint_mask,vertex:o.data.use_paint_mask_vertex,
    bone:C.pose_object?o.data.use_paint_bone_selection:null};
"#;

const WORKSPACES: &str = r#"return {active:C.window?.workspace?.name??'',
    names:Array.from(D.workspaces).sort((a,b)=>a._studio_order-b._studio_order||(a.name<b.name?-1:a.name>b.name?1:0)).map(w=>w.name)};"#;

impl Renderer<'_, '_> {
    pub(super) fn template(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let drawn = !node.children.is_empty();
        match node.kind.as_str() {
            "template_header" => self.editor_type(ui),
            "template_ID_tabs" => self.workspace_tabs(ui, node),
            "template_color_ramp" => self.ramp(ui, node, style),
            "template_curve_mapping" | "template_curveprofile" => self.curves(ui, node, style),
            "template_palette" => self.palette(ui, node, style),
            "template_preview" => self.preview(ui, node, style),
            "template_bone_collection_tree" | "template_shape_key_tree" | "template_grease_pencil_layer_tree"
            | "template_light_linking_collection" | "template_node_tree_interface"
            | "template_project_asset_libraries_tree" => self.tree(ui, node, style),
            // Anything Blender laid out as widgets is already here.
            _ if drawn => self.children(ui, node, style),
            "template_ID_session_uid" if node.str("owner").is_empty() => self.session_uid(ui, node),
            "template_ID" | "template_ID_session_uid" | "template_ID_preview" | "template_any_ID" | "template_action" => {
                self.id_browser(ui, node, style);
            }
            "template_search" | "template_search_preview" => self.template_search(ui, node, style),
            "template_icon_view" => self.icon_view(ui, node),
            "template_color_picker" => self.color_picker(ui, node),
            "template_icon" => {
                let value = node.get("icon_value").and_then(Value::as_str).unwrap_or_default();
                icons::label(ui, value, "");
            }
            "template_matrix" => self.matrix(ui, node),
            "template_node_socket" => {
                let channel = |i: usize| node.get("color").map_or(0.5, |c| c.list().get(i).and_then(Value::as_f64).unwrap_or(1.0)) as f32;
                let (rect, _) = ui.allocate_exact_size(vec2(theme::UNIT * 0.6, theme::UNIT), Sense::hover());
                ui.painter().circle_filled(rect.center(), rect.width() * 0.5,
                    Color32::from(egui::Rgba::from_rgba_unmultiplied(channel(0), channel(1), channel(2), channel(3))));
            }
            "template_running_jobs" => self.jobs(ui),
            "template_reports_banner" => self.reports(ui),
            "template_input_status" => self.input_status(ui),
            "template_status_info" => self.status_info(ui),
            "template_modifiers" | "template_constraints" | "template_shaderfx" | "template_strip_modifiers" => {
                self.stack(ui, &node.kind);
            }
            "template_node_inputs" => self.node_inputs(ui),
            "template_header_3D_mode" | "template_edit_mode_selection" => self.select_modes(ui, node, style),
            "template_operator_search" | "template_menu_search" => self.operator_search(ui, style),
            "template_recent_files" | "template_recent_projects" => self.recent_files(ui, style),
            "template_asset_shelf_popover" => {
                let shelf = node.str("asset_shelf");
                let icon = node.str("icon");
                if ui.button(icons::rich(ui, if icons::shown(icon) { icon } else { "ASSET_MANAGER" }, "Assets")).clicked() {
                    self.invoke(node, "wm.call_asset_shelf_popover", json!({"name": shelf}), style);
                }
            }
            "template_histogram" if node.str("id") == "sample_histogram" => self.scope(ui, ScopeMode::SampleLine),
            "template_histogram" => self.scope(ui, ScopeMode::Histogram),
            "template_waveform" => self.scope(ui, ScopeMode::Waveform),
            "template_vectorscope" => self.scope(ui, ScopeMode::Vectorscope),
            "template_event_from_keymap_item" => {
                if let Some(kind) = node.get("item").and_then(|item| item.get("name")).and_then(Value::as_str) {
                    ui.label(kind);
                }
            }
            _ if !node.str("id").is_empty() && !node.str("owner").is_empty() => self.property(ui, node, style),
            _ => {}
        }
    }

    fn select_modes(&mut self, ui: &mut Ui, node: &Node, style: &Style) {
        let Some(state) = self.cx.client.panel_query("record:active-mode", ACTIVE_MODE, json!({}),crate::client::PanelReadScope::MeshSelectionInvariant)
            .and_then(|result|result.as_ref().ok()).cloned() else { return };
        if state["mode"] == "EDIT" {
            for (index,(icon,label,value)) in [
                ("VERTEXSEL","Vertex","VERT"),("EDGESEL","Edge","EDGE"),("FACESEL","Face","FACE")
            ].into_iter().enumerate() {
                let button=Button::new(icons::rich(ui,icon,"")).selected(state["selection"][index]==true);
                if ui.add(button).on_hover_text(label).clicked() {
                    self.invoke(node,"mesh.select_mode",json!({"type":value,"use_extend":ui.input(|i|i.modifiers.shift)}),style);
                }
            }
        } else if node.kind=="template_header_3D_mode" {
            for (key,label,icon,property) in [
                ("face","Face Selection Mask","FACESEL","use_paint_mask"),
                ("vertex","Vertex Selection Mask","VERTEXSEL","use_paint_mask_vertex"),
                ("bone","Bone Selection Mask","BONE_DATA","use_paint_bone_selection"),
            ] {
                if state["mode"]=="TEXTURE_PAINT"&&key!="face"{continue;}
                let Some(enabled)=state[key].as_bool() else {continue};
                let button=Button::new(icons::rich(ui,icon,"")).selected(enabled);
                if ui.add(button).on_hover_text(label).clicked(){
                    self.cx.client.set("C.active_object.data",property,json!(!enabled));
                }
            }
        }
    }

    fn editor_type(&mut self, ui: &mut Ui) {
        let area = self.cx.area;
        let key = format!("record:area-type:{area}");
        let current = self.cx.client
            .panel_query(&key, "return C.window.screen.areas[params.area]?.ui_type??''", json!({"area": area}),crate::client::PanelReadScope::SelectionInvariant)
            .and_then(|result| result.as_ref().ok())
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned();
        let found = SPACES.iter().find(|space| space.1 == current);
        let mut title = icons::rich(ui, found.map_or("WINDOW", |space| space.2), "");
        if let Some(arrow) = icons::image(ui, "DOWNARROW_HLT") {
            title.push_right(arrow.fit_to_exact_size(vec2(9.0, 9.0)));
        }
        let button = Button::new(title).gap(3.0).min_size(vec2(32.0, theme::UNIT)).frame_when_inactive(false);
        let response = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
            theme::menus(ui);
            let mut column = "";
            for &(label, id, icon, group) in SPACES {
                if group != column {
                    if !column.is_empty() {
                        ui.separator();
                    }
                    ui.weak(self.translate(group));
                    column = group;
                }
                let text = icons::rich(ui, icon, self.translate(label));
                if ui.add(Button::selectable(current == id, text)).clicked() {
                    if current != id {
                        self.cx.host.push(HostRequest::ChangeType(id.to_owned()));
                    }
                    ui.close();
                }
            }
        }).0;
        response.on_hover_text(found.map_or("Editor Type", |space| space.0));
    }

    fn workspace_tabs(&mut self, ui: &mut Ui, node: &Node) {
        let Some((active, names)) = self.cx.client.panel_query("record:workspaces", WORKSPACES, Json::Null,crate::client::PanelReadScope::SelectionInvariant)
            .and_then(|result| result.as_ref().ok())
            .map(|value| {
                let names: Vec<String> = value["names"].as_array().into_iter().flatten()
                    .filter_map(Json::as_str).map(str::to_owned).collect();
                (value["active"].as_str().unwrap_or_default().to_owned(), names)
            })
        else {
            ui.spinner();
            return;
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            ui.spacing_mut().button_padding.x = 10.0;
            for name in &names {
                let chosen = *name == active;
                let text = egui::RichText::new(self.translate(name))
                    .color(if chosen { theme::FOREGROUND } else { theme::SUBDUED });
                let response = ui.add(Button::new(text).fill(if chosen { theme::HEADER } else { theme::TOP })
                    .stroke(egui::Stroke::NONE).min_size(vec2(0.0, theme::UNIT)));
                if response.clicked() && !chosen {
                    self.cx.host.push(HostRequest::Workspace(name.clone()));
                }
                response.context_menu(|ui| {
                    for (label, operator) in [("Duplicate", "workspace.duplicate"), ("Delete", "workspace.delete"),
                        ("Reorder to Front", "workspace.reorder_to_front"), ("Reorder to Back", "workspace.reorder_to_back")]
                    {
                        if ui.button(label).clicked() {
                            self.cx.client.op_in(operator, json!({}), OpContext {
                                area: self.cx.area, region: "WINDOW", exec: "EXEC_DEFAULT",
                                members: json!({"workspace_name": name}),
                            });
                            ui.close();
                        }
                    }
                });
            }
            let new = node.str("new");
            if !new.is_empty() && ui.add(icons::button(ui, "ADD", "").frame(false)).on_hover_text("Add Workspace").clicked() {
                self.cx.client.op_in(new, json!({}), OpContext {
                    area: self.cx.area, region: "WINDOW", exec: "INVOKE_DEFAULT", members: Json::Null,
                });
            }
        });
    }

    /// The data-block selector: preview or icon, search list, name, fake user,
    /// new, open and unlink.
    fn id_browser(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let field = Field { owner: node.str("owner"), id: node.str("id"), node };
        if field.owner.is_empty() || node.str("collection").is_empty() {
            return self.property(ui, node, style);
        }
        let collection = node.str("collection");
        let key = field.id_for(self.cx.area, None);
        let value = field.current(ui, key, None);
        let name = value.get("pointer").and_then(Value::as_str).unwrap_or_default().to_owned();
        let previews = node.kind == "template_ID_preview";
        let new = node.str("new");
        let open = node.str("open");
        let unlink = node.str("unlink");
        let filled = !name.is_empty();
        let fake_slot = !matches!(collection, "objects" | "collections" | "scenes" | "screens" | "workspaces");
        let can_unlink = filled && !field.readonly() && (!unlink.is_empty()
            || !matches!((collection, field.id), ("objects", "active") | ("scenes", "scene")));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.spacing_mut().button_padding.x = 2.0;
            let icon = match node.str("icon") {
                "" | "NONE" if collection == "scenes" => "SCENE_DATA",
                "" | "NONE" => "FILE",
                icon => icon,
            };
            let mut atoms = icons::rich(ui, icon, "");
            if let Some(arrow) = icons::image(ui, "TRIA_DOWN") {
                atoms.push_right(arrow.fit_to_exact_size(vec2(8.0, 8.0)));
            }
            let (_, picked) = field::picker(ui, Button::new(atoms).gap(2.0).min_size(vec2(30.0, theme::UNIT)), |ui, needle| {
                let Some(list) = field::names(self.cx, collection) else {
                    ui.spinner();
                    return None;
                };
                let list: Vec<String> = list.iter().filter_map(Json::as_str).map(str::to_owned).collect();
                let matching = list.iter().filter(|n| needle.is_empty() || n.to_lowercase().contains(needle));
                if !previews {
                    return field::rows(ui, needle, &name, list.iter().map(String::as_str));
                }
                let mut picked = None;
                ui.horizontal_wrapped(|ui| {
                    for item in matching {
                        let side = vec2(theme::UNIT * 4.0, theme::UNIT * 4.0);
                        let expression = format!("D.{collection}.get({})", Json::String(item.clone()));
                        let response = match self.preview_texture(ui, &expression) {
                            Some(texture) => {
                                let image = egui::Image::new((texture.id(), side));
                                ui.add(Button::image(image).selected(*item == name))
                            }
                            None => ui.add(Button::selectable(*item == name, item.as_str()).min_size(side).truncate()),
                        };
                        if response.on_hover_text(item.as_str()).clicked() {
                            picked = Some(item.clone());
                        }
                    }
                });
                picked
            });
            if let Some(picked) = picked {
                let path = format!("D.{collection}.get({})", Json::String(picked));
                self.cx.client.set_path(field.owner, field.id, &path);
            }
            if filled {
                let item = format!("D.{collection}.get({})", Json::String(name.clone()));
                let info = self.cx.client.panel_query(&format!("record:id:{item}"),
                    "const d=eval(params.id);return d?[d.users??0,d.use_fake_user===true,d.library!=null]:null",
                    json!({"id": item}),crate::client::PanelReadScope::SelectionInvariant)
                    .and_then(|result| result.as_ref().ok())
                    .cloned()
                    .unwrap_or_default();
                let linked = info[2] == true;
                // Renaming the data-block in place.
                let edit = ui.make_persistent_id("name");
                let mut text = ui.data(|data| data.get_temp::<String>(edit)).unwrap_or_else(|| name.clone());
                let users = info[0].as_i64().unwrap_or(0);
                let trailing = [users > 1 && collection != "scenes", fake_slot, !new.is_empty(), !open.is_empty(), can_unlink]
                    .into_iter().filter(|&show| show).count();
                let width = if style.kind == Kind::Header {
                    if collection == "scenes" { 102.0 } else { 80.0 }
                } else {
                    (ui.available_width() - trailing as f32 * theme::UNIT).max(0.0)
                };
                let response = ui.add_enabled(!linked, egui::TextEdit::singleline(&mut text).id(edit)
                    .margin(egui::Margin::symmetric(4, 0)).min_size(vec2(width, theme::UNIT))
                    .desired_width((width - 8.0).max(0.0)));
                if response.lost_focus() {
                    ui.data_mut(|data| data.remove::<String>(edit));
                    if text != name && !text.is_empty() && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.cx.client.write("name", vec![Write::new(&item, "name", text.into())]);
                    }
                } else if response.has_focus() {
                    ui.data_mut(|data| data.insert_temp(edit, text));
                }
                if users > 1 && collection != "scenes" && ui.button(users.to_string())
                    .on_hover_text("Number of users; click to make a single-user copy").clicked()
                {
                    field.operate(self.cx, None, "ui.id_make_single_user", json!({}));
                }
                let fake = info[1] == true;
                if fake_slot && ui.add(icons::button(ui, if fake { "FAKE_USER_ON" } else { "FAKE_USER_OFF" }, "").selected(fake))
                    .on_hover_text("Fake User: keep this data-block when unused").clicked()
                {
                    self.cx.client.write("use_fake_user", vec![Write::new(&item, "use_fake_user", (!fake).into())]);
                }
            }
            for (operator, caption, icon, partner) in [
                (new, "New", if filled { "DUPLICATE" } else { "ADD" }, open),
                (open, "Open", "FILEBROWSER", new),
            ] {
                if operator.is_empty() { continue; }
                let caption = self.translate(caption);
                let (label, width) = if filled { ("", theme::UNIT) } else {
                    let minimum = theme::UNIT * if partner.is_empty() { 6.0 } else { 3.0 };
                    (caption, minimum.max(super::draw::text_width(ui, caption) + theme::UNIT * 1.5))
                };
                if ui.add(icons::button(ui, icon, label).min_size(vec2(width, theme::UNIT)))
                    .on_hover_text(caption).clicked()
                {
                    field.operate(self.cx, None, operator, json!({}));
                }
            }
            if can_unlink && ui.add(icons::button(ui, "X", "")).on_hover_text("Unlink").clicked() {
                if unlink.is_empty() {
                    let mut sink = None;
                    field.commit(ui, self.cx, &mut sink, None, Value::Null);
                } else {
                    field.operate(self.cx, None, unlink, json!({}));
                }
            }
        });
    }

    /// `template_search`: the property picks from another data-block's collection.
    fn template_search(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let search = node.get("search_data").and_then(|data| data.get("owner")).and_then(Value::as_str);
        let Some(search) = search else {
            return self.property(ui, node, style);
        };
        let mut picker = node.clone();
        picker.set("search_owner", Value::Str(search.to_owned()));
        self.prop_search(ui, &picker, style);
        ui.horizontal(|ui| {
            for (key, label) in [("new", "➕ New"), ("unlink", "✖")] {
                let operator = node.str(key);
                if !operator.is_empty() && ui.button(label).clicked() {
                    self.invoke(node, operator, json!({}), style);
                }
            }
        });
    }

    fn icon_view(&mut self, ui: &mut Ui, node: &Node) {
        let field = Field { owner: node.str("owner"), id: node.str("id"), node };
        let key = field.id_for(self.cx.area, None);
        let value = field.current(ui, key, None);
        let current = value.as_str().unwrap_or_default();
        let labels = node.flag("show_labels", false);
        let side = theme::UNIT * node.num("scale").unwrap_or(6.0) as f32 * 0.6;
        let item = field::items(&field).find(|item| item.id == current);
        let (mark, name) = item.map_or(("", current), |item| (item.icon, item.name));
        let button = Button::new(icons::rich(ui, mark, name)).min_size(vec2(side, side));
        let mut pick = None;
        egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
            ui.set_max_width(theme::UNIT * 14.0);
            ui.horizontal_wrapped(|ui| {
                for item in field::items(&field).filter(|item| !item.id.is_empty()) {
                    let text = icons::rich(ui, item.icon, if labels || !icons::shown(item.icon) { item.name } else { "" });
                    if ui.add(Button::selectable(item.id == current, text).min_size(vec2(theme::UNIT * 2.0, theme::UNIT * 2.0)))
                        .on_hover_text(item.name).clicked()
                    {
                        pick = Some(item.id.to_owned());
                        ui.close();
                    }
                }
            });
        });
        if let Some(pick) = pick {
            let mut sink = self.locals.as_deref_mut();
            field.commit(ui, self.cx, &mut sink, None, Value::Str(pick));
        }
    }

    /// An operator property that holds the session UID of a data-block: `items` pairs each
    /// UID with its name.
    fn session_uid(&mut self, ui: &mut Ui, node: &Node) {
        let Some(values) = self.locals.as_deref_mut() else { return };
        let id = node.str("id");
        let items = node.get("items").map(Value::list).unwrap_or_default();
        let current = values.get(id).and_then(Json::as_i64).or_else(|| node.num("value").map(|uid| uid as i64));
        let name = |item: &Value| item.list().get(1).and_then(Value::as_str).unwrap_or_default().to_owned();
        let uid = |item: &Value| item.list().first().and_then(Value::as_f64).map(|uid| uid as i64);
        let selected = items.iter().find(|item| uid(item) == current).map(name).unwrap_or_default();
        egui::ComboBox::from_id_salt(("session-uid", id)).selected_text(selected).show_ui(ui, |ui| {
            for item in items {
                if ui.selectable_label(uid(item) == current, name(item)).clicked() {
                    values.insert(id.to_owned(), uid(item).into());
                }
            }
        });
    }

    fn matrix(&mut self, ui: &mut Ui, node: &Node) {
        let values = node.get("value").map(Value::list).unwrap_or_default();
        let columns = if values.len() == 9 { 3 } else { 4 };
        egui::Grid::new(("matrix", node.str("owner"), node.str("id"))).show(ui, |ui| {
            for row in values.chunks(columns) {
                for value in row {
                    ui.monospace(format!("{:.4}", value.as_f64().unwrap_or_default()));
                }
                ui.end_row();
            }
        });
    }

    fn jobs(&mut self, ui: &mut Ui) {
        let mut cancel = None;
        for job in self.cx.client.running_jobs() {
            ui.add(egui::ProgressBar::new(job.progress.clamp(0.0, 1.0)).desired_width(104.0).show_percentage())
                .on_hover_text(crate::app::menus::operator_title(&job.operator));
            if ui.small_button("✖").on_hover_text("Cancel the job").clicked() {
                cancel = Some(job.id);
            }
        }
        if let Some(id) = cancel {
            self.cx.client.cancel_job(id);
        }
    }

    fn reports(&mut self, ui: &mut Ui) {
        let count = self.cx.client.reports.len();
        let id = egui::Id::new("studio.report-banner");
        let now = ui.input(|i| i.time);
        let (seen, since) = ui.data(|data| data.get_temp::<(usize, f64)>(id)).unwrap_or((count, f64::MIN));
        let since = if seen == count { since } else { now };
        ui.data_mut(|data| data.insert_temp(id, (count, since)));
        if now - since >= REPORT_SECONDS {
            return;
        }
        let Some((_, result)) = self.cx.client.reports.last() else { return };
        match result {
            Ok(value) => {
                let Some(message) = value["reports"].as_array().and_then(|reports| reports.last()).and_then(Json::as_str)
                else { return };
                icons::label(ui, "INFO", message);
            }
            Err(error) => {
                ui.visuals_mut().override_text_color = Some(ui.visuals().error_fg_color);
                icons::label(ui, "ERROR", error);
            }
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((REPORT_SECONDS - (now - since)).max(0.1)));
    }

    /// The mouse hints of the area under the pointer.
    fn input_status(&mut self, ui: &mut Ui) {
        let area = self.cx.area;
        let key = format!("record:area-kind:{area}");
        let kind = self.cx.client
            .panel_query(&key, "return C.window.screen.areas[params.area]?.type??''", json!({"area": area}),crate::client::PanelReadScope::SelectionInvariant)
            .and_then(|result| result.as_ref().ok())
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned();
        let (left, middle, right) = match kind.as_str() {
            "VIEW_3D" => ("Select", "Rotate View", "Object Context Menu"),
            "IMAGE_EDITOR" | "SEQUENCE_EDITOR" | "CLIP_EDITOR" | "NODE_EDITOR" => ("Select", "Pan View", "Context Menu"),
            "DOPESHEET_EDITOR" | "GRAPH_EDITOR" | "NLA_EDITOR" => ("Select", "Pan View", "Context Menu"),
            "OUTLINER" => ("Select", "Pan", "Context Menu"),
            _ => ("Select", "Pan", "Context Menu"),
        };
        ui.scope(|ui| {
            ui.visuals_mut().override_text_color = Some(ui.visuals().weak_text_color());
            for (icon, label) in [("MOUSE_LMB", left), ("MOUSE_MMB", middle), ("MOUSE_RMB", right)] {
                icons::label(ui, icon, self.translate(label));
                ui.add_space(theme::UNIT * 0.4);
            }
        });
    }

    fn status_info(&mut self, ui: &mut Ui) {
        const STATUS: &str = "const v=C.preferences?.view;let t='';\
            if(v?.show_statusbar_stats===true) try{t=C.scene.statistics(C.view_layer)}catch{}\
            return [t,v?.show_statusbar_version!==false ? bpy.app.version_string : '', bpy.app.online_access===false]";
        let Some(info) = self.cx.client.panel_query("record:status-info", STATUS, Json::Null,crate::client::PanelReadScope::Contextual)
            .and_then(|result| result.as_ref().ok())
        else {
            return;
        };
        let statistics = info[0].as_str().unwrap_or_default();
        let version = info[1].as_str().unwrap_or_default();
        let offline = info[2] == true;
        if !statistics.is_empty() {
            ui.weak(statistics);
        }
        if offline {
            if !statistics.is_empty() { ui.weak("|"); }
            icons::label(ui, "INTERNET_OFFLINE", "");
        }
        if !version.is_empty() {
            if !statistics.is_empty() || offline { ui.weak("|"); }
            ui.weak(version);
        }
    }

    fn operator_search(&mut self, ui: &mut Ui, style: &Style) {
        let id = ui.make_persistent_id("operator-search");
        let mut query = ui.data(|data| data.get_temp::<String>(id)).unwrap_or_default();
        let response = ui.add(egui::TextEdit::singleline(&mut query).hint_text("Search").desired_width(ui.available_width()));
        if ui.memory(|memory| memory.focused().is_none()) {
            response.request_focus();
        }
        let found = if query.is_empty() {
            Vec::new()
        } else {
            crate::app::menus::operator_search(&query, "", "OBJECT", true)
        };
        let mut picked = None;
        egui::ScrollArea::vertical().max_height(theme::UNIT * 16.0).show(ui, |ui| {
            for (operator, label) in found {
                if ui.add(Button::new(label).frame(false)).on_hover_text(operator).clicked() {
                    picked = Some(operator);
                }
            }
        });
        ui.data_mut(|data| data.insert_temp(id, query));
        if let Some(operator) = picked {
            let node = Node::new("operator");
            self.invoke(&node, operator, json!({}), style);
            ui.close();
        }
    }

    fn recent_files(&mut self, ui: &mut Ui, style: &Style) {
        let recent = ui.data(|data| data.get_temp::<Arc<Vec<String>>>(egui::Id::new("studio.recent"))).unwrap_or_default();
        if recent.is_empty() {
            ui.weak("No Recently Opened Files");
        }
        for path in recent.iter() {
            let name = std::path::Path::new(path).file_name().and_then(|name| name.to_str()).unwrap_or(path);
            if ui.add(Button::new(icons::rich(ui, "FILE_BLEND", name)).frame(false)).on_hover_text(path).clicked() {
                let mut node = Node::new("operator");
                node.set("context", Value::Str("EXEC_DEFAULT".to_owned()));
                self.invoke(&node, "wm.open_mainfile", json!({"filepath": path}), style);
                if style.kind == Kind::Menu {
                    ui.close();
                }
            }
        }
    }

    /// The scopes of the image editor this layout belongs to.
    fn scope(&mut self, ui: &mut Ui, mode: ScopeMode) {
        let id = egui::Id::new(("studio.layout-scope", self.cx.area));
        let scope = ui.data_mut(|data| data.get_temp_mut_or_default::<Arc<Mutex<Scope>>>(id).clone());
        if let Ok(mut scope) = scope.lock() {
            let revision = self.cx.client.revision();
            if ui.data(|data| data.get_temp::<u64>(id)) != Some(revision) {
                scope.refresh();
                ui.data_mut(|data| data.insert_temp(id, revision));
            }
            scope.fetch(ui, self.cx);
            scope.draw(ui, mode);
        }
    }
}
