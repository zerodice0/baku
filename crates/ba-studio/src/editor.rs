//! The contract every editor implements. The app owns the areas, the layout and the client.

use crate::client::Client;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Space {
    View3d,
    Image,
    Uv,
    Node,
    Sequence,
    Clip,
    DopeSheet,
    Graph,
    Nla,
    Text,
    Console,
    Info,
    Outliner,
    Properties,
    FileBrowser,
    AssetBrowser,
    Spreadsheet,
    Preferences,
    Project,
}

/// What a layout asks of the window that shows it, done after the frame.
pub enum HostRequest {
    /// The editor type picked in the area's header, as `Area.ui_type`.
    ChangeType(String),
    Workspace(String),
    Operator { id: String, args: serde_json::Value, exec: &'static str, region: &'static str, members: serde_json::Value },
}

pub struct Cx<'a> {
    pub client: &'a mut Client,
    /// Index of this editor's area in `C.window.screen.areas`.
    pub area: usize,
    pub host: Vec<HostRequest>,
}

impl Cx<'_> {
    /// Identifies a rendered subregion for keymap dispatch in this editor's body.
    pub fn register_region(&mut self,kind:&'static str,rect:egui::Rect) {self.client.register_region(kind,rect);}
}

pub trait Editor {
    fn space(&self) -> Space;
    /// Begins an editor-owned transform, which previews without authoring until confirmed.
    fn begin_transform(&mut self, _id:&str) -> bool { false }
    /// Offers an operator, from the keymap or a menu, that the editor runs itself
    /// with these arguments in this region.
    fn begin_editor_transform(&mut self,id:&str,_args:&serde_json::Value,_region:&'static str,
        _origin:Option<egui::Pos2>,_release:Option<egui::PointerButton>)->bool
    {
        self.begin_transform(id)
    }
    fn transform_active(&self) -> bool { false }
    /// Moves keyboard focus to the editor's search field, as Blender's `*.start_filter` does.
    fn focus_filter(&mut self) -> bool { false }
    /// Name of the active Blender tool's factory keymap, if this editor exposes one.
    fn active_tool_keymap(&self) -> Option<&'static str> { None }
    /// Check before dispatching a pointer binding already translated by the editor.
    fn owns_pointer_binding(&self, _operator:&str) -> bool { false }
    /// The area's main region and side regions.
    fn body(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>);
}
