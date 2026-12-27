use crate::{editor::{Cx, Editor, Space}, view3d::Viewport};

pub struct View3d {
    space: Space,
    viewport: Viewport,
}

impl View3d {
    pub fn new(space: Space) -> Self {
        Self { space, viewport: Viewport::default() }
    }
}

impl Editor for View3d {
    fn space(&self) -> Space {
        self.space
    }
    fn body(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        self.viewport.body(ui, cx);
    }

    fn begin_transform(&mut self,id:&str)->bool {
        self.viewport.begin_transform(id)
    }

    fn transform_active(&self)->bool {
        self.viewport.transform_active()
    }

    fn active_tool_keymap(&self)->Option<&'static str> {
        self.viewport.active_tool_keymap()
    }

    fn owns_pointer_binding(&self,operator:&str)->bool {
        self.viewport.owns_pointer_binding(operator)
    }
}
