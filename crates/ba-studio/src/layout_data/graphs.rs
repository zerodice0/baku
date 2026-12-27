//! The drawn templates: colour ramp, curve mapping and profile, palette and previews.
//! Their data comes as props on the template node; a drag writes once, on release.

use super::field::Field;
use super::{Renderer, Style};
use crate::theme;
use ba_protocol::ui::{Node, Value};
use egui::{Color32, ColorImage, Pos2, Rect, Sense, Stroke, TextureHandle, TextureOptions, Ui, pos2, vec2};
use serde_json::{Value as Json, json};

fn number(value: &Value, index: usize) -> f32 {
    value.list().get(index).and_then(Value::as_f64).unwrap_or(0.0) as f32
}

fn color(value: &Value, from: usize) -> Color32 {
    let channel = |index: usize, or: f64| value.list().get(from + index).and_then(Value::as_f64).unwrap_or(or);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(
        byte(egui::ecolor::gamma_from_linear(channel(0, 0.0) as f32)),
        byte(egui::ecolor::gamma_from_linear(channel(1, 0.0) as f32)),
        byte(egui::ecolor::gamma_from_linear(channel(2, 0.0) as f32)),
        byte(channel(3, 1.0) as f32),
    )
}

/// The expression for the data a template draws, `owner.property`.
fn target(node: &Node) -> Option<String> {
    let owner = node.str("owner");
    (!owner.is_empty() && !owner.starts_with('@')).then(|| format!("{owner}.{}", node.str("id")))
}

impl Renderer<'_, '_> {
    pub(super) fn ramp(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let Some(path) = target(node) else { return };
        if node.get("elements").is_none() {
            return crate::fields::ramp(ui, self.cx, &path);
        }
        let elements = node.get("elements").map(Value::list).unwrap_or_default();
        let id = egui::Id::new(("studio.ramp", self.cx.area, path.as_str()));
        let (mut active, mut dragged) = ui.data(|data| data.get_temp::<(usize, Option<f32>)>(id))
            .unwrap_or((node.num("active").unwrap_or(0.0).max(0.0) as usize, None));
        active = active.min(elements.len().saturating_sub(1));
        if node.children.is_empty() {
            ui.horizontal(|ui| {
                if ui.button("➕").on_hover_text("Add a stop after the active one").clicked() && !elements.is_empty() {
                    let here = number(&elements[active], 0);
                    let next = elements.get(active + 1).map_or(1.0, |e| number(e, 0));
                    self.cx.client.perform("Add Color Stop", "eval(params.ramp).elements.new(params.at)",
                        json!({"ramp": path, "at": (here + next) * 0.5}));
                }
                if ui.add_enabled(elements.len() > 1, egui::Button::new("−")).on_hover_text("Delete the active stop").clicked() {
                    self.cx.client.perform("Delete Color Stop",
                        "const r=eval(params.ramp);r.elements.remove(r.elements[params.index])",
                        json!({"ramp": path, "index": active}));
                }
                for property in ["color_mode", "interpolation"] {
                    crate::fields::property(ui, self.cx, &path, property,
                        crate::fields::Options { label: Some(""), ..Default::default() });
                }
            });
        } else {
            self.children(ui, node, style);
        }
        if elements.is_empty() {
            return;
        }
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), theme::UNIT * 1.6), Sense::click_and_drag());
        let bar = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 8.0));
        let position = |index: usize| dragged.filter(|_| index == active).unwrap_or_else(|| number(&elements[index], 0));
        let at = |position: f32| bar.left() + bar.width() * position.clamp(0.0, 1.0);
        let mut mesh = egui::Mesh::default();
        let stops = std::iter::once((0.0, color(&elements[0], 1)))
            .chain((0..elements.len()).map(|i| (position(i), color(&elements[i], 1))))
            .chain(std::iter::once((1.0, color(&elements[elements.len() - 1], 1))));
        for (i, (place, ink)) in stops.enumerate() {
            let x = at(place);
            mesh.colored_vertex(pos2(x, bar.top()), ink);
            mesh.colored_vertex(pos2(x, bar.bottom()), ink);
            if i > 0 {
                let base = (i as u32 - 1) * 2;
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base + 2, base + 1, base + 3);
            }
        }
        ui.painter().add(egui::Shape::mesh(mesh));
        for index in 0..elements.len() {
            let x = at(position(index));
            let ink = if index == active { ui.visuals().selection.stroke.color } else { ui.visuals().weak_text_color() };
            ui.painter().add(egui::Shape::convex_polygon(
                vec![pos2(x, bar.bottom()), pos2(x + 4.0, rect.bottom()), pos2(x - 4.0, rect.bottom())],
                ink, Stroke::NONE));
        }
        let pointed = response.interact_pointer_pos().map(|p| ((p.x - bar.left()) / bar.width()).clamp(0.0, 1.0));
        if (response.drag_started() || response.clicked())
            && let Some(at) = pointed
            && let Some((index, _)) = (0..elements.len())
                .map(|i| (i, (number(&elements[i], 0) - at).abs()))
                .min_by(|a, b| a.1.total_cmp(&b.1))
        {
            active = index;
            ui.ctx().request_repaint();
        }
        if response.dragged() {
            dragged = pointed;
        }
        if response.drag_stopped()
            && let Some(value) = dragged.take()
        {
            self.cx.client.perform("Move Color Stop", "eval(params.ramp).elements[params.index].position=params.value",
                json!({"ramp": path, "index": active, "value": value}));
        }
        ui.data_mut(|data| data.insert_temp(id, (active, dragged)));
        let element = format!("{path}.elements[{active}]");
        if node.children.is_empty() {
            for property in ["position", "color"] {
                crate::fields::property(ui, self.cx, &element, property, crate::fields::Options::default());
            }
        }
    }

    /// Curve Mapping (`curves` with a clip box) and Curve Profile (one path).
    pub(super) fn curves(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let Some(path) = target(node) else { return };
        let profile = node.kind == "template_curveprofile";
        self.children(ui, node, style);
        let curves = node.get("curves").map(Value::list).unwrap_or_default();
        if curves.is_empty() {
            if !profile && node.children.is_empty() {
                crate::fields::curve(ui, self.cx, &path);
            }
            return;
        }
        let id = egui::Id::new(("studio.curves", self.cx.area, path.as_str()));
        let initial = node.num("active_curve").unwrap_or(0.0).max(0.0) as usize;
        let (mut channel, mut selected, mut dragged) = ui.data(|data| data.get_temp::<(usize, usize, Option<Pos2>)>(id))
            .unwrap_or((initial, 0, None));
        channel = channel.min(curves.len() - 1);
        if curves.len() > 1 {
            let names: &[&str] = if curves.len() == 3 { &["H", "S", "V"] } else { &["C", "R", "G", "B", "L"] };
            ui.horizontal(|ui| {
                for index in 0..curves.len() {
                    if ui.selectable_label(index == channel, names.get(index).copied().unwrap_or("•")).clicked() {
                        channel = index;
                        selected = 0;
                    }
                }
            });
        }
        let points = curves[channel].list();
        selected = selected.min(points.len().saturating_sub(1));
        let clip = node.get("clip").map_or([0.0, 0.0, 1.0, 1.0], |clip| std::array::from_fn(|i| number(clip, i)));
        let [left, bottom, right, top] = clip;
        let (width, height) = ((right - left).max(1e-6), (top - bottom).max(1e-6));
        let side = ui.available_width().min(theme::UNIT * 14.0);
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), side), Sense::click_and_drag());
        let screen = |p: Pos2| pos2(rect.left() + rect.width() * (p.x - left) / width,
            rect.bottom() - rect.height() * (p.y - bottom) / height);
        let value = |p: Pos2| pos2((left + width * (p.x - rect.left()) / rect.width()).clamp(left, right),
            (bottom + height * (rect.bottom() - p.y) / rect.height()).clamp(bottom, top));
        // The record's point, or where the held one is being dragged.
        let point = |index: usize, held: Option<(usize, Pos2)>| held.filter(|held| held.0 == index)
            .map_or_else(|| pos2(number(&points[index], 0), number(&points[index], 1)), |held| held.1);
        let held = dragged.map(|at| (selected, at));
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, ui.visuals().extreme_bg_color);
        let grid = Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color);
        for step in 1..4 {
            let fraction = step as f32 / 4.0;
            painter.vline(rect.left() + rect.width() * fraction, rect.y_range(), grid);
            painter.hline(rect.x_range(), rect.top() + rect.height() * fraction, grid);
        }
        let ink = ui.visuals().widgets.active.fg_stroke;
        let vector = |index: usize| points[index].list().get(2).is_some_and(|handle| {
            handle.as_str().is_some_and(|h| h.starts_with("VECTOR")) || handle.as_i64() == Some(1)
        });
        for index in 0..points.len().saturating_sub(1) {
            let (from, to) = (point(index, held), point(index + 1, held));
            if vector(index) && vector(index + 1) {
                painter.line_segment([screen(from), screen(to)], ink);
                continue;
            }
            // Automatic handles: the tangent through each neighbour pair.
            let before = point(index.saturating_sub(1), held);
            let after = point((index + 2).min(points.len() - 1), held);
            let first = from + (to - before) / 6.0;
            let second = to - (after - from) / 6.0;
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                [screen(from), screen(first), screen(second), screen(to)], false, Color32::TRANSPARENT, ink));
        }
        for index in 0..points.len() {
            let fill = if index == selected { ui.visuals().selection.stroke.color } else { ui.visuals().text_color() };
            painter.circle_filled(screen(point(index, held)), 3.5, fill);
        }
        let pointed = response.interact_pointer_pos();
        let nearest = pointed.and_then(|at| (0..points.len())
            .map(|i| (i, screen(point(i, held)).distance(at)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|&(_, distance)| distance <= 10.0)
            .map(|(i, _)| i));
        let holder = if profile { "const c=eval(params.path),p=c.points" } else {
            "const c=eval(params.path),p=c.curves[params.channel].points"
        };
        let edit = |client: &mut crate::client::Client, label: &str, body: &str, extra: Json| {
            let mut params = extra;
            params["path"] = path.as_str().into();
            params["channel"] = channel.into();
            client.perform(label, &format!("{holder};{body};c.update()"), params);
        };
        if response.drag_started() {
            if let Some(index) = nearest {
                selected = index;
                dragged = Some(point(index, None));
            }
        } else if response.dragged() && dragged.is_some() {
            dragged = pointed.map(value);
        }
        if response.drag_stopped()
            && let Some(to) = dragged.take()
        {
            edit(self.cx.client, "Move Point", "p[params.index].location=[params.x,params.y]",
                json!({"index": selected, "x": to.x, "y": to.y}));
        }
        if response.clicked() {
            match (nearest, pointed) {
                (Some(index), _) => selected = index,
                (None, Some(at)) => {
                    let at = value(at);
                    let add = if profile { "p.add(params.x,params.y)" } else { "p.new(params.x,params.y)" };
                    edit(self.cx.client, "Add Point", add, json!({"x": at.x, "y": at.y}));
                }
                _ => {}
            }
        }
        if !points.is_empty() {
            ui.horizontal(|ui| {
                for (label, handle) in [("Auto", "AUTO"), ("Auto Clamped", "AUTO_CLAMPED"), ("Vector", "VECTOR")] {
                    if ui.button(label).clicked() {
                        let body = if profile {
                            "p[params.index].handle_type_1=params.handle;p[params.index].handle_type_2=params.handle"
                        } else {
                            "p[params.index].handle_type=params.handle"
                        };
                        let handle = if profile && handle == "AUTO_CLAMPED" { "AUTO" } else { handle };
                        edit(self.cx.client, "Handle Type", body, json!({"index": selected, "handle": handle}));
                    }
                }
                if ui.add_enabled(points.len() > 2, egui::Button::new("✖")).on_hover_text("Delete the point").clicked() {
                    edit(self.cx.client, "Delete Point", "p.remove(p[params.index])", json!({"index": selected}));
                }
                let at = point(selected, dragged.map(|at| (selected, at)));
                ui.weak(format!("{:.3}, {:.3}", at.x, at.y));
            });
        }
        ui.data_mut(|data| data.insert_temp(id, (channel, selected, dragged)));
    }

    pub(super) fn palette(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let Some(path) = target(node) else { return };
        let colors = node.get("colors").map(Value::list).unwrap_or_default();
        let active = node.num("active").map(|a| a as i64);
        if node.children.is_empty() {
            ui.horizontal(|ui| {
                if ui.button("➕").on_hover_text("Add a colour").clicked() {
                    self.cx.client.perform("Add Palette Color", "eval(params.palette).colors.new()", json!({"palette": path}));
                }
                if ui.add_enabled(active.is_some_and(|a| a >= 0), egui::Button::new("−"))
                    .on_hover_text("Delete the active colour").clicked()
                {
                    self.cx.client.perform("Delete Palette Color",
                        "const p=eval(params.palette);p.colors.remove(p.colors.active)", json!({"palette": path}));
                }
            });
        } else {
            self.children(ui, node, style);
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(1.0, 1.0);
            for (index, value) in colors.iter().enumerate() {
                let (rect, response) = ui.allocate_exact_size(vec2(theme::UNIT, theme::UNIT), Sense::click());
                ui.painter().rect_filled(rect, 2.0, color(value, 0));
                if active == Some(index as i64) {
                    ui.painter().rect_stroke(rect, 2.0, ui.visuals().selection.stroke, egui::StrokeKind::Inside);
                }
                if response.clicked() {
                    self.cx.client.perform("Select Palette Color",
                        "const p=eval(params.palette);p.colors.active=p.colors[params.index]",
                        json!({"palette": path, "index": index}));
                }
            }
        });
    }

    /// `template_color_picker`: the picker itself, written when it is let go.
    pub(super) fn color_picker(&mut self, ui: &mut Ui, node: &Node) {
        let field = Field { owner: node.str("owner"), id: node.str("id"), node };
        let key = field.id_for(self.cx.area, None);
        let held = key.with("picker");
        let stored = field.current(ui, key, None);
        let gamma = node.str("subtype") == "COLOR_GAMMA";
        let edited = ui.data(|data| data.get_temp::<Color32>(held));
        let mut ink = edited.unwrap_or_else(|| {
            let channel = |index: usize, or: f64| stored.list().get(index).and_then(Value::as_f64).unwrap_or(or) as f32;
            let encode = |v: f32| if gamma { v } else { egui::ecolor::gamma_from_linear(v) };
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            Color32::from_rgba_unmultiplied(byte(encode(channel(0, 0.0))), byte(encode(channel(1, 0.0))),
                byte(encode(channel(2, 0.0))), byte(channel(3, 1.0)))
        });
        let changed = egui::color_picker::color_picker_color32(ui, &mut ink, egui::color_picker::Alpha::Opaque);
        if changed {
            ui.data_mut(|data| data.insert_temp(held, ink));
        }
        if (changed || edited.is_some()) && !ui.input(|i| i.pointer.primary_down()) {
            ui.data_mut(|data| data.remove::<Color32>(held));
            let [r, g, b, a] = ink.to_srgba_unmultiplied().map(|c| f32::from(c) / 255.0);
            let decode = |v: f32| if gamma { v } else { egui::ecolor::linear_from_gamma(v) };
            let mut values = vec![decode(r), decode(g), decode(b), a];
            values.truncate(stored.list().len());
            let value = Value::List(values.into_iter().map(|v| Value::Float(f64::from(v))).collect());
            let mut sink = self.locals.as_deref_mut();
            field.commit(ui, self.cx, &mut sink, None, value);
        }
    }

    /// The preview image of an ID, once the session has rendered one.
    pub(super) fn preview_texture(&mut self, ui: &Ui, expression: &str) -> Option<TextureHandle> {
        const PREVIEW: &str = r#"
const id=eval(params.id);
if(!id)return null;
const p=id.preview_ensure?id.preview_ensure():id.preview;
if(!p||!p.image_size[0])return null;
return [p.image_size[0],p.image_size[1],Array.from(p.image_pixels)];"#;
        let key = format!("record:preview:{expression}");
        let (serial, result) = self.cx.client.query_serial(&key, PREVIEW, json!({"id": expression}))?;
        let cache = egui::Id::new(("studio.preview", expression));
        if let Some((seen, texture)) = ui.data(|data| data.get_temp::<(u64, TextureHandle)>(cache))
            && seen == serial
        {
            return Some(texture);
        }
        let value = result.as_ref().ok()?;
        let size = [value[0].as_u64()? as usize, value[1].as_u64()? as usize];
        let pixels = value[2].as_array()?;
        if pixels.len() != size[0].checked_mul(size[1])? {
            return None;
        }
        // Rows are stored bottom up, one packed RGBA integer per pixel.
        let mut bytes = Vec::with_capacity(pixels.len() * 4);
        for row in pixels.chunks_exact(size[0]).rev() {
            for pixel in row {
                bytes.extend_from_slice(&(pixel.as_i64().unwrap_or(0) as u32).to_le_bytes());
            }
        }
        let image = ColorImage::from_rgba_unmultiplied(size, &bytes);
        let texture = ui.load_texture("studio preview", image, TextureOptions::LINEAR);
        ui.data_mut(|data| data.insert_temp(cache, (serial, texture.clone())));
        Some(texture)
    }

    pub(super) fn preview(&mut self, ui: &mut Ui, node: &Node, style: &mut Style) {
        let expression = node.get("id").and_then(|id| id.get("owner")).and_then(Value::as_str)
            .or_else(|| node.get("id").and_then(Value::as_str))
            .unwrap_or_default();
        if !expression.is_empty() {
            let side = ui.available_width().min(theme::UNIT * 8.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), side), Sense::hover());
            let frame = Rect::from_center_size(rect.center(), vec2(side, side));
            ui.painter().rect_filled(frame, 3.0, ui.visuals().extreme_bg_color);
            match self.preview_texture(ui, expression) {
                Some(texture) => {
                    ui.painter().image(texture.id(), frame, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                }
                None => {
                    ui.painter().text(frame.center(), egui::Align2::CENTER_CENTER, "No preview",
                        egui::TextStyle::Body.resolve(ui.style()), ui.visuals().weak_text_color());
                }
            }
        }
        self.children(ui, node, style);
    }
}
