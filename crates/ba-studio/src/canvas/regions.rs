use crate::{editor::Cx, layout_data};
use egui::{Align, Button, Color32, Layout, Rect, Stroke, Ui, UiBuilder, pos2, vec2};
use serde_json::json;

pub(crate) const SIDEBAR_WIDTH: f32 = 280.0;
const TOOLBAR_WIDTH: f32 = 42.0;

#[derive(Clone, Copy)]
pub(crate) struct Regions {
    pub sidebar: Rect,
    pub toolbar: Rect,
    sidebar_alpha: f32,
    toolbar_alpha: f32,
}

impl Regions {
    pub fn new(cx: &Cx<'_>, window: Rect, sidebar: bool, toolbar: bool) -> Self {
        let opacity = |region, fallback| cx.client.side_region_style(region)
            .map_or(if fallback { 1.0 } else { 0.0 }, |(_, _, alpha)| alpha);
        let sidebar_alpha = opacity("UI", sidebar);
        let toolbar_alpha = opacity("TOOLS", toolbar);
        let sidebar = if sidebar_alpha > 0.0 {
            let left = window.right() - SIDEBAR_WIDTH.min(window.width());
            Rect::from_min_max(pos2(left, window.top()), window.max)
        } else { Rect::NOTHING };
        let toolbar = if toolbar_alpha > 0.0 {
            Rect::from_min_size(window.min, vec2(TOOLBAR_WIDTH.min(window.width()), window.height()))
        } else { Rect::NOTHING };
        Self { sidebar, toolbar, sidebar_alpha, toolbar_alpha }
    }

    pub fn blocked(self) -> [Rect; 2] { [self.sidebar, self.toolbar] }

    pub fn draw_sidebar(self, ui: &mut Ui, cx: &mut Cx<'_>, category:&mut String) {
        if !self.sidebar.is_positive() { return; }
        cx.register_region("UI", self.sidebar);
        let mut child = overlay(ui, self.sidebar, "sidebar", self.sidebar_alpha);
        layout_data::sidebar(&mut child,cx,layout_data::Request::region("UI"),category);
    }

    pub fn draw_toolbar(self, ui: &mut Ui, cx: &mut Cx<'_>, space: &str, active: &str, groups: &[&[Tool]]) {
        if !self.toolbar.is_positive() { return; }
        cx.register_region("TOOLS", self.toolbar);
        let mut child = overlay(ui, self.toolbar, "toolbar", self.toolbar_alpha);
        child.spacing_mut().item_spacing.y = 1.0;
        let select = |cx: &mut Cx<'_>, tool: Tool| cx.client.op("wm.tool_set_by_id", json!({"name":tool.id,"space_type":space}), cx.area);
        for group in groups {
            let Some(tool) = group.iter().copied().find(|t| t.id == active).or_else(|| group.first().copied()) else {
                child.add_space(6.0);
                continue;
            };
            let chosen = tool.id == active;
            let button = match tool.geometry_cell() {
                Some(cell)=>Button::new(layout_data::icons::tool(&child,cell,tool.label)).selected(chosen),
                None=>Button::selectable(chosen,layout_data::icons::rich(&child,tool.icon,"")),
            }.min_size(vec2(28.0,27.0));
            let rect = Rect::from_min_size(pos2(self.toolbar.left() + 6.0, child.cursor().top() + 3.0), vec2(28.0, 27.0));
            child.advance_cursor_after_rect(rect);
            let response = child.put(rect, button).on_hover_text(tool.label);
            if response.clicked() { select(cx, tool); }
            if group.len() > 1 {
                let at = rect.right_bottom() - vec2(3.0, 3.0);
                child.painter().add(egui::Shape::convex_polygon(vec![at, at - vec2(4.0, 0.0), at - vec2(0.0, 4.0)],
                    child.visuals().weak_text_color(), Stroke::NONE));
                response.context_menu(|ui| {
                    for &other in *group {
                        if ui.add(Button::selectable(other.id == active, layout_data::icons::rich(ui, other.icon, other.label))).clicked() {
                            select(cx, other);
                            ui.close();
                        }
                    }
                });
            }
        }
    }

    pub fn action_zone(self, ui: &mut Ui, cx: &mut Cx<'_>, window: Rect) {
        if self.toolbar.is_positive() { return; }
        let rect = Rect::from_min_size(window.left_top() + vec2(0.0, 20.0), vec2(12.0, 22.0));
        let response = ui.put(rect, Button::new("").frame(false)).on_hover_text("Show Toolbar (T)");
        let p = pos2(rect.left() + 2.0, rect.center().y);
        let color = if response.hovered() { Color32::WHITE } else { Color32::from_gray(180) };
        ui.painter().line(vec![p - vec2(0.0, 3.5), p + vec2(3.5, 0.0), p + vec2(0.0, 3.5)], Stroke::new(1.0, color));
        if response.clicked() { cx.client.op("screen.region_toggle", json!({"region_type":"TOOLS"}), cx.area); }
    }
}

pub(crate) fn overlay(ui: &mut Ui, rect: Rect, salt: &'static str, alpha: f32) -> Ui {
    let mut child = ui.new_child(UiBuilder::new().id_salt(salt).max_rect(rect).layout(Layout::top_down(Align::Min)));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child.multiply_opacity(alpha);
    child
}

#[derive(Clone, Copy)]
pub(crate) struct Tool { pub id: &'static str, pub label: &'static str, icon: &'static str }

impl Tool {
    fn geometry_cell(self)->Option<usize>{
        Some(match self.id {
            "builtin.select"=>0, "builtin.select_box"=>1, "builtin.select_circle"=>2, "builtin.select_lasso"=>3,
            "builtin.cursor"=>4, "builtin.move"=>5, "builtin.rotate"=>6, "builtin.scale"=>7,
            "builtin.transform"=>8, "builtin.brush"=>17,
            _=>return None,
        })
    }
}

pub(crate) const fn tool(id: &'static str, label: &'static str, icon: &'static str) -> Tool { Tool { id, label, icon } }

pub(crate) const SELECT: &[Tool] = &[
    tool("builtin.select", "Tweak", "RESTRICT_SELECT_OFF"),
    tool("builtin.select_box", "Select Box", "SELECT_SET"),
    tool("builtin.select_circle", "Select Circle", "SELECT_SET"),
    tool("builtin.select_lasso", "Select Lasso", "SELECT_SET"),
];
pub(crate) const ANNOTATE: &[Tool] = &[
    tool("builtin.annotate", "Annotate", "GREASEPENCIL"),
    tool("builtin.annotate_line", "Annotate Line", "GREASEPENCIL"),
    tool("builtin.annotate_polygon", "Annotate Polygon", "GREASEPENCIL"),
    tool("builtin.annotate_eraser", "Annotate Eraser", "GREASEPENCIL"),
];
