//! Pure-Rust image luminance stats, model images, and contact-sheet compositor
//! (owned by RS-02).
//!
//! The crate deliberately has no Blender dependency: render handlers hand it
//! plain image files on disk and it returns plain Rust structs/bytes. This
//! keeps the hot imaging path in-process, fast, and free of embedded Python.
//!
//! Public surface used by the render/MCP packages:
//!
//! - compute_image_stats(path) -> ImageStats
//! - model_image_rgba8 / model_image_file -> the model-sized JPEG or PNG of a render
//! - compose_contact_sheet(tiles, cols, border, label_scale, out_path)
//! - diff_rgba8(a, b, width, alpha) -> PixelDiff, judged by a PixelTolerance (tests)

pub mod align;
mod compare;
mod contact_sheet;
pub mod editor_pixels;
mod exr_deep;
pub mod exr_io;
mod font;
pub use font::glyph;
mod model_image;
pub mod sequence;
pub mod grease_svg;
pub mod grease_vector;
pub mod stats;
pub mod smaa;
pub mod texture;
pub mod texture_cap;
mod thumbnail;
pub mod view;
pub mod ocio;
pub mod png_rows;

/// Blender's SIMD `linearrgb_to_srgb_v3_v3` approximation, used when its
/// rounding changes a serialized color channel.
pub fn blender_linear_to_srgb(c: f32) -> f32 {
    if c < 0.0031308 {
        return (c * 12.92).max(0.);
    }
    fn power(exponent: u32, bias: u32, x: f32) -> f32 {
        let guess = (x * f32::from_bits(bias)).to_bits() as i32 as f32;
        f32::from_bits((guess * f32::from_bits(exponent)).round_ties_even() as i32 as u32)
    }
    fn inverse_sqrt(x: f32) -> f32 {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_mm_cvtss_f32, _mm_rsqrt_ss, _mm_set_ss};
            // SAFETY: SSE is part of the x86_64 baseline.
            let r = unsafe { _mm_cvtss_f32(_mm_rsqrt_ss(_mm_set_ss(x))) };
            1.5 * r + ((x * -0.5) * r) * (r * r)
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            x.sqrt().recip()
        }
    }
    let two_thirds = power(0x3f2a_aaab, 0x5eb5_04f3, c);
    let mut value = (1. / (3. * 0.629_960_524_947_437_f32) * 0.999_852)
        * (c * two_thirds + (c * c) * inverse_sqrt(two_thirds));
    value *= inverse_sqrt(value);
    value *= inverse_sqrt(value);
    1.055 * value + -0.055
}

pub use compare::{PixelDiff, PixelTolerance, diff_rgba8};
pub use contact_sheet::{
    CellInfo, ContactSheetInfo, ContactSheetOptions, ContactSheetTile, DEFAULT_BACKGROUND,
    DEFAULT_LABEL_COLOR, DEFAULT_LABEL_PLATE, DEFAULT_MAX_PIXELS, LabelPosition, RgbTile,
    auto_cols, auto_label_scale, compose_contact_sheet, compose_contact_sheet_image,
    compose_contact_sheet_rgb8, compose_contact_sheet_with, frame_label, label_band_height,
    title_strip_height,
};
#[cfg(feature = "test-hooks")]
pub use contact_sheet::{SheetWork, take_sheet_work};
pub use model_image::{
    MODEL_IMAGE_MAX_BASE64_BYTES, MODEL_IMAGE_MAX_EDGE, ModelImage, base64_len, is_transparent,
    model_image_extension, model_image_file, model_image_rgb8, model_image_rgba8,
    ResizeTarget, ResizedImage, model_image_rgba8_capped, model_image_size,
    reaches_model_unchanged, resize_image_bytes, resize_image_file,
};
pub use stats::{
    ImageStats, TileLuma, compute_image_stats, compute_image_stats_from_pixels,
    compute_image_stats_from_rgb8, tile_luma,
};
pub use exr_io::{
    decode_deep_scanline, decode_uncompressed_exr_rgba, recover_scanline_offsets,
    COLOR_INTEROP_ID_ATTR, DEFAULT_EXR_LAYERS, DecodedExrRgba, EXR_MAGIC, ExrChannels, ExrCodec,
    ExrDepth, ExrOptions, ExrPass, ExrWindow, LIN_REC709_SCENE, VerifiedExr, encode_exr_beauty,
    encode_exr_flat_layers, encode_exr_multilayer, encode_exr_single, exr_dimensions_from_bytes,
    exr_dimensions_from_reader, is_exr_bytes, read_exr_rgba_from_bytes, read_exr_rgba_from_file,
    read_exr_rgba_from_reader, rec709_chromaticities, verify_exr,
};
pub use thumbnail::{
    PngChannels, decode_rgba8, decode_tga, encode_png_from_linear16, encode_png_rgb8,
    encode_png_rgba8, encode_png_rgba8_uncompressed, fit_image_rgb8, fit_image_rgba8,
    image_dimensions, write_png_rgba8,
};
