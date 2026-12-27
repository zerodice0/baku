use super::*;
use crate::dom::media::ImagePixels;
use glam::Vec4;

fn cubic(t: f32) -> [f32; 4] {
    [(((-1.0 / 6.0) * t + 0.5) * t - 0.5) * t + 1.0 / 6.0,
     ((0.5 * t - 1.0) * t) * t + 2.0 / 3.0,
     ((-0.5 * t + 0.5) * t + 0.5) * t + 1.0 / 6.0,
     t * t * t / 6.0]
}

struct Texture {
    pixels: ImagePixels,
    interpolation: i64,
    extension: i64,
}

impl Texture {
    fn sample(&self, [u, v, _]: [f32; 3]) -> Vec4 {
        if !u.is_finite() || !v.is_finite() { return Vec4::ZERO; }
        let [w, h] = [i64::from(self.pixels.width), i64::from(self.pixels.height)];
        let coord = [u * w as f32, v * h as f32];
        let wrap = |x: i64, n| match self.extension {
            0 => x.rem_euclid(n),
            1 => x.clamp(0, n - 1),
            3 => {
                let k = x.rem_euclid(2 * n);
                if k >= n { 2 * n - k - 1 } else { k }
            }
            _ => x,
        };
        let pixel = |x: i64, y: i64| {
            let (x, y) = (wrap(x, w), wrap(y, h));
            if x < 0 || y < 0 || x >= w || y >= h { return Vec4::ZERO; }
            let i = (y as usize * w as usize + x as usize) * 4;
            Vec4::from_slice(&self.pixels.rgba[i..i + 4])
        };
        let frac = |x: f32| {
            let index = (x as i64).saturating_sub(i64::from(x < 0.0));
            (index, x - index as f32)
        };
        if self.interpolation == 1 {
            let [(x, _), (y, _)] = coord.map(frac);
            if self.extension == 2 && x == x.clamp(0, w) && y == y.clamp(0, h) {
                return pixel(x.min(w - 1), y.min(h - 1));
            }
            return pixel(x, y);
        }
        let [(x, u), (y, v)] = coord.map(|t| frac(t - 0.5));
        let (rx, ry) = if self.extension == 0 { (wrap(x, w), wrap(y, h)) } else { (x, y) };
        if self.interpolation == 0 {
            let (x1, y1) = (rx.saturating_add(1), ry.saturating_add(1));
            return pixel(rx, ry) * ((1.0 - u) * (1.0 - v))
                + pixel(x1, ry) * (u * (1.0 - v))
                + pixel(rx, y1) * ((1.0 - u) * v)
                + pixel(x1, y1) * (u * v);
        }
        let (wx, wy) = (cubic(u), cubic(v));
        let row = |dy| {
            let y = ry.saturating_add(dy);
            (0..4).map(|i| pixel(rx.saturating_add(i as i64 - 1), y) * wx[i]).sum::<Vec4>()
        };
        (0..4).map(|j| row(j as i64 - 1) * wy[j]).sum()
    }
}

impl Interp<'_, '_> {
    pub(super) fn image_texture_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let Value::Image(image) = self.input(frame, index, find_input(node, &["Image"])?)? else {
            bail!("expected an image input");
        };
        let Some(record) = self.file.get(image) else { return default_value(out); };
        let frame_number = if matches!(record.int("source"), 2 | 3) {
            self.int_input(frame, index, "Frame")?
        } else { 0 };
        let dir = self.context.and_then(|context| context.simzone_dir);
        let Ok(pixels) = crate::blend_bridge::image::geometry_pixels(self.file, dir, image, frame_number) else {
            return default_value(out);
        };
        charge(self.remaining, pixels.rgba.len() / 4)?;
        let texture = Rc::new(Texture {
            pixels,
            interpolation: self.storage_int(node, "NodeGeometryImageTexture", "interpolation")?,
            extension: self.storage_int(node, "NodeGeometryImageTexture", "extension")?,
        });
        let vector = self.field_or(frame, index, "Vector", Field::Position)?;
        let alpha_texture = texture.clone();
        let alpha = gn_math::map_field(Kind::Float, vec![vector.clone()], move |data, _| {
            Ok(Data::Float(vectors(&data[0])?.iter().map(|&p| alpha_texture.sample(p).w).collect()))
        });
        if named(out, "Alpha") { return Ok(Value::Field(alpha)); }
        let rgb = gn_math::map_field(Kind::Vector, vec![vector], move |data, _| {
            Ok(Data::Vector(vectors(&data[0])?.iter().map(|&p| texture.sample(p).truncate().to_array()).collect()))
        });
        Ok(Value::Field(Rc::new(Field::Color(rgb, alpha))))
    }
}
