//! Scene-linear File Output sinks for the compositor compiler.

use std::{collections::HashSet, path::{Path, PathBuf}};

use ba_blend::Value as Record;
use ba_imaging::view::DisplayView;
use exr::prelude::{
    AnyChannel, AnyChannels, Blocks, Compression, Encoding, FlatSamples, Image, Layer,
    LayerAttributes, LineOrder, SmallVec, WritableImage, f16,
};

use super::compositor::{FloatImage, pixels::ValueType};

#[derive(Clone, Copy)]
pub(super) struct Format {
    kind: i64,
    depth: i64,
    planes: i64,
    codec: i64,
    quality: u8,
    save_as_render: bool,
}

impl Format {
    fn read(value: Record<'_>, save_as_render: bool) -> Self {
        Self {
            kind: value.int("imtype"),
            depth: value.int("depth"),
            planes: value.int("planes"),
            codec: value.int("exr_codec") & 0x0f,
            quality: value.int("quality").clamp(1, 100) as u8,
            save_as_render,
        }
    }

    fn extension(self) -> Result<&'static str, String> {
        match self.kind {
            17 => Ok("png"),
            4 => Ok("jpg"),
            23 | 28 => Ok("exr"),
            22 => Ok("tif"),
            35 => Ok("webp"),
            20 => Ok("bmp"),
            _ => Err(format!("unsupported image format {}", self.kind)),
        }
    }

    fn multilayer(self) -> bool { self.kind == 28 }

    fn compression(self) -> Result<Compression, String> {
        Ok(match self.codec {
            0 => Compression::Uncompressed,
            1 => Compression::PXR24,
            2 => Compression::ZIP16,
            3 => Compression::PIZ,
            4 => Compression::RLE,
            5 => Compression::ZIP1,
            6 => Compression::B44,
            7 => Compression::B44A,
            8 => Compression::DWAA(None),
            9 => Compression::DWAB(None),
            10 => Compression::HTJ2K32,
            _ => return Err(format!("unsupported EXR codec {}", self.codec)),
        })
    }
}

pub(super) struct Slot {
    pub socket: String,
    pub name: String,
    pub kind: ValueType,
    format: Format,
}

pub(super) struct Sink {
    pub slots: Vec<Slot>,
    directory: PathBuf,
    prefix: String,
    format: Format,
    use_extension: bool,
    frame: i64,
}

fn text(value: Record<'_>, name: &str) -> String {
    value.string(name).into()
}

fn expand(template: &str, tokens: &[(&str, &str)]) -> String {
    let mut value = template.to_owned();
    for (name, replacement) in tokens {
        value = value.replace(name, replacement);
    }
    value
}

impl Sink {
    pub fn multilayer(&self) -> bool {
        self.format.multilayer()
    }

    pub fn read(scene: Record<'_>, tree: Record<'_>, node: Record<'_>, blend_path: &str) -> Result<Self, String> {
        let store = node.follow("storage").ok_or("missing File Output settings")?;
        let format = Format::read(store.field("format").ok_or("missing File Output format")?, store.int("save_as_render") != 0);
        let blend = Path::new(blend_path);
        let scene_name = scene.id_name();
        let node_name = node.string("name");
        let tree_name = tree.id_name();
        let blend_name = blend.file_stem().and_then(|p| p.to_str()).unwrap_or("untitled");
        let tokens = [("{blend_name}", blend_name), ("{scene_name}", scene_name), ("{node_name}", node_name), ("{node_tree_name}", tree_name)];
        let modern = store.field("items_count").is_some();
        // The first dynamic-item files still serialize NodeImageMultiFile::base_path.
        let directory_field = if store.field("directory").is_some() { "directory" } else { "base_path" };
        let raw = expand(store.string(directory_field), &tokens);
        let base = blend.parent().unwrap_or_else(|| Path::new(""));
        let directory = if let Some(rel) = raw.strip_prefix("//") { base.join(rel) }
                        else if raw.is_empty() { base.to_owned() }
                        else { PathBuf::from(raw) };
        let mut slots = Vec::new();
        if modern {
            for item in store.array("items").take(store.int("items_count").max(0) as usize) {
                let socket = format!("Item_{}", item.int("identifier"));
                let Some(input) = node.list("inputs").find(|s| s.string("identifier") == socket) else { continue; };
                let slot_format = if item.int("override_node_format") != 0 {
                    Format::read(item.field("format").ok_or("missing File Output slot format")?, item.int("save_as_render") != 0)
                } else { format };
                slots.push(Slot { socket, name: text(item, "name"), kind: ValueType::from_socket(input), format: slot_format });
            }
        } else {
            for socket in node.list("inputs").filter(|s| s.string("idname") != "NodeSocketVirtual") {
                let storage = socket.follow("storage");
                let name = storage.map_or_else(|| socket.string("name").into(), |v| text(v, "path"));
                let slot_format = storage.filter(|v| v.int("use_node_format") == 0).and_then(|v| {
                    Some(Format::read(v.field("format")?, v.int("save_as_render") != 0))
                }).unwrap_or(format);
                slots.push(Slot { socket: socket.string("identifier").into(), name, kind: ValueType::from_socket(socket), format: slot_format });
            }
        }
        Ok(Self {
            slots, directory,
            prefix: if modern { expand(&text(store, "file_name"), &tokens) } else { String::new() },
            format,
            use_extension: !modern || store.int("use_file_extension") != 0,
            frame: scene.int("r.cfra"),
        })
    }

    fn path(&self, suffix: &str, format: Format) -> Result<PathBuf, String> {
        let mut stem = format!("{}{suffix}", self.prefix);
        if let Some(last) = stem.rfind('#') {
            let first = stem.as_bytes()[..last].iter().rposition(|&c| c != b'#').map_or(0, |i| i + 1);
            let width = last - first + 1;
            stem.replace_range(first..=last, &format!("{:0width$}", self.frame));
        }
        if self.use_extension {
            let extension = format.extension()?;
            let dot = format!(".{extension}");
            if !stem.to_ascii_lowercase().ends_with(&dot) { stem.push_str(&dot); }
        }
        Ok(self.directory.join(stem))
    }

    pub(super) fn write(
        &self, images: &[(usize, FloatImage)], view: &DisplayView, used: &mut HashSet<PathBuf>,
    ) -> Vec<String> {
        let mut warnings = Vec::new();
        if images.is_empty() { return warnings; }
        let mut output = |suffix: &str, format: Format, encode: &mut dyn FnMut(&Path) -> Result<(), String>| {
            let result = (|| {
                let path = super::file_scope::approved_output(self.path(suffix, format)?)?;
                if !used.insert(path.clone()) {
                    return Err(format!("multiple compositor outputs target {}", path.display()));
                }
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
                }
                encode(&path).map_err(|error| format!("{}: {error}", path.display()))
            })();
            if let Err(error) = result { warnings.push(error); }
        };
        if self.format.multilayer() {
            output("", self.format, &mut |path| {
                write_exr(path, self.format, images.iter().map(|(i, img)| (&*self.slots[*i].name, self.slots[*i].kind, img)))
            });
        } else {
            for (i, image) in images {
                let slot = &self.slots[*i];
                output(&slot.name, slot.format, &mut |path| {
                    if matches!(slot.format.kind, 23 | 28) {
                        write_exr(path, slot.format, std::iter::once(("", slot.kind, image)))
                    } else {
                        write_raster(path, slot.format, slot.kind, image, view)
                    }
                });
            }
        }
        warnings
    }
}

fn write_exr<'a>(path: &Path, format: Format, images: impl Iterator<Item=(&'a str, ValueType, &'a FloatImage)>) -> Result<(), String> {
    let mut dims = None;
    let mut layer_name = None;
    let mut channels = SmallVec::new();
    let mut names = HashSet::new();
    for (slot, kind, image) in images {
        let size = *dims.get_or_insert((image.width as usize, image.height as usize));
        if !slot.is_empty() {
            layer_name.get_or_insert(slot);
        }
        let components = match kind {
            ValueType::Color if !format.multilayer() && format.planes == 24 => "RGB",
            ValueType::Color => "RGBA",
            ValueType::Vector2 => "XY",
            ValueType::Vector => "XYZ",
            ValueType::Vector4 => "XYZW",
            _ => "V",
        };
        for (index, component) in components.chars().enumerate() {
            let name = if slot.is_empty() { component.to_string() } else { format!("{slot}.{component}") };
            if !names.insert(name.clone()) { return Err(format!("duplicate EXR channel {name}")); }
            let source_w = image.width as usize;
            let source_h = image.height as usize;
            let read = |i: usize| {
                let x = (i % size.0) as isize + (source_w as isize - size.0 as isize).div_euclid(2);
                let y = (i / size.0) as isize + (source_h as isize - size.1 as isize).div_euclid(2);
                if (0..source_w as isize).contains(&x) && (0..source_h as isize).contains(&y) {
                    image.pixels[y as usize * source_w + x as usize][index]
                } else { 0. }
            };
            let values = (0..size.0 * size.1).map(read);
            let samples = if format.depth == 16 { FlatSamples::F16(values.map(f16::from_f32).collect()) }
                          else { FlatSamples::F32(values.collect()) };
            let mut channel = AnyChannel::new(name.as_str(), samples);
            channel.quantize_linearly = false;
            channels.push(channel);
        }
    }
    let size = dims.ok_or("no image channels")?;
    let attributes = layer_name.map_or_else(LayerAttributes::default, LayerAttributes::named);
    let layer = Layer::new(size, attributes, Encoding {
        compression: format.compression()?, blocks: Blocks::ScanLines, line_order: LineOrder::Increasing,
    }, AnyChannels::sort(channels));
    Image::from_layer(layer).write().to_file(path).map_err(|error| error.to_string())
}

fn write_raster(path: &Path, format: Format, kind: ValueType, image: &FloatImage, view: &DisplayView) -> Result<(), String> {
    let (w, h) = (image.width, image.height);
    let mut pixels = Vec::with_capacity(image.pixels.len() * 4);
    for &[r, g, b, a] in &image.pixels {
        pixels.extend(if matches!(kind, ValueType::Float | ValueType::Menu) { [r, r, r, 1.] } else { [r, g, b, a] });
    }
    if format.save_as_render {
        view.apply_rgba(&mut pixels, true);
    } else {
        for p in pixels.chunks_exact_mut(4) {
            let alpha = p[3];
            for c in &mut p[..3] {
                let linear = if alpha > 0. && alpha < 1. { *c / alpha } else { *c };
                *c = if linear <= 0.0031308 { linear * 12.92 } else { linear.powf(1. / 2.4) * 1.055 - 0.055 };
            }
        }
    }
    let codec = match format.kind {
        17 => image::ImageFormat::Png,
        4 => image::ImageFormat::Jpeg,
        22 => image::ImageFormat::Tiff,
        35 => image::ImageFormat::WebP,
        20 => image::ImageFormat::Bmp,
        _ => return Err(format!("unsupported image format {}", format.kind)),
    };
    let n = if format.planes == 8 { 1 } else if format.kind == 4 || format.planes == 24 { 3 } else { 4 };
    let values = pixels.chunks_exact(4).flat_map(|p| {
        if n == 1 { [p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722, 0., 0., 0.] }
        else { [p[0], p[1], p[2], p[3]] }
    }.into_iter().take(n));
    if format.depth == 16 && matches!(codec, image::ImageFormat::Png | image::ImageFormat::Tiff) {
        let data: Vec<u8> = values.flat_map(|x| ((x.clamp(0., 1.) * 65535.).round() as u16).to_ne_bytes()).collect();
        let color = [image::ColorType::L16, image::ColorType::Rgb16, image::ColorType::Rgba16][n / 2];
        image::save_buffer_with_format(path, &data, w, h, color, codec).map_err(|e| e.to_string())
    } else {
        let data: Vec<u8> = values.map(|x| (x.clamp(0., 1.) * 255.).round() as u8).collect();
        let color = [image::ColorType::L8, image::ColorType::Rgb8, image::ColorType::Rgba8][n / 2];
        if codec == image::ImageFormat::Jpeg {
            let output = std::fs::File::create(path).map_err(|e| e.to_string())?;
            image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(output), format.quality)
                .encode(&data, w, h, color.into()).map_err(|e| e.to_string())
        } else {
            image::save_buffer_with_format(path, &data, w, h, color, codec).map_err(|e| e.to_string())
        }
    }
}
