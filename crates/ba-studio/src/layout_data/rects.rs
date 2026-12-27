#[derive(Clone, Copy)]
pub(crate) struct Metrics {
    pub scale: f32,
    pub line: i32,
    pub unit: i32,
    pub header: i32,
}

impl Metrics {
    pub fn new(scale: f32, line_adjustment: i32) -> Self {
        let dpi = (72.0 * scale) as i32;
        let line = ((dpi / 64).max(1) + line_adjustment).max(1);
        let unit = (18.0 * scale).round() as i32 + 2 * line;
        Self { scale, line, unit, header: unit + (6.0 * scale) as i32 }
    }

    pub fn points(self, pixels: i32) -> f32 { pixels as f32 / self.scale }
    pub fn size(self, points: f32) -> i32 { (points * self.scale).round() as i32 }
    pub fn spacing(self, unscaled: f32) -> i32 { (unscaled * self.scale) as i32 }

    pub fn global_heights(self) -> [i32; 2] {
        let stored_top = (self.header as f32 / self.scale).ceil();
        let stored_status = (0.85 * stored_top) as i32;
        [self.size(stored_top), self.size(stored_status as f32)]
    }

    pub fn header_contents(self, height: i32) -> (i32, i32) {
        let button = self.unit.min((height as f32 - 2.0 * self.scale) as i32).max(0);
        let y = height - button - (height - button) / 2;
        (y, button)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Alignment { Expand, Left, Right, Center }

pub(super) struct RowItem {
    pub preferred: i32,
    pub fixed: bool,
    pub fixed_layout: bool,
    pub width: i32,
    pinned: bool,
}

impl RowItem {
    pub fn new(preferred: i32, fixed: bool, fixed_layout: bool) -> Self {
        Self { preferred, fixed, fixed_layout, width: 0, pinned: false }
    }

    fn min_width(&self, unit: i32) -> i32 {
        if self.fixed_layout { self.preferred } else { self.preferred.min(2 * unit) }
    }
}

fn fit(item: i32, x: i32, total: i32, available: i32, last: bool, expand: bool, extra: &mut f32) -> i32 {
    if total == 0 || available == 0 || (total <= available && !expand) { return item; }
    if last { return available - x; }
    let width = *extra + (i64::from(item) * i64::from(available)) as f32 / total as f32;
    let pixels = width as i32;
    *extra = width - pixels as f32;
    pixels
}

/// Resolve a row in physical pixels. Fixed and free items share the fractional carry.
pub(super) fn row(items: &mut [RowItem], room: i32, unit: i32, alignment: Alignment) -> i32 {
    let len = items.len();
    for item in &mut *items { item.pinned = false; }
    let mut total = items.iter().map(|item| item.preferred).sum::<i32>();
    let mut fixed = 0;
    let expand = alignment == Alignment::Expand;
    if room != 0 {
        loop {
            let mut carry = 0.0;
            let mut x = 0;
            let mut moved = 0;
            let available = room - fixed;
            let mut clamped = false;
            for (i, item) in items.iter_mut().enumerate() {
                if item.pinned { continue; }
                let width = if available > 0 { fit(item.preferred, x, total, available, i + 1 == len, expand, &mut carry) } else { 0 };
                x += width;
                let min = item.min_width(unit);
                if width < item.preferred.min(2 * unit) || item.fixed {
                    item.pinned = true;
                    moved += item.preferred;
                    fixed += min;
                    clamped = true;
                }
            }
            total -= moved;
            if !clamped { break; }
        }
    }
    let mut carry = 0.0;
    let (mut x_fixed, mut x_free) = (0, 0);
    let mut last_free = None;
    for (i, item) in items.iter_mut().enumerate() {
        if item.pinned {
            item.width = fit(item.min_width(unit), x_fixed, fixed, room.min(fixed), i + 1 == len, expand, &mut carry);
            x_fixed += item.width;
        } else {
            item.width = fit(item.preferred, x_free, total, room - fixed, i + 1 == len, expand, &mut carry);
            x_free += item.width;
            last_free = Some(i);
        }
    }
    let left = room - x_fixed - x_free;
    if expand && left > 0 && let Some(index) = last_free && index + 1 != len {
        items[index].width += left;
    }
    let offset = (room - total - fixed).max(0);
    match alignment { Alignment::Right => offset, Alignment::Center => offset / 2, _ => 0 }
}

/// The first split column is truncated once, then each later column carries its remainder.
pub(super) fn split(room: i32, count: usize, factor: f32) -> impl ExactSizeIterator<Item = i32> {
    let ratio = if factor == 0.0 { 1.0 / count.max(1) as f32 } else { factor };
    let first = (room as f32 * ratio) as i32;
    let share = (room - first) as f32 / count.saturating_sub(1).max(1) as f32;
    let mut carry = 0.0;
    (0..count).map(move |i| {
        if i == 0 { return first.max(0); }
        let width = share + carry;
        let pixels = width as i32;
        carry = width - pixels as f32;
        pixels.max(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_rects(values: &[(i32, bool, bool)], width: i32, gap: i32, align: Alignment) -> Vec<(i32, i32)> {
        let mut items: Vec<_> = values.iter().map(|&(w, fixed, layout)| RowItem::new(w, fixed, layout)).collect();
        let mut x = row(&mut items, width - gap * (values.len() as i32 - 1), 20, align);
        items.into_iter().map(|item| {
            let out = (x, x + item.width);
            x = out.1 + gap;
            out
        }).collect()
    }

    #[test]
    fn studio_rects_follow_blender_row_and_split_resolution() {
        let flex = |w| (w, false, false);
        let fixed = |w| (w, true, false);
        use Alignment::*;
        assert_eq!(row_rects(&[flex(50), flex(50), flex(50)], 221, 8, Expand), [(0,68),(76,144),(152,221)]);
        assert_eq!(row_rects(&[flex(50), flex(50), flex(50)], 116, 8, Expand), [(0,33),(41,74),(82,116)]);
        assert_eq!(row_rects(&[flex(80), fixed(20)], 111, 8, Expand), [(0,83),(91,111)]);
        assert_eq!(row_rects(&[fixed(20), flex(80)], 111, 8, Expand), [(0,20),(28,111)]);
        assert_eq!(row_rects(&[flex(80), (60,true,true)], 161, 8, Expand), [(0,93),(101,161)]);
        assert_eq!(row_rects(&[flex(30), flex(28)], 200, 8, Right), [(134,164),(172,200)]);
        assert_eq!(row_rects(&[flex(30), flex(28)], 199, 8, Center), [(66,96),(104,132)]);
        assert_eq!(split(101, 4, 0.2).collect::<Vec<_>>(), [20,27,27,27]);
        assert_eq!(split(50, 5, 0.1).collect::<Vec<_>>(), [5,11,11,11,12]);
        assert_eq!(split(59, 2, 0.0).collect::<Vec<_>>(), [29,30]);
    }

    #[test]
    fn studio_metrics_round_before_placing_header_controls() {
        for (scale, line, unit, header, global) in [
            (1.0, 1, 20, 26, [26,22]), (1.25, 1, 25, 32, [33,28]), (2.0, 2, 40, 52, [52,44]),
        ] {
            let metrics = Metrics::new(scale, 0);
            assert_eq!((metrics.line, metrics.unit, metrics.header), (line, unit, header));
            assert_eq!(metrics.global_heights(), global);
            assert_eq!(metrics.header_contents(header), ((header-unit+1)/2, unit));
        }
        assert_eq!(Metrics::new(1.0, 1).unit, 22);
    }
}
