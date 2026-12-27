use egui::{Align, Layout, Rect, Ui, UiBuilder, pos2, vec2};

pub(super) fn metrics(ui: &Ui) -> super::rects::Metrics {
    super::rects::Metrics::new(ui.pixels_per_point(),
        ui.data(|data| data.get_temp::<i32>(egui::Id::new("studio.ui_line_width"))).unwrap_or_default())
}

pub(super) const ROW_SPACE: f32 = 8.0;
pub(super) const COLUMN_SPACE: f32 = 2.0;
pub(super) const BOX_SPACE: i8 = 5;
pub(super) const SPLIT_FACTOR: f32 = 0.4;

pub(super) fn header_spacer_step(viewport: f32, used: f32, end: f32, next_end: Option<f32>,
    index: usize, count: usize, shift: f32) -> f32
{
    const INSET: f32 = 8.0;
    let remaining = (viewport - used - shift).floor().max(0.0);
    let overlap = next_end.map_or(used - end, |next| ((next - end) * 0.5).floor());
    let segment_end = ((viewport + 2.0 * INSET) * (index + 1) as f32 / count as f32).floor();
    (segment_end - overlap - end - 2.0 * INSET - shift).floor().clamp(0.0, remaining)
}

#[derive(Clone, Copy)]
pub(super) struct Size {
    pub width: f32,
    pub height: f32,
    pub fixed: bool,
}

impl Size {
    pub fn new(width: f32, height: f32, fixed: bool) -> Self {
        Self { width, height, fixed }
    }
}

pub(super) fn grid_axes(count: usize, requested: i64, width: f32, average: f32, row_major: bool) -> (usize, usize) {
    let mut columns = if requested > 0 {
        (requested as usize).min(count)
    } else if average > 0.0 {
        ((width / average) as usize).clamp(1, count)
    } else { 1 };
    let mut rows = count.div_ceil(columns);
    let modulo = if requested < -1 { requested.unsigned_abs() as usize } else { 0 };
    let step = modulo.max(1);
    if row_major {
        if modulo > 0 && columns > modulo { columns -= columns % modulo; }
        rows = count.div_ceil(columns);
        while columns > step && count.div_ceil(columns - step) <= rows { columns -= step; }
    } else {
        if modulo > 0 { rows = rows.div_ceil(modulo).saturating_mul(modulo).min(count); }
        columns = count.div_ceil(rows);
        while rows > step && count.div_ceil(rows - step) <= columns { rows -= step; }
    }
    (columns, rows)
}

/// A width owned by the parent layout, not by the widgets within it. Egui's
/// allocate_ui lets a child enlarge its response; the Blender resolver doesn't.
pub(super) fn cell<T>(ui: &mut Ui, salt: impl egui::AsIdSalt, width: f32, layout: Layout,
    draw: impl FnOnce(&mut Ui) -> T) -> T
{
    let bounds = ui.available_rect_before_wrap();
    let width = width.min(bounds.width()).max(0.0);
    let limits = Rect::from_min_max(bounds.min, pos2(bounds.left() + width, bounds.bottom()));
    let mut child = ui.new_child(UiBuilder::new().id_salt(salt).max_rect(limits).layout(layout));
    child.set_clip_rect(ui.clip_rect().intersect(limits));
    child.set_width(width);
    let result = draw(&mut child);
    let used = Rect::from_min_size(limits.min, vec2(width, child.min_rect().height()));
    ui.advance_cursor_after_rect(used);
    result
}

pub(super) fn vertical() -> Layout {
    Layout::top_down(Align::Min).with_cross_justify(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_clamps_icon_and_leaves_pixel_remainder_for_the_last_field() {
        use super::super::rects::{Alignment, RowItem, row};
        let mut items = [RowItem::new(200, false, false), RowItem::new(20, true, false), RowItem::new(200, false, false)];
        for (room, widths) in [(151, [65,20,66]), (60, [24,12,24])] {
            row(&mut items, room, 20, Alignment::Expand);
            assert_eq!(std::array::from_fn(|j| items[j].width), widths);
        }
    }

    #[test]
    fn header_spacers_center_the_middle_group_and_anchor_the_end() {
        // 300 px region: a 60 px left group, a 100 px search, and a 40 px right group.
        let first = header_spacer_step(284.0, 212.0, 66.0, Some(172.0), 0, 2, 0.0);
        let last = header_spacer_step(284.0, 212.0, 172.0, None, 1, 2, first);
        assert_eq!(first, 15.0);
        assert_eq!(last, 57.0);
        assert_eq!(header_spacer_step(200.0, 212.0, 66.0, Some(172.0), 0, 2, 0.0), 0.0);
    }

    #[test]
    fn grid_negative_columns_round_the_flow_axis() {
        assert_eq!(grid_axes(13, -2, 540.0, 100.0, true), (4, 4));
        assert_eq!(grid_axes(13, -2, 540.0, 100.0, false), (4, 4));
        assert_eq!(grid_axes(7, 4, 540.0, 100.0, true), (4, 2));
    }
}
