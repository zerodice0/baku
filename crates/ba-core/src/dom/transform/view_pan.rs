use super::super::{Handle, NativeEngine, Result, ShimError};

impl NativeEngine {
    pub fn transform_view2d_set(&mut self, region: Handle, bounds: [f32; 4]) -> Result<()> {
        if self.value(region)?.ty() != "ARegion" { return Err(ShimError::invalid("expected a transform region")); }
        if !bounds.into_iter().all(f32::is_finite) || bounds[0] >= bounds[1] || bounds[2] >= bounds[3] {
            return Err(ShimError::range("invalid transform view bounds"));
        }
        self.edit_layout_state(|edit| {
            for (field, value) in ["v2d.cur.xmin", "v2d.cur.xmax", "v2d.cur.ymin", "v2d.cur.ymax"].into_iter().zip(bounds) {
                edit.floats(region.key, field, &[value])?;
            }
            Ok(())
        })
    }
}

impl NativeEngine {
    /// The dope sheet's time slide marker, which has no RNA property.
    pub fn transform_time_slide_frame(&mut self, space: Handle, frame: f32) -> Result<()> {
        if self.value(space)?.ty() != "SpaceAction" { return Err(ShimError::invalid("expected a dope sheet space")); }
        self.edit_layout_state(|edit| edit.floats(space.key, "timeslide", &[frame]))
    }
}
