use super::*;
use glam::DVec2;
use std::time::Instant;

pub(super) struct ViewPan {
    region: Handle,
    base: [f64; 4],
    pixels: DVec2,
    scale: DVec2,
    offset: DVec2,
    start: [Option<Instant>; 2],
    last: Instant,
    enabled: bool,
    lock: i64,
    node: bool,
    unit: f64,
}

impl ViewPan {
    pub(super) fn read(e: &NativeEngine, t: &Targets, area: i64, space: Handle, kwargs: &Kw) -> Rna<Option<Self>> {
        if !matches!(area, 8 | 16) || !flag(kwargs, "view2d_edge_pan")? { return Ok(None); }
        let Some(region) = t.region.or(e.screen_space_window_region(space)?) else { return Ok(None); };
        let raw = e.value(region)?;
        if area == 8 && raw.int("regiontype") == 7 { return Ok(None); }
        let base = ["xmin", "xmax", "ymin", "ymax"].map(|p| f64::from(raw.float(&format!("v2d.cur.{p}"))));
        let pixels = DVec2::new(raw.int("winrct.xmax") as f64 - raw.int("winrct.xmin") as f64 + 1., raw.int("winrct.ymax") as f64 - raw.int("winrct.ymin") as f64 + 1.);
        let scale = DVec2::new(base[1] - base[0], base[3] - base[2]) / pixels;
        if pixels.min_element() <= 1. || scale.min_element() <= 0. || !scale.is_finite() { return Ok(None); }
        let unit = e.with_user_preferences(|u| Ok(u.int(u.root(), "widget_unit")))?.filter(|&n| n > 0).unwrap_or(20) as f64;
        Ok(Some(Self {
            region, base, pixels, scale, offset: DVec2::ZERO, start: [None; 2], last: Instant::now(),
            enabled: false, lock: raw.int("v2d.keepofs"), node: area == 16, unit,
        }))
    }

    pub(super) fn sample(&mut self, cursor: DVec3) -> DVec3 {
        let pixels = (cursor.truncate() - DVec2::new(self.base[0], self.base[2])) / self.scale;
        let pad = self.unit * if self.node { 2. } else { 3.5 };
        let inner = DVec2::splat(pad);
        if pixels.cmpge(inner).all() && pixels.cmple(self.pixels - inner).all() { self.enabled = true; }
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        if self.enabled {
            let zoom = if self.node { 0.5 + 0.5 / self.scale.x } else { 1. };
            for i in 0..2 {
                let p = if pixels[i] < pad { pixels[i] - pad }
                    else if pixels[i] > self.pixels[i] - pad { pixels[i] - self.pixels[i] + pad }
                    else { 0. };
                if p == 0. || self.lock & (2 << i) != 0 { self.start[i] = None; continue; }
                let since = *self.start[i].get_or_insert(now);
                let t = (now.duration_since(since).as_secs_f64() * 2.).min(1.);
                let ramp = t.powi(3) * (10. + t * (6. * t - 15.));
                let delta = (p / self.unit).clamp(-1., 1.) * 26. * self.unit * zoom * ramp * self.scale[i] * dt;
                let offset = self.offset[i] + delta;
                self.offset[i] = if !self.node && i == 1 {
                    let (min, max) = (1. - self.base[2], 129. - self.base[3]);
                    if min <= max { offset.clamp(min, max) } else { self.offset[i] }
                } else { offset };
            }
        }
        cursor + self.offset.extend(0.)
    }

    pub(super) fn bounds(&self) -> Option<[f32; 4]> {
        (self.offset != DVec2::ZERO).then(|| [self.base[0] + self.offset.x, self.base[1] + self.offset.x,
            self.base[2] + self.offset.y, self.base[3] + self.offset.y].map(|n| n as f32))
    }

    pub(super) fn write(self, e: &mut NativeEngine) -> Rna<()> {
        if let Some(rect) = self.bounds() { e.transform_view2d_set(self.region, rect)?; }
        Ok(())
    }
}
