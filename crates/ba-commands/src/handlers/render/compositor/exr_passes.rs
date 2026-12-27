use std::io::Cursor;

use exr::block::reader::ChunksReader;
use exr::image::read::image::{LayersReader, ReadLayers};
use exr::prelude::{FlatImage, FlatSamples, Image, ReadChannels, Vec2, read};

use super::pixels::{Data, Sampling, Shape, frame_pixels, scalar};

pub(super) fn read_flat(bytes: &[u8]) -> Result<FlatImage, String> {
    let error = |err: exr::error::Error| err.to_string();
    let reader = exr::block::read(Cursor::new(bytes), false).map_err(error)?;
    let attributes = reader.headers().first().ok_or("EXR has no layers")?.shared_attributes.clone();
    let spec = read().no_deep_data().largest_resolution_level().all_channels().all_layers();
    let mut layers = spec.create_layers_reader(reader.headers()).map_err(error)?;
    reader.all_chunks(false).map_err(error)?
        .decompress_sequential(false, |meta, block| layers.read_block(&meta.headers, block))
        .map_err(error)?;
    Ok(Image::new(attributes, layers.into_layers()))
}

pub(super) fn sample(samples: &FlatSamples, i: usize) -> f32 {
    match samples {
        FlatSamples::F32(v) => v[i],
        FlatSamples::F16(v) => v[i].to_f32(),
        FlatSamples::U32(v) => v[i] as f32,
    }
}

struct Pass<'a> {
    size: Vec2<usize>,
    position: Vec2<i32>,
    channels: Vec<(u8, &'a FlatSamples)>,
}

fn component(name: &str) -> u8 {
    match name.as_bytes() {
        [c] => c.to_ascii_uppercase(),
        [_, c] if b"XYZRGBUVA".contains(&c.to_ascii_uppercase()) => c.to_ascii_uppercase(),
        _ if name.eq_ignore_ascii_case("red") => b'R',
        _ if name.eq_ignore_ascii_case("green") => b'G',
        _ if name.eq_ignore_ascii_case("blue") => b'B',
        _ if name.eq_ignore_ascii_case("alpha") => b'A',
        _ if name.eq_ignore_ascii_case("depth") => b'Z',
        _ => b'X',
    }
}

pub(super) fn get(
    image: &FlatImage, layer_index: usize, view_index: Option<usize>, current_view: Option<&str>, requested: &str,
    color: ba_imaging::view::ColorTransform,
) -> Result<Option<Data<'static>>, String> {
    let mut views = Vec::new();
    for layer in &image.layer_data {
        for name in layer.attributes.view_name.iter().chain(layer.attributes.multi_view_names.iter().flatten()) {
            let name = name.to_string();
            if !views.contains(&name) { views.push(name); }
        }
    }
    let current_view = if views.len() <= 1 { views.first() } else if let Some(i) = view_index {
        views.get(i)
    } else {
        views.iter().find(|v| Some(v.as_str()) == current_view).or_else(|| views.first())
    };
    let mut layers = Vec::<(String, Vec<(String, Pass<'_>)>)>::new();
    for layer in &image.layer_data {
        let part_view = layer.attributes.view_name.as_ref().map(ToString::to_string);
        let default_view = layer.attributes.multi_view_names.as_ref().and_then(|names| names.first()).map(ToString::to_string);
        let part = layer.attributes.layer_name.as_ref().map(ToString::to_string).unwrap_or_default();
        let part = part_view.as_ref().and_then(|view| part.strip_suffix(&format!(".{view}"))
            .or_else(|| part.strip_suffix(&format!("-{view}")))).unwrap_or(&part);
        let has_xy = layer.channel_data.list.iter().any(|c| c.name.to_string() == "X")
            && layer.channel_data.list.iter().any(|c| c.name.to_string() == "Y");
        for channel in &layer.channel_data.list {
            let name = channel.name.to_string();
            let (mut path, name) = name.rsplit_once('.').unwrap_or(("", &name));
            let mut view = part_view.as_ref();
            if let Some((before, suffix)) = path.rsplit_once('.').or_else(|| (!path.is_empty()).then_some(("", path)))
                && view.is_none() && let Some(channel_view) = views.iter().find(|v| v.as_str() == suffix)
            {
                view = Some(channel_view);
                path = before;
            } else if view.is_none() { view = default_view.as_ref(); }
            let path = if part.is_empty() || path == part || path.strip_prefix(part).is_some_and(|s| s.starts_with('.')) {
                path.to_owned()
            } else if path.is_empty() { part.to_owned() } else { format!("{part}.{path}") };
            let component = component(name);
            let (layer_name, pass_name) = if path.is_empty() {
                ("", match (name.len(), component) {
                    (1, b'Z') if !has_xy => "Depth",
                    (1, b'Y') if !has_xy => name,
                    (1, b'R' | b'G' | b'B' | b'A' | b'V' | b'X' | b'Y' | b'Z') => "Combined",
                    _ => name,
                })
            } else { path.rsplit_once('.').unwrap_or(("", &path)) };
            let index = layers.iter().position(|(name, _)| name == layer_name).unwrap_or_else(|| {
                layers.push((layer_name.to_owned(), Vec::new()));
                layers.len() - 1
            });
            if index != layer_index || (view.is_some() && view != current_view) { continue; }
            let passes = &mut layers[index].1;
            let i = passes.iter().position(|(name, _)| name == pass_name).unwrap_or_else(|| {
                passes.push((pass_name.to_owned(), Pass {
                    size: layer.size, position: layer.attributes.layer_position, channels: Vec::new(),
                }));
                passes.len() - 1
            });
            let pass = &mut passes[i].1;
            if pass.size == layer.size && pass.position == layer.attributes.layer_position {
                pass.channels.push((component, &channel.sample_data));
            }
        }
    }
    let Some((_, passes)) = layers.get_mut(layer_index) else { return Ok(None); };
    let mut synthesize_alpha = false;
    let Some(i) = passes.iter().position(|(name, _)| name == requested).or_else(|| {
        if requested == "Image" { return passes.iter().position(|(name, _)| name == "Combined"); }
        if requested != "Alpha" { return None; }
        synthesize_alpha = true;
        passes.iter().position(|(name, pass)| name == "Combined" && pass.channels.iter().any(|(c, _)| *c == b'A'))
    }) else { return Ok(None); };
    let pass = &mut passes[i].1;
    let shape = Shape::new(u32::try_from(pass.size.width()).map_err(|err| err.to_string())?,
                           u32::try_from(pass.size.height()).map_err(|err| err.to_string())?)
        .map_err(|e| e.message)?;
    let ch = &mut pass.channels;
    if synthesize_alpha {
        let i = ch.iter().position(|(c, _)| *c == b'A').unwrap();
        ch.swap(0, i);
        ch.truncate(1);
    }
    let rgb = ch.len() >= 3 && b"RGB".iter().all(|c| ch.iter().any(|(id, _)| id == c));
    if ch.len() >= 3 {
        let order = if rgb { b"RGBA" } else if ch.iter().any(|(c, _)| *c == b'Y') { b"XYZW" } else { b"UVA\0" };
        ch.sort_by_key(|(c, _)| order.iter().position(|x| x == c).unwrap_or(usize::MAX));
    }
    let raster = Data::owned(shape, frame_pixels(shape, |x, y| {
        let i = y * shape.w + x;
        let mut value = [0.; 4];
        for (slot, (_, samples)) in value.iter_mut().zip(ch.iter()) { *slot = sample(samples, i); }
        if ch.len() == 1 { return scalar(value[0]); }
        if rgb {
            let [r, g, b] = color.apply([value[0], value[1], value[2]]);
            [r, g, b, if ch.len() == 3 { 1. } else { value[3] }]
        } else { value }
    }));
    let display = image.attributes.display_window;
    let dx = f64::from(pass.position.x()) - f64::from(display.position.x())
        + (shape.w as f64 - display.size.width() as f64) * 0.5;
    let dy = f64::from(display.position.y()) - f64::from(pass.position.y())
        + (display.size.height() as f64 - shape.h as f64) * 0.5;
    let (x, y) = (dx as f32, dy as f32);
    Ok(Some(if x == 0. && y == 0. { raster } else {
        raster.transformed(shape, Sampling {
            forward: [[1., 0., x], [0., 1., y]], inverse: [[1., 0., -x], [0., 1., -y]],
            interpolation: 1, extension: [0; 2], gpu_filter: None,
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_imaging::{ExrCodec, ExrDepth, ExrPass, ExrWindow, encode_exr_multilayer};

    #[test]
    fn selects_render_layer_and_named_pass_and_extracts_combined_alpha() {
        let pass = |name, channels: &[(&'static str, [f32; 2])]| ExrPass {
            name,
            channels: channels.iter().map(|(id, px)| (*id, px.to_vec())).collect(),
        };
        let passes = [
            pass("Front.Combined", &[("A", [0.2, 0.8]), ("B", [0.4, 0.1]),
                    ("R", [0.2, 0.6]), ("G", [0.1, 0.3])]),
            pass("Front.Depth", &[("Z", [4., 3.])]),
            pass("Back.Depth", &[("Z", [12., 13.])]),
        ];
        let bytes = encode_exr_multilayer(&passes, ExrDepth::Float, ExrCodec::None, ExrWindow::full(1, 2)).unwrap();
        let image = read_flat(&bytes).unwrap();
        let color = ba_imaging::view::ColorTransform::new("Linear Rec.709", "Linear Rec.709").unwrap();
        let plane = |layer, name| get(&image, layer, None, None, name, color).unwrap().unwrap();
        assert_eq!(plane(0, "Combined").plane().unwrap().1, &[[0.2, 0.1, 0.4, 0.2], [0.6, 0.3, 0.1, 0.8]]);
        assert_eq!(plane(0, "Alpha").plane().unwrap().1, &[scalar(0.2), scalar(0.8)]);
        assert_eq!(plane(0, "Depth").plane().unwrap().1, &[scalar(4.), scalar(3.)]);
        assert_eq!(plane(1, "Depth").plane().unwrap().1, &[scalar(12.), scalar(13.)]);
    }
}
