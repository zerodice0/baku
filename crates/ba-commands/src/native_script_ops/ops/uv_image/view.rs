use super::*;
use glam::Vec2;

pub(super) fn editor(e: &NativeEngine, t: &Targets, _: &str) -> bool { space(e, t).is_some() }
pub(super) fn window(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editor(e, t, mode) && t.region.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("regiontype") == 0))
}
pub(super) fn cursor(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    super::uv_selection::poll(e, t, mode) || space(e, t).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") == 2))
}
pub(super) fn cursor_window(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    window(e, t, mode) && cursor(e, t, mode)
}
fn mask(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    let h = space(e,t)?;
    if e.value(h).ok()?.int("mode") != 2 { return None; }
    t.member("edit_mask").or(t.mask).or_else(|| e.ptr(h,"mask").ok().flatten())
}
pub(super) fn selected_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    window(e, t, mode) && (super::uv_selection::poll(e, t, mode) || mask(e,t).is_some())
}

pub(in super::super) fn image_size(e: &NativeEngine, t: &Targets) -> Vec2 {
    let Some(img) = space(e, t).and_then(|h| e.ptr(h, "image").ok().flatten()) else { return Vec2::splat(256.); };
    let Ok(v) = e.value(img) else { return Vec2::splat(256.); };
    if let Some(px) = e.apidata_cached_pixels(img, 0, None) { return Vec2::new(px.width as f32, px.height as f32); }
    if v.int("type")==1 && let Some(p)=e.image_editor_render_passes(img).and_then(|p|p.first()) {
        return Vec2::new(p.display_size[0] as f32,p.display_size[1] as f32);
    }
    if let Some(tile) = v.follow("tiles.first") {
        let size = Vec2::new(tile.int("gen_x") as f32, tile.int("gen_y") as f32);
        if tile.int("gen_flag") & 2 != 0 && size.cmpgt(Vec2::ZERO).all() { return size; }
    }
    if v.int("source") == 4 || v.int("source") == 1 {
        let size = Vec2::new(v.int("gen_x") as f32, v.int("gen_y") as f32);
        if size.cmpgt(Vec2::ZERO).all() && (v.int("source") == 4 || v.ptr("packedfiles.first") == 0) { return size; }
    }
    if let Ok(Some(px)) = e.apidata_inline_image(img) {
        return Vec2::new(px.width as f32, px.height as f32);
    }
    if v.int("type") == 4 && let Ok(scene) = t.scene(e).and_then(|s| e.value(s)) {
        let size = Vec2::new(scene.int("r.xsch") as f32, scene.int("r.ysch") as f32) * (scene.int("r.size") as f32 / 100.);
        if size.cmpgt(Vec2::ZERO).all() { return size.floor(); }
    }
    Vec2::splat(256.)
}

pub(super) fn aspect(e: &NativeEngine, t: &Targets) -> Vec2 {
    let v = space(e, t).and_then(|h| e.ptr(h, "image").ok().flatten()).and_then(|h| e.value(h).ok());
    let y = v.map(|v| v.float("aspy") / v.float("aspx")).filter(|y| y.is_finite() && *y > 0.).unwrap_or(1.);
    Vec2::new(1., y)
}

fn region_size(e: &NativeEngine, t: &Targets) -> Rna<Vec2> {
    let r = e.value(t.region.ok_or_else(|| ShimError::missing("no window region"))?)?;
    let x = (r.int("winrct.xmax") - r.int("winrct.xmin")).max(0);
    let y = (r.int("winrct.ymax") - r.int("winrct.ymin")).max(0);
    Ok(Vec2::new(x as f32, y as f32))
}

struct View { handle: Handle, region: Option<Handle>, zoom: f32, offset: Vec2, dimensions: Vec2, size: Vec2, window: Vec2 }
impl View {
    fn read(e: &NativeEngine, t: &Targets) -> Rna<Self> {
        let handle = space(e, t).ok_or_else(|| ShimError::missing("no image editor"))?;
        let v = e.value(handle)?;
        let size = image_size(e, t);
        let zoom = v.float("zoom");
        Ok(Self { handle, region: t.region, zoom: if zoom > 0. { zoom } else { 1. }, offset: Vec2::new(v.float("xof"), v.float("yof")), dimensions: size * aspect(e, t), size, window: region_size(e, t).unwrap_or(Vec2::ZERO) })
    }
    fn change_zoom(&mut self, next: f32, at: Option<Vec2>) {
        let screen = self.window.max_element();
        if next <= 0. || !next.is_finite()
            || (self.size.max_element() * next < screen * 0.01 && next < self.zoom)
            || (screen > 0. && screen * 10. <= next && next > self.zoom) { return; }
        if let Some(p) = at { self.offset += ((p - Vec2::splat(0.5)) * self.dimensions - self.offset) * ((next - self.zoom) / next); }
        self.zoom = next;
    }
    fn center(&mut self, p: Vec2) { self.offset = (p - Vec2::splat(0.5)) * self.dimensions; }
    fn frame(&mut self, center: Vec2, span: Vec2) {
        self.offset = ((center - Vec2::splat(0.5)) * self.dimensions.trunc()).round();
        let zoom = self.window / (span * self.dimensions.trunc());
        let size = if zoom.x < zoom.y { zoom.x } else { zoom.y };
        self.change_zoom(if size > 100. { 100. } else { size }, None);
    }
    fn store(self, e: &mut NativeEngine, cursor: Option<[f32; 2]>) -> Rna<&'static str> {
        e.image_editor_set_view(self.handle, self.region, self.zoom, self.offset.to_array(), self.dimensions.to_array(), cursor)?;
        Ok("FINISHED")
    }
}

pub(super) fn pan(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut v = View::read(e, t)?;
    v.offset += Vec2::from_array(vector(k, "offset", [0.; 2])?);
    v.store(e, None)
}

pub(super) fn zoom<const TYPE: u8>(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut v = View::read(e, t)?;
    match TYPE {
        0 => { operator_bool(k, "use_cursor_init", true)?; v.change_zoom(v.zoom * number(k, "factor", 0.)?, None); }
        1 | 2 => {
            let location = Vec2::from_array(vector(k, "location", [0.; 2])?);
            let factor = 2f32.powf(if TYPE == 1 { 1. / 3. } else { -1. / 3. });
            v.change_zoom(v.zoom * factor, Some(location));
        }
        _ => {
            v.change_zoom(number(k, "ratio", 0.)?, None);
            v.offset = v.offset.trunc();
        }
    }
    v.store(e, None)
}

pub(super) fn ndof(e: &mut NativeEngine, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let Some(event) = t.member_value("event").and_then(Value::as_object) else { return Ok("CANCELLED"); };
    if !event.contains_key("translation") || !event.contains_key("time_delta") { return Ok("CANCELLED"); }
    let [x, y, z] = vector(event, "translation", [0.; 3])?;
    let dt = number(event, "time_delta", 0.)?;
    let mut v = View::read(e, t)?;
    let pan = (600. * dt / v.zoom) * Vec2::new(x, y);
    v.change_zoom(v.zoom * (1. - dt * z).max(0.), None);
    v.offset += pan;
    v.store(e, None)
}

pub(super) fn frame_all<const CURSOR: bool>(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut v = View::read(e, t)?;
    let shape = if let Some(image) = e.ptr(v.handle, "image")? {
        let image = e.value(image)?;
        if image.int("source") == 6 {
            image.list("tiles").fold(Vec2::ONE, |size, tile| {
                let i = (tile.int("tile_number") - 1001).max(0);
                size.max(Vec2::new((i % 10 + 1) as f32, (i / 10 + 1) as f32))
            })
        } else { Vec2::ONE }
    } else {
        let raw = e.value(v.handle)?;
        let dim = |i| raw.field("tile_grid_shape").and_then(|v| v.at(i)).map_or(1., |v| v.int("") as f32);
        Vec2::new(dim(0), dim(1)).max(Vec2::ONE)
    };
    let image = v.dimensions * shape;
    let region = v.window + Vec2::ONE;
    let fit = operator_bool(k, "fit_view", false)?;
    let ratio = (region / (image + if fit { Vec2::splat(10.) } else { Vec2::ZERO })).min_element();
    let zoom = if fit { ratio } else if ratio < 1. { 2f32.powf(ratio.log2().floor()) } else { 1. };
    v.change_zoom(zoom, None);
    v.offset = 0.5 * (shape - Vec2::ONE) * v.dimensions;
    v.store(e, CURSOR.then_some([0.5; 2]))
}

pub(super) fn center_cursor(e: &mut NativeEngine, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut v = View::read(e, t)?;
    v.center(Vec2::from_array(e.value(v.handle)?.floats("cursor")));
    v.store(e, None)
}

pub(super) fn frame_selected(e: &mut NativeEngine, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut v = View::read(e, t)?;
    let bounds = if let Some(mask) = mask(e,t) {
        let mut min = Vec2::splat(f32::INFINITY);
        let mut max = Vec2::splat(f32::NEG_INFINITY);
        let mut add = |p: Vec2| { min = min.min(p); max = max.max(p); };
        for layer in e.value(mask)?.list("masklayers") {
            if layer.int("visibility_flag") & 3 != 0 { continue; }
            for spline in layer.list("splines") {
                let mut deform = spline.array("points_deform");
                for point in spline.array("points").take(spline.int("tot_point").max(0) as usize) {
                    let evaluated = deform.next().unwrap_or(point);
                    let selected = |key| point.int(key) & 1 != 0;
                    let [ax,ay,_,bx,by,_,cx,cy,_] = evaluated.floats::<9>("bezt.vec");
                    let (a,b,c) = (Vec2::new(ax,ay),Vec2::new(bx,by),Vec2::new(cx,cy));
                    let (left,right) = (point.int("bezt.h1"),point.int("bezt.h2"));
                    if selected("bezt.f2") { add(b); }
                    else if left == 3 && right == 3 {
                        if selected("bezt.f1") || selected("bezt.f3") { add(b - (a - b).perp()); }
                    } else {
                        if left != 2 && selected("bezt.f1") { add(a); }
                        if right != 2 && selected("bezt.f3") { add(c); }
                    }
                }
            }
        }
        let convert = |p: Vec2| (p - Vec2::splat(0.5)) * v.dimensions.max_element() / v.dimensions + Vec2::splat(0.5);
        min.is_finite().then(|| (convert(min), convert(max)))
    } else { super::uv_selection::bounds(e, t)? };
    let Some((min, max)) = bounds else { return Ok("CANCELLED"); };
    v.frame((min + max) * 0.5, (max - min) * 1.4);
    v.store(e, None)
}

pub(super) fn zoom_border(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let [xmin, xmax, ymin, ymax] = super::region_border(e, k, t)?;
    let mut v = View::read(e, t)?;
    let old = v.zoom;
    let lo = Vec2::new(xmin, ymin);
    let hi = Vec2::new(xmax, ymax);
    // A region that was never laid out has no view to zoom. Blender computes
    // NaN offsets here; keep the saved view instead of storing them.
    if !lo.is_finite() || !hi.is_finite() { return Ok("FINISHED"); }
    v.frame((lo + hi) * 0.5, hi - lo);
    if operator_bool(k, "zoom_out", false)? { v.zoom = old * (old / v.zoom); }
    v.store(e, None)
}

pub(super) fn render_border<const CLEAR: bool>(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    if CLEAR {
        e.image_editor_set_border(scene, None, true)?;
        return Ok("FINISHED");
    }
    let mut border = super::region_border(e, k, t)?;
    let r = e.value(scene)?;
    if r.int("r.mode") & ((1 << 9) | (1 << 11)) == ((1 << 9) | (1 << 11)) {
        for (pair, fields) in border.chunks_exact_mut(2).zip([["r.border.xmin", "r.border.xmax"], ["r.border.ymin", "r.border.ymax"]]) {
            let [lo, hi] = fields.map(|f| r.float(f));
            for x in pair { *x = lo + *x * (hi - lo); }
        }
    }
    border = border.map(|n| n.clamp(0., 1.));
    let [a, b, c, d] = border;
    if border == [0., 1., 0., 1.] || a == b || c == d {
        e.image_editor_set_border(scene, None, false)?;
    } else {
        let percentage = r.int("r.size") as f32 / 100.;
        let x = (r.int("r.xsch") as f32 * percentage).floor().max(1.);
        let y = (r.int("r.ysch") as f32 * percentage).floor().max(1.);
        e.image_editor_set_border(scene, Some([(a*x).floor()/x, (b*x).ceil()/x, (c*y).floor()/y, (d*y).ceil()/y]), false)?;
    }
    Ok("FINISHED")
}
