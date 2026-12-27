use super::*;
use image::ImageEncoder;
use std::process::Command;

pub(super) fn extension(format: &str) -> Option<&'static str> {
    Some(match format {
        "PNG" => ".png",
        "JPEG" => ".jpg",
        "OPEN_EXR" | "OPEN_EXR_MULTILAYER" => ".exr",
        "TARGA" | "TARGA_RAW" => ".tga",
        "IRIS" => ".rgb",
        "BMP" => ".bmp",
        "TIFF" => ".tif",
        "HDR" => ".hdr",
        "CINEON" => ".cin",
        "DPX" => ".dpx",
        "JPEG2000" => ".jp2",
        "WEBP" => ".webp",
        "AVIF" => ".avif",
        _ => return None,
    })
}

fn error(format: &str, error: impl std::fmt::Display) -> CommandError {
    io_err(format!("{format} encode: {error}"), "Check the output format, codec and destination.")
}

pub(super) fn encode(image: &RenderOutput, settings: &EncodeSettings<'_>, path: &Path) -> Result<Vec<u8>, CommandError> {
    let format = settings.format;
    if matches!(format, "PNG" | "JPEG" | "OPEN_EXR" | "OPEN_EXR_MULTILAYER" | "TARGA_RAW") {
        return encode_render_output(image, settings);
    }
    let [w, h] = [image.width, image.height];
    if format == "HDR" {
        let mut buf = Vec::new();
        let linear = if image.linear.len() == image.pixel_count() {
            image.linear.iter().map(|p| ::image::Rgb([p[0], p[1], p[2]])).collect::<Vec<_>>()
        } else {
            image.rgba.as_chunks::<4>().0.iter().map(|p| ::image::Rgb([p[0], p[1], p[2]].map(srgb_to_linear))).collect::<Vec<_>>()
        };
        ::image::codecs::hdr::HdrEncoder::new(&mut buf).encode(&linear, w as usize, h as usize)
            .map_err(|err| error(format, err))?;
        return Ok(buf);
    }
    if format == "TARGA" {
        let mut buf = Vec::new();
        let (bytes, color) = match settings.color_mode {
            "BW" => (std::borrow::Cow::Owned(image.rgba.as_chunks::<4>().0.iter().map(|p| {
                (0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2])).round() as u8
            }).collect()), ::image::ExtendedColorType::L8),
            "RGB" => (std::borrow::Cow::Owned(image.rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()), ::image::ExtendedColorType::Rgb8),
            _ => (std::borrow::Cow::Borrowed(image.rgba.as_slice()), ::image::ExtendedColorType::Rgba8),
        };
        ::image::codecs::tga::TgaEncoder::new(&mut buf).write_image(&bytes, w, h, color).map_err(|err| error(format, err))?;
        return Ok(buf);
    }
    convert(image, settings, path)
}

fn convert(image: &RenderOutput, settings: &EncodeSettings<'_>, path: &Path) -> Result<Vec<u8>, CommandError> {
    let format = settings.format;
    let extension = extension(format).ok_or_else(|| error(format, "unknown format"))?;
    ensure_parent(path)?;
    let staged = TempDir(unique_path(path.parent().unwrap_or_else(|| Path::new(".")), ".baku-encode"));
    std::fs::create_dir(staged.path()).map_err(|err| error(format, err))?;
    let source = staged.path().join("input.png");
    let target = staged.path().join(format!("output{extension}"));
    let depth = match format {
        "CINEON" => "uint10",
        "AVIF" => "uint8",
        _ => match settings.color_depth { "16" => "uint16", "12" => "uint12", "10" => "uint10", _ => "uint8" },
    };
    let png = EncodeSettings { format: "PNG", color_depth: if depth == "uint8" { "8" } else { "16" },
        uncropped_exr_border: None, ..*settings };
    let bytes = encode_render_output(image, &png)?;
    std::fs::write(&source, bytes).map_err(|err| error(format, err))?;
    let mut command = Command::new("oiiotool");
    command.arg(&source).args(["-d", depth]);
    if matches!(format, "WEBP" | "JPEG2000" | "AVIF") {
        command.args(["--quality", &settings.jpeg_quality.to_string()]);
    }
    let status = command.arg("-o").arg(&target).output().map_err(|err| error(format, err))?;
    if !status.status.success() { return Err(error(format, String::from_utf8_lossy(&status.stderr).trim())); }
    std::fs::read(target).map_err(|err| error(format, err))
}
