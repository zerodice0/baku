use crate::{SculptPositionChange, SculptSurface};

impl SculptSurface {
    pub fn transform_positions(&mut self, mut map: impl FnMut([f32; 3], f32) -> [f32; 3]) -> Vec<SculptPositionChange> {
        let rows: Vec<_> = self.points().iter().enumerate().filter_map(|(i, &before)| {
            if self.hidden[i] != 0 { return None; }
            let weight = 1. - self.masks().get(i).copied().unwrap_or(0.).clamp(0., 1.);
            if weight == 0. { return None; }
            let after = map(before, weight);
            (after != before).then_some((i, after))
        }).collect();
        if rows.is_empty() { return Vec::new(); }
        self.apply_dab(&rows, true);
        let before = std::mem::take(&mut self.original);
        self.refit(false);
        rows.into_iter().map(|(vertex, after)| SculptPositionChange { vertex, before: before[&vertex], after }).collect()
    }
}
