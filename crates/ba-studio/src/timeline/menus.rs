//! Menus and sidebars of the timeline editors, drawn from Blender's classes.

use crate::editor::{Cx, HostRequest};
use crate::layout_data;
use egui::Ui;

/// The items of the menu class `id`; a pick runs in the region it belongs to.
pub(crate) fn entries(ui: &mut Ui, cx: &mut Cx<'_>, id: &str) {
    let region = match id {
        "CLIP_MT_select_graph" | "SEQUENCER_MT_image" | "SEQUENCER_MT_preview_context_menu" => "PREVIEW",
        "DOPESHEET_MT_channel_context_menu" | "NLA_MT_channel_context_menu" => "CHANNELS",
        _ => "WINDOW",
    };
    let (shown, action) = layout_data::menu(ui, cx, id);
    if let Some(action) = action {
        cx.host.push(HostRequest::Operator {
            id: action.id, args: action.args, exec: action.exec, region, members: action.context,
        });
        ui.close();
    }
    if !shown {
        ui.weak("(empty)");
    }
}

pub(crate) fn sidebar(ui: &mut Ui, cx: &mut Cx<'_>, extra: &[&str], draw: impl FnOnce(&mut Ui, &mut Cx<'_>, &str)) {
    let id=ui.id().with(("sidebar-category",cx.area));
    let mut category=ui.data_mut(|data|data.remove_temp::<String>(id)).unwrap_or_default();
    layout_data::sidebar_with(ui,cx,layout_data::Request::region("UI"),&mut category,extra,draw);
    ui.data_mut(|data|data.insert_temp(id,category));
}

#[derive(Default)]
pub(crate) struct Navigation {
    drag: Option<(bool, egui::Pos2, egui::Pos2)>,
}

impl Navigation {
    pub(crate) fn delta(&self, ui:&Ui)->Option<(bool,egui::Vec2)> {
        let (zoom,origin,_)=self.drag?;
        ui.input(|i|i.pointer.interact_pos()).map(|at|(zoom,at-origin))
    }

    pub(crate) fn draw(&mut self, ui:&Ui, rect:egui::Rect) -> Option<(bool,egui::Vec2)> {
        self.draw_motion(ui,rect,|_,_,_|{})
    }

    pub(crate) fn draw_motion(&mut self, ui:&Ui, rect:egui::Rect,
        mut moved:impl FnMut(bool,egui::Pos2,egui::Pos2)) -> Option<(bool,egui::Vec2)> {
        use egui::{Color32, CursorIcon, Event, Key, PointerButton, Rect, Sense, Vec2, pos2};
        let (cancel, origin) = ui.input(|i| (i.key_pressed(Key::Escape), i.pointer.press_origin()));
        if cancel { self.drag = None; }
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
        let mut finished = None;
        let x=(rect.right()-23.).round();
        let top=(rect.top()+23.).round();
        let group=Rect::from_min_max(pos2(x-14.,top-17.),pos2(x+14.,top+47.4));
        painter.rect_filled(group,14.,Color32::from_rgba_unmultiplied(48,48,48,179));
        for (slot,(zoom,icon,label)) in [(true,"VIEW_ZOOM","Zoom In/Out"),(false,"VIEW_PAN","Pan View")].into_iter().enumerate() {
            let center = pos2(x,(rect.top()+23.+30.4*slot as f32).round());
            let hit = Rect::from_center_size(center,Vec2::splat(28.));
            let response = ui.interact(hit,ui.id().with(("view2d-navigate",slot)),Sense::click_and_drag())
                .on_hover_and_drag_cursor(if zoom { CursorIcon::ResizeVertical } else { CursorIcon::Grab })
                .on_hover_text(label);
            let active = response.hovered() || response.dragged();
            if active {painter.circle_filled(center,14.,Color32::from_gray(79));}
            if let Some(image) = layout_data::icons::image(ui,icon) {
                image.tint(Color32::from_gray(if active{255}else{128}))
                    .paint_at(ui,Rect::from_center_size(center,Vec2::splat(16.)));
            }
            if !cancel && response.drag_started_by(PointerButton::Primary) && let Some(origin) = origin {
                self.drag = Some((zoom,origin,origin));
            }
            if let Some((kind,origin,last))=self.drag.as_mut() && *kind==zoom {
                ui.input(|input|{
                    let first=if *last==*origin {
                        input.events.iter().position(|event|matches!(event,Event::PointerButton{
                            button:PointerButton::Primary,pressed:true,..})).map_or(0,|index|index+1)
                    }else{0};
                    for event in &input.events[first..] {
                        match *event {
                            Event::PointerMoved(at) if at!=*last=>{moved(zoom,*last,at);*last=at;}
                            Event::PointerButton{button:PointerButton::Primary,pressed:false,..}=>break,
                            _=>{},
                        }
                    }
                });
            }
            if response.drag_stopped_by(PointerButton::Primary) && let Some((zoom,origin,_)) = self.drag.take()
                && let Some(end) = response.interact_pointer_pos() {
                finished = Some((zoom,end-origin));
            }
        }
        finished
    }
}

pub(crate) fn tools_sidebar(ui: &mut Ui, cx: &mut Cx<'_>) {
    use egui::{Color32, FontId, Rect, Sense, Shape, UiBuilder, epaint::TextShape, pos2, vec2};

    let request = layout_data::Request::region("TOOLS");
    let (tabs,history) = layout_data::sidebar_categories(cx,request);
    let id = ui.id().with(("clip-tools", cx.area));
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, 0., Color32::from_gray(48));
    let selected = ui.data(|data| data.get_temp::<String>(id));
    let mut active = selected.as_deref().and_then(|name|tabs.iter().find(|tab|*tab==name))
        .or_else(||history.iter().find(|tab|tabs.contains(tab)))
        .or_else(||tabs.first()).map_or("",String::as_str);
    let rail = 20_f32.min(rect.width());
    let edge = rect.left() + 1.;
    let mut y = rect.top() + 6.;
    for tab in tabs.iter().map(String::as_str) {
        let font = FontId::proportional(11.);
        let text = ui.painter().layout_no_wrap(tab.to_owned(), font, ui.visuals().text_color());
        let bounds = Rect::from_min_size(pos2(edge, y), vec2(18., text.size().x + 14.));
        let button = ui.interact(bounds, id.with(tab), Sense::click()).on_hover_text(tab);
        if button.clicked() {
            active = tab;
            ui.data_mut(|data| data.insert_temp(id, tab.to_owned()));
            layout_data::select_sidebar_category(cx,"TOOLS",tab);
        }
        let fill = if active == tab { 57 } else if button.hovered() { 48 } else { 31 };
        let p = ui.painter().with_clip_rect(rect);
        p.rect_filled(bounds, 3., Color32::from_gray(fill));
        let at = pos2(bounds.center().x - text.size().y / 2., bounds.center().y + text.size().x / 2.);
        let color = ui.visuals().text_color();
        p.add(Shape::Text(TextShape::new(at, text, color).with_angle(-std::f32::consts::FRAC_PI_2)));
        y = bounds.bottom() + 2.;
    }
    let mut content = rect;
    if !tabs.is_empty() { content.min.x += rail; }
    content = content.shrink2(vec2(5., 3.));
    if !content.is_positive() { return; }
    ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
        ui.set_clip_rect(ui.clip_rect().intersect(content));
        egui::ScrollArea::vertical().id_salt((id, active)).show(ui, |ui| {
            layout_data::draw(ui, cx, layout_data::Request { category: active, ..request });
        });
    });
}
