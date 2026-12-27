use std::sync::LazyLock;

pub(crate) fn enabled(editor: &str) -> bool {
    static EDITOR: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("BA_STUDIO_DRAW_TRACE").ok());
    EDITOR.as_deref() == Some(editor)
}

/// Logs the data submitted by a region only when it changes, for pairing with a presented frame.
pub(crate) fn drawn(ui: &egui::Ui, editor: &'static str, area: usize, value: &str) {
    let id = egui::Id::new(("studio.redraw.trace", editor, area));
    let changed = ui.data_mut(|data| {
        if data.get_temp::<String>(id).as_deref() == Some(value) { return false; }
        data.insert_temp(id, value.to_owned());
        true
    });
    if changed { eprintln!("BA_EDITOR_DRAWN\t{editor}\t{value:?}"); }
}

pub(crate) fn properties(ui: &egui::Ui, area: usize, root: &ba_protocol::ui::Node) {
    fn modifier_owner(node: &ba_protocol::ui::Node) -> Option<&str> {
        let owner = node.str("owner");
        if owner.contains(".modifiers[") { return Some(owner); }
        node.children.iter().find_map(modifier_owner)
    }
    if let Some(owner) = modifier_owner(root) { drawn(ui, "properties", area, owner); }
}
