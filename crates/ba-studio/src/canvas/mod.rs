use egui::{Color32, Painter, PointerButton, Pos2, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

pub(crate) mod node_inventory;
mod spatial;
pub(crate) use spatial::Spatial;
pub(crate) mod regions;

#[derive(Clone, Copy)]
pub(crate) struct View {
    pub center: Pos2,
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self { Self { center: Pos2::ZERO, zoom: 1.0 } }
}

impl View {
    pub fn show(&mut self, ui: &mut Ui, blocked: &[Rect], zoom_limits: [f32; 2],
                zoom_to_pointer: bool, scroll_zoom: impl FnOnce(&egui::InputState)->f32) -> Canvas {
        let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let unobstructed = |p| !blocked.iter().any(|r| r.contains(p));
        if response.dragged_by(PointerButton::Middle)
            && ui.input(|i| i.pointer.press_origin()).is_some_and(unobstructed)
        {
            let d = response.drag_delta();
            self.center -= vec2(d.x, -d.y) / self.zoom;
        }
        let rect = response.rect;
        if response.hovered() {
            let (pointer, factor) = ui.input(|i| (i.pointer.hover_pos(),scroll_zoom(i)*i.zoom_delta()));
            if let Some(pointer) = pointer.filter(|&p| unobstructed(p)) && factor != 1.0 {
                let scale = (self.zoom * factor).clamp(zoom_limits[0], zoom_limits[1]);
                let center=rect.center();
                self.zoom_at(center,if zoom_to_pointer {pointer}else{center},scale);
            }
        }
        Canvas { view: *self, response, painter }
    }

    pub fn zoom_at(&mut self, center: Pos2, anchor: Pos2, zoom: f32) {
        let offset = anchor - center;
        self.center += vec2(offset.x, -offset.y) * (self.zoom.recip() - zoom.recip());
        self.zoom = zoom;
    }

    pub fn fit(&mut self, window: Rect, bounds: Rect) {
        if bounds.is_finite() && window.width() > 0.0 && window.height() > 0.0 {
            self.center = bounds.center();
            self.zoom = (window.width() / bounds.width().max(f32::EPSILON))
                .min(window.height() / bounds.height().max(f32::EPSILON)) * 0.9;
        }
    }
}

pub(crate) struct Canvas {
    pub view: View,
    pub response: Response,
    pub painter: Painter,
}

impl Canvas {
    pub fn screen(&self, p: Pos2) -> Pos2 {
        let d = p - self.view.center;
        self.response.rect.center() + vec2(d.x, -d.y) * self.view.zoom
    }

    pub fn world(&self, p: Pos2) -> Pos2 {
        let d = (p - self.response.rect.center()) / self.view.zoom;
        self.view.center + vec2(d.x, -d.y)
    }

    pub fn rect(&self, r: Rect) -> Rect { Rect::from_two_pos(self.screen(r.min), self.screen(r.max)) }

    pub fn visible(&self) -> Rect {
        let clip = self.painter.clip_rect().intersect(self.response.rect);
        Rect::from_two_pos(self.world(clip.min), self.world(clip.max))
    }

    pub fn background(&self, color: Color32) { self.painter.rect_filled(self.response.rect, 0.0, color); }

    pub fn dots(&self, base: f32, subdivisions: u8, color: Color32, pixels_per_point: f32) {
        if subdivisions == 0 { return; }
        let visible = self.visible();
        let zoom = self.view.zoom;
        let view_level = (base / zoom).log(5.0);
        let largest = view_level as i32;
        let mut dots = egui::Mesh::default();
        for offset in 0..=subdivisions {
            let level = largest - i32::from(offset);
            if level < 0 { break; }
            let scale = 5.0_f32.powi(level);
            let precise = 2.0 * scale * zoom;
            let diameter = precise.clamp(2.0, 3.0).ceil();
            let alpha = (precise / diameter).powi(2);
            if alpha < 0.01 { break; }
            let fade = if offset == subdivisions { 1.0 - view_level.fract() } else { 1.0 };
            let ink = color.gamma_multiply((1.01 * alpha - 0.01).clamp(0.0, 1.0) * fade);
            let spacing = base * scale;
            let start = vec2((visible.min.x / spacing).ceil(), (visible.min.y / spacing).ceil());
            let end = vec2((visible.max.x / spacing).floor(), (visible.max.y / spacing).floor());
            let rows = (end.y - start.y + 1.0).max(0.0) as usize;
            let cols = (end.x - start.x + 1.0).max(0.0) as usize;
            let pixel = pixels_per_point.recip();
            let shift = (diameter * 0.5 - 1.0) * pixel;
            for y in 0..rows {
                for x in 0..cols {
                    let p = self.screen(((start + vec2(x as f32, y as f32)) * spacing).to_pos2())
                        + vec2(shift, -shift) * zoom;
                    dots.add_colored_rect(Rect::from_center_size(p, vec2(pixel, pixel)), ink);
                }
            }
        }
        if !dots.is_empty() { self.painter.add(egui::Shape::mesh(dots)); }
    }

    pub fn curve(&self, a: Pos2, b: Pos2, stroke: Stroke) {
        self.painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
            bezier(self.screen(a), self.screen(b)), false, Color32::TRANSPARENT, stroke,
        ));
    }
}

pub(crate) fn bezier(a: Pos2, b: Pos2) -> [Pos2; 4] {
    let d = (a.x - b.x).abs().min((a.y - b.y).abs() * 3.25) * 0.5;
    [a, a + vec2(d, 0.0), b - vec2(d, 0.0), b]
}

pub(crate) fn point(v: &serde_json::Value) -> Option<Pos2> {
    let x = v.get(0)?.as_f64()? as f32;
    let y = v.get(1)?.as_f64()? as f32;
    (x.is_finite() && y.is_finite()).then_some(pos2(x, y))
}

// Only operations needing an override that `Client::op` cannot carry use a script wrapper.
pub(crate) const AREA: &str = r#"
const a=C.window?.screen?.areas?.[params.area];
if(!a) throw Error('Editor area is not available');
const s=a.spaces[0];
const r=a.regions.values().find(r=>r.type==='WINDOW');
function op(id,args={},extra={}) {
    const [ns,name]=id.split('.');
    return C.temp_override({area:a,region:r,space_data:s,...extra},()=>bpy.ops[ns][name](args));
}
function read(f) { try {return f()} catch(_) {return null} }
function vec(v) {return v?.toArray?.() ?? v}
"#;

pub(crate) fn script(body: &str) -> String {
    let mut code = String::with_capacity(AREA.len() + body.len());
    code.push_str(AREA);
    code.push_str(body);
    code
}

pub(crate) const VIEW_POINT: &str = r#"
function view(p){
    if(!r?.view2d)throw Error('Editor has no View2D region');
    return vec(r.view2d.view_to_region(p[0],p[1],false));
}
"#;

pub(crate) fn xy(p: Pos2) -> [f32; 2] { [p.x, p.y] }

