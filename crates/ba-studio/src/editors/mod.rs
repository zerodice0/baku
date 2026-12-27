use crate::editor::{Editor, Space};

pub mod view3d;
pub mod image;
pub mod node;
pub mod sequence;
mod sequence_preview;
pub mod clip;
pub mod animation;
pub mod text;
pub mod outliner;
pub mod properties;
pub mod files;
pub mod spreadsheet;
pub mod preferences;

pub fn open(space: Space) -> Box<dyn Editor> {
    match space {
        Space::View3d => Box::new(view3d::View3d::new(space)),
        Space::Image => Box::new(image::Image::new(space)),
        Space::Uv => Box::new(image::Image::new(space)),
        Space::Node => Box::new(node::Node::new(space)),
        Space::Sequence => Box::new(sequence::Sequence::new(space)),
        Space::Clip => Box::new(clip::Clip::new(space)),
        Space::DopeSheet => Box::new(animation::Animation::new(space)),
        Space::Graph => Box::new(animation::Animation::new(space)),
        Space::Nla => Box::new(animation::Animation::new(space)),
        Space::Text => Box::new(text::Text::new(space)),
        Space::Console => Box::new(text::Text::new(space)),
        Space::Info => Box::new(text::Text::new(space)),
        Space::Outliner => Box::new(outliner::Outliner::new(space)),
        Space::Properties => Box::new(properties::Properties::new(space)),
        Space::FileBrowser => Box::new(files::Files::new(space)),
        Space::AssetBrowser => Box::new(files::Files::new(space)),
        Space::Spreadsheet => Box::new(spreadsheet::Spreadsheet::new(space)),
        Space::Preferences | Space::Project => Box::new(preferences::SectionEditor::new(space)),
    }
}

/// Studio's Add Point toggle over a mask canvas: while on, a click adds a point as Ctrl+click does.
pub(super) fn add_point_toggle(ui:&mut egui::Ui,canvas:egui::Rect,on:&mut bool) {
    let size=egui::vec2(crate::theme::UNIT*4.,crate::theme::UNIT);
    let at=egui::Rect::from_min_size(canvas.min+egui::Vec2::splat(6.),size);
    if ui.put(at,egui::Button::selectable(*on,"Add Point")).clicked() {*on=!*on;}
}
