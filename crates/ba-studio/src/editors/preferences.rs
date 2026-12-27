use crate::editor::{Cx, Editor, Space};
use crate::layout_data::{self, Request};
use egui::ScrollArea;

pub struct SectionEditor {
    space: Space,
}

impl SectionEditor {
    pub fn new(space: Space) -> Self {
        Self { space }
    }
}

impl Editor for SectionEditor {
    fn space(&self) -> Space {
        self.space
    }

    fn body(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        let compact=ui.available_width()<480.;
        let width=if compact {100.} else {160.};
        let nav=egui::Panel::left(egui::Id::new(("preferences-navigation", cx.area))).resizable(true).default_size(width)
            .show_inside(ui, |ui| {
                let execute=egui::Panel::bottom(egui::Id::new(("preferences-execute", cx.area))).resizable(false)
                    .show_separator_line(false)
                    .show_inside(ui, |ui| layout_data::draw(ui, cx, Request::region("EXECUTE")));
                cx.register_region("EXECUTE",execute.response.rect);
                ScrollArea::vertical().id_salt(("preferences-sections", cx.area))
                    .show(ui, |ui| layout_data::draw(ui, cx, Request::region("UI")));
            });
        cx.register_region("UI",nav.response.rect);
        ScrollArea::vertical().id_salt(("preferences", cx.area)).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.with_layout(egui::Layout::top_down(egui::Align::Min),|ui| {
                    ui.set_max_width(1000.);
                    layout_data::draw(ui, cx, Request::region("WINDOW"));
                });
            });
        });
    }
}
