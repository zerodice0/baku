//! "image.save", "image.stats" and "image.diff".
//!
//! A raw save writes the image's stored pixels: 8- or 16-bit PNG, half or float
//! EXR. A colour-managed save applies the scene's view settings for an sRGB
//! display: the view transform, its look, exposure and gamma. What the writer
//! has no transform for is refused by name. The scene's output settings pick
//! 8 or 16 bits, RGB or RGBA and the JPEG quality. A TIFF source is read.
use super::{
    NativeContext, elapsed_ms, failed, files::Output, invalid, required_name, required_text,
};
use ba_core::dom::{
    Kind,
    media::{ImagePixels, decode_image_pixels},
};
use ba_imaging::{
    stats::{DiffFrame, StatsOptions, stats_bytes},
    view::DisplayView,
};
use ba_protocol::{CommandError, ErrorCode};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Instant;

const EXTENSIONS: &str = ".png, .exr, .jpg, .jpeg, .webp, .tif, .tiff";

/// The file format (scene.render.image_settings.file_format) an extension names.
pub fn format_from_path(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("PNG"),
        "exr" => Some("OPEN_EXR"),
        "jpg" | "jpeg" => Some("JPEG"),
        "webp" => Some("WEBP"),
        "tif" | "tiff" => Some("TIFF"),
        _ => None,
    }
}

/// `None` is the colour-managed path.
fn raw_depth(params: &Value, format: &str) -> Result<Option<u32>, CommandError> {
    let depth = params.get("bit_depth").filter(|value| !value.is_null());
    if params["raw"] != true {
        return match depth {
            Some(_) => Err(invalid(
                "bit_depth requires raw: true",
                "Omit bit_depth for scene output settings.",
            )),
            None => Ok(None),
        };
    }
    let bits = match depth {
        None if format == "PNG" => 8,
        None => 32,
        Some(value) => value.as_u64().unwrap_or_default(),
    };
    match (format, bits) {
        ("PNG", 8 | 16) | ("OPEN_EXR", 16 | 32) => Ok(Some(bits as u32)),
        _ => Err(invalid(
            "Unsupported raw image format or bit_depth",
            "Use .png with bit_depth 8 or 16, or .exr with 16 (half) or 32 (float).",
        )),
    }
}

/// Whether the bytes are a TIFF file.
pub fn is_tiff(bytes: &[u8]) -> bool {
    matches!(image::guess_format(bytes), Ok(image::ImageFormat::Tiff))
}

/// A TIFF file's first image as a PNG of the same channels, 8 or 16 bits a
/// sample; float samples become 16-bit.
pub fn tiff_to_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    use image::DynamicImage;
    let decoded = image::load_from_memory_with_format(bytes, image::ImageFormat::Tiff)
        .map_err(|e| format!("cannot decode the TIFF image: {e}"))?;
    let decoded = match decoded {
        DynamicImage::ImageRgb32F(_) => DynamicImage::ImageRgb16(decoded.to_rgb16()),
        DynamicImage::ImageRgba32F(_) => DynamicImage::ImageRgba16(decoded.to_rgba16()),
        other => other,
    };
    let mut out = std::io::Cursor::new(Vec::new());
    decoded
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| format!("cannot encode the TIFF image as PNG: {e}"))?;
    Ok(out.into_inner())
}

/// Decode an image file; a TIFF is read through its PNG form.
fn decode(bytes: &[u8]) -> Result<ImagePixels, CommandError> {
    if is_tiff(bytes) {
        return Ok(decode_image_pixels(&tiff_to_png(bytes).map_err(failed)?)?);
    }
    Ok(decode_image_pixels(bytes)?)
}

#[derive(Clone,Copy,Default)]
pub(crate) struct Stereo { mode:i64,flags:i64,anaglyph:i64,interlace:i64 }

impl Stereo {
    pub(crate) fn from_image(image:ba_blend::Value<'_>) -> Option<Self> {
        if image.int("flag")&(1<<14)==0 || image.int("views_format")!=1 {return None;}
        image.follow("stereo3d_format").map(Self::from_format)
    }

    pub(crate) fn from_format(format:ba_blend::Value<'_>) -> Self {
        Self {mode:format.int("display_mode"),flags:format.int("flag"),anaglyph:format.int("anaglyph_type"),interlace:format.int("interlace_type")}
    }

    pub(crate) fn fields(self) -> [i64;4] { [self.mode,self.flags,self.anaglyph,self.interlace] }

    pub(crate) fn channel_eyes(self) -> [usize;3] {
        match self.anaglyph {1=>[1,0,1],2=>[0,0,1],_=>[0,1,1]}
    }

    pub(crate) fn interlace_eye(self,x:usize,y:usize) -> usize {
        ((match self.interlace {1=>x,2=>x+y,_=>y})&1) ^ (self.flags as usize&1)
    }

    fn stacked(self) -> Option<usize> {
        match self.mode {3=>Some(0),4=>Some(1),_=>None}
    }

    pub(crate) fn slot(self,axis:usize,eye:usize) -> usize {
        eye ^ usize::from(axis==1 || self.flags&2!=0)
    }

    fn dimensions(image:&ImagePixels) -> [usize;2] { [image.width as usize,image.height as usize] }

    fn resized(image:ImagePixels,size:[usize;2]) -> Result<ImagePixels,String> {
        let input=image::Rgba32FImage::from_raw(image.width,image.height,image.rgba).ok_or("invalid stereo buffer")?;
        let length=size[0].checked_mul(size[1]).and_then(|n|n.checked_mul(16)).ok_or("stereo image is too large")?;
        if image::Limits::default().max_alloc.is_some_and(|budget|length as u64>budget) {return Err("stereo image exceeds the allocation limit".into());}
        let buf=image::imageops::resize(&input,size[0] as u32,size[1] as u32,image::imageops::FilterType::Triangle);
        let mut out=ImagePixels::new(buf.width(),buf.height(),buf.into_raw()).map_err(|e|e.message)?;
        out.depth=image.depth;
        out.scalar=image.scalar;
        out.resolution=image.resolution;
        Ok(out)
    }

    pub(crate) fn split(self,mut image:ImagePixels,eye:usize) -> Result<ImagePixels,String> {
        let eye=eye.min(1);
        if let Some(axis)=self.stacked() {
            let mut size=Self::dimensions(&image);
            if self.flags&4!=0 {
                size[axis]*=2;
                image=Self::resized(image,size)?;
            }
            let [width,height]=Self::dimensions(&image);
            size[axis]/=2;
            let [w,h]=size;
            let slot=self.slot(axis,eye);
            if axis==0 {
                for y in 0..height {
                    let start=y*width*4+slot*w*4;
                    image.rgba.copy_within(start..start+w*4,y*w*4);
                }
            } else if slot!=0 {
                image.rgba.copy_within(h*width*4..h*width*8,0);
            }
            image.rgba.truncate(w*h*4);
            image.width=w as u32;
            image.height=h as u32;
            if w==0 || h==0 {return Err("stereo image has an empty eye".into());}
        } else if self.mode==0 {
            let eyes=self.channel_eyes();
            for rgba in image.rgba.as_chunks_mut::<4>().0 {
                for i in 0..3 { if eyes[i]!=eye {rgba[i]=0.;} }
            }
        } else if self.mode==1 {
            let width=image.width as usize;
            for (i,pixel) in image.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                if self.interlace_eye(i%width,i/width)!=eye {*pixel=[0.;4];}
            }
        } else { return Err("display-only stereo mode cannot be loaded from a file".into()); }
        Ok(image)
    }

    pub(crate) fn combine(self,left:&ImagePixels,right:&ImagePixels) -> Result<ImagePixels,String> {
        let [w,h]=Self::dimensions(left);
        if Self::dimensions(right)!=[w,h] {return Err("stereo images have different dimensions".into());}
        let mut size=[w,h];
        let axis=self.stacked();
        if let Some(axis)=axis {size[axis]*=2;}
        let n=size[0].checked_mul(size[1]).and_then(|n|n.checked_mul(4)).ok_or("stereo image is too large")?;
        if image::Limits::default().max_alloc.is_some_and(|budget|n as u64>budget/4) {return Err("stereo image exceeds the allocation limit".into());}
        let mut rgba=Vec::with_capacity(n);
        let pixels=[&left.rgba,&right.rgba];
        match axis {
            Some(0)=>for y in 0..h {
                for i in 0..2 {let src=pixels[self.slot(0,i)];rgba.extend_from_slice(&src[y*w*4..(y+1)*w*4]);}
            },
            Some(1)=>for i in 0..2 {rgba.extend_from_slice(pixels[self.slot(1,i)]);},
            _ if self.mode==0=>{
                let eyes=self.channel_eyes();
                for i in (0..n).step_by(4) {
                    for c in 0..3 {rgba.push(pixels[eyes[c]][i+c]);}
                    rgba.push(left.rgba[i+3].max(right.rgba[i+3]));
                }
            }
            _ if self.mode==1=>for i in (0..n).step_by(4) {
                let p=i/4;
                rgba.extend_from_slice(&pixels[self.interlace_eye(p%w,p/w)][i..i+4]);
            },
            _=>return Err("display-only stereo mode cannot be saved to a file".into()),
        }
        let mut out=ImagePixels::new(size[0] as u32,size[1] as u32,rgba).map_err(|e|e.message)?;
        out.depth=left.depth.max(right.depth);
        out.scalar=left.scalar&&right.scalar;
        out.resolution=left.resolution;
        if axis.is_some() && self.flags&4!=0 {Self::resized(out,[w,h])} else {Ok(out)}
    }
}

/// Stored pixels as a PNG, clamped and rounded to nearest. PNG keeps 16-bit
/// samples in network order; rows are written top first.
pub fn encode_png(pixels: &ImagePixels, depth: u32) -> Result<Vec<u8>, String> {
    encode_png_as(pixels, depth, true)
}

/// [`encode_png`], with or without the alpha channel.
pub fn encode_png_as(pixels: &ImagePixels, depth: u32, alpha: bool) -> Result<Vec<u8>, String> {
    encode_png_pixels(pixels,depth,Channels::from_alpha(alpha),false,1)
}

pub(crate) fn encode_png_image_metadata(pixels: &ImagePixels, depth: u32, alpha: bool) -> Result<Vec<u8>, String> {
    encode_png_image_compression(pixels, depth, alpha, 15)
}

pub(crate) fn encode_png_image_compression(
    pixels: &ImagePixels, depth: u32, alpha: bool, compress: i64,
) -> Result<Vec<u8>, String> {
    encode_png_pixels(pixels, depth, Channels::from_alpha(alpha), true, png_level(compress))
}

fn png_level(compress: i64) -> u32 {
    ((compress as f32 / 11.1111) as i32).clamp(0, 9) as u32
}

#[derive(Clone,Copy,PartialEq,Eq)]
enum Channels { Gray=1, Rgb=3, Rgba=4 }
impl Channels {
    fn from_alpha(alpha:bool) -> Self {if alpha {Self::Rgba} else {Self::Rgb}}
    fn samples(self, pixels: &ImagePixels) -> impl Iterator<Item = f32> + '_ {
        pixels.rgba.chunks_exact(pixels.width as usize * 4).rev().flat_map(move |row| self.row_samples(row))
    }

    fn row_samples(self, row:&[f32]) -> impl Iterator<Item=f32> + '_ {
        row.as_chunks::<4>().0.iter().flat_map(move|p|{
            let mut sample=*p;
            if self==Self::Gray {sample[0]=p[0]*0.2126+p[1]*0.7152+p[2]*0.0722;}
            sample.into_iter().take(self as usize)
        })
    }
}

fn encode_png_pixels(pixels:&ImagePixels,depth:u32,channels:Channels,resolution:bool,level:u32) -> Result<Vec<u8>,String> {
    use ba_imaging::png_rows::{self, Options};
    let width = pixels.width as usize * 4;
    let read_row = |y, row: &mut [u8]| {
        let start = (pixels.height as usize - 1 - y) * width;
        let src = &pixels.rgba[start..start+width];
        let quantize = |x: f32, top: f64| f64::from(x.clamp(0., 1.)) * top + 0.5;
        if depth == 8 {
            if channels == Channels::Rgba {
                for (d, &s) in row.iter_mut().zip(src) { *d = quantize(s, 255.) as u8; }
            } else {
                for (d, s) in row.iter_mut().zip(channels.row_samples(src)) { *d = quantize(s, 255.) as u8; }
            }
        } else {
            for (d, s) in row.as_chunks_mut::<2>().0.iter_mut().zip(channels.row_samples(src)) {
                *d = (quantize(s, 65535.) as u16).to_be_bytes();
            }
        }
    };
    png_rows::encode(Options {
        size: [pixels.width, pixels.height],
        color: match channels {
            Channels::Gray => png::ColorType::Grayscale, Channels::Rgb => png::ColorType::Rgb,
            Channels::Rgba => png::ColorType::Rgba,
        },
        depth: if depth == 8 { png::BitDepth::Eight } else { png::BitDepth::Sixteen },
        resolution: resolution.then(|| png::PixelDimensions {
            xppu: pixels.resolution[0].round() as u32,
            yppu: pixels.resolution[1].round() as u32,
            unit: png::Unit::Meter,
        }),
        level,
    }, read_row)
}

/// Stored pixels as a half (16) or float (32) RGBA EXR; HDR values are kept.
pub fn encode_exr(pixels: &ImagePixels, depth: u32) -> Result<Vec<u8>, String> {
    use exr::prelude::{Image, SpecificChannels, Vec2, WritableImage, f16};
    let size = (pixels.width as usize, pixels.height as usize);
    let rgba = |Vec2(x, y): Vec2<usize>| {
        let i = ((size.1 - 1 - y) * size.0 + x) * 4;
        let p = &pixels.rgba;
        (p[i], p[i + 1], p[i + 2], p[i + 3])
    };
    let mut out = std::io::Cursor::new(Vec::new());
    let [x,y]=pixels.resolution;
    let [aspect,density]=if x.is_finite() && y.is_finite() && x>0. && y>0. {[y/x,x*0.0254]} else {[1.,72.]};
    if depth == 16 {
        let channels = SpecificChannels::rgba(|at| {
            let (r, g, b, a) = rgba(at);
            (
                f16::from_f32(r),
                f16::from_f32(g),
                f16::from_f32(b),
                f16::from_f32(a),
            )
        });
        let mut image=Image::from_channels(size,channels);
        image.attributes.pixel_aspect=aspect;
        image.layer_data.attributes.horizontal_density=Some(density);
        image.write().to_buffered(&mut out)
    } else {
        let mut image=Image::from_channels(size,SpecificChannels::rgba(rgba));
        image.attributes.pixel_aspect=aspect;
        image.layer_data.attributes.horizontal_density=Some(density);
        image.write().to_buffered(&mut out)
    }
    .map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

/// Baseline TIFF: one uncompressed RGBA strip, top row first, unassociated alpha.
pub fn encode_tiff(pixels: &ImagePixels, depth: u32) -> Result<Vec<u8>, String> {
    encode_tiff_as(pixels, depth, true)
}

/// [`encode_tiff`], with or without the alpha channel.
pub fn encode_tiff_as(pixels:&ImagePixels,depth:u32,alpha:bool) -> Result<Vec<u8>,String> {
    encode_tiff_pixels(pixels,depth,Channels::from_alpha(alpha))
}

fn encode_tiff_pixels(pixels:&ImagePixels,depth:u32,mode:Channels) -> Result<Vec<u8>,String> {
    let alpha=mode==Channels::Rgba;
    // The alpha channel is an extra sample, named by one more entry.
    let entries:u32=if alpha {14} else {13};
    let channels=mode as u32;
    let sample = depth as usize / 8;
    let data_len = (pixels.rgba.len() / 4)
        .checked_mul(channels as usize * sample)
        .and_then(|len| u32::try_from(len).ok())
        .ok_or("the image is too large for a TIFF file")?;
    // Header, the directory with its end mark, then the sample sizes.
    let bits_at = 8 + 2 + entries * 12 + 4;
    let resolution_at=bits_at+if channels==1 {0} else {channels*2};
    let data_at = resolution_at + 16;
    data_at
        .checked_add(data_len)
        .ok_or("the image is too large for a TIFF file")?;
    let mut out = Vec::with_capacity((data_at + data_len) as usize);
    out.extend(b"II*\0");
    out.extend(8u32.to_le_bytes());
    out.extend((entries as u16).to_le_bytes());
    let mut entry = |tag: u16, kind: u16, count: u32, value: u32| {
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend(value.to_le_bytes());
    };
    const SHORT: u16 = 3;
    const LONG: u16 = 4;
    entry(256, LONG, 1, pixels.width);
    entry(257, LONG, 1, pixels.height);
    entry(258,SHORT,channels,if channels==1 {depth} else {bits_at});
    entry(259,SHORT,1,1);
    entry(262,SHORT,1,if channels==1 {1} else {2});
    entry(273, LONG, 1, data_at);
    entry(277, SHORT, 1, channels);
    entry(278, LONG, 1, pixels.height);
    entry(279, LONG, 1, data_len);
    entry(282, 5, 1, resolution_at);
    entry(283, 5, 1, resolution_at + 8);
    entry(284, SHORT, 1, 1);
    entry(296, SHORT, 1, 3);
    if alpha {
        entry(338, SHORT, 1, 2);
    }
    out.extend(0u32.to_le_bytes());
    if channels!=1 {
        for _ in 0..channels {out.extend((depth as u16).to_le_bytes());}
    }
    for ppm in pixels.resolution {
        out.extend(((ppm * 100.).round().max(1.) as u32).to_le_bytes());
        out.extend(10000u32.to_le_bytes());
    }
    let samples=mode.samples(pixels).map(|x|if x.is_nan() {0.} else {f64::from(x.clamp(0.,1.))});
    if depth == 8 {
        out.extend(samples.map(|v| (v * 255.).round() as u8));
    } else {
        out.extend(samples.flat_map(|v| ((v * 65535.).round() as u16).to_le_bytes()));
    }
    Ok(out)
}

/// A JPEG of the pixels' colour at a quality from 1 to 100.
pub fn encode_jpeg(pixels: &ImagePixels, quality: u8) -> Result<Vec<u8>, String> {
    encode_jpeg_pixels(pixels,quality,Channels::Rgb)
}

fn encode_jpeg_pixels(pixels:&ImagePixels,quality:u8,channels:Channels) -> Result<Vec<u8>,String> {
    let samples:Vec<u8>=channels.samples(pixels).map(|x|(x.clamp(0.,1.)*255.).round() as u8).collect();
    let mut out = Vec::new();
    use image::codecs::jpeg::{JpegEncoder,PixelDensity,PixelDensityUnit};
    let [x,y]=pixels.resolution.map(|ppm|(ppm*0.0254).round().clamp(1.,f32::from(u16::MAX)) as u16);
    let mut encoder=JpegEncoder::new_with_quality(&mut out,quality);
    encoder.set_pixel_density(PixelDensity {density:(x,y),unit:PixelDensityUnit::Inches});
    encoder.encode(
            &samples,pixels.width,pixels.height,if channels==Channels::Gray {image::ExtendedColorType::L8} else {image::ExtendedColorType::Rgb8},
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// How the scene's output settings write a colour-managed file.
struct Output8 {
    /// 8 or 16 bits a channel, where the format has both.
    depth: u32,
    channels: Channels,
    /// JPEG quality.
    quality: u8,
}

fn output_settings(scene:ba_blend::Value<'_>) -> Output8 {
    // R_IMF_CHAN_DEPTH_16 and R_IMF_PLANES_*; a document that sets neither
    // writes 8-bit RGBA.
    let depth = if scene.int("r.im_format.depth") == 16 {
        16
    } else {
        8
    };
    let planes=scene.field("r.im_format.color_mode").map_or_else(||scene.int("r.im_format.planes"),|f|f.int(""));
    let channels=match planes {8=>Channels::Gray,24=>Channels::Rgb,_=>Channels::Rgba};
    let quality = match scene.int("r.im_format.quality") {
        quality @ 1..=100 => quality as u8,
        _ => 90,
    };
    Output8 {depth,channels,quality}
}

fn srgb_decode(v: f32) -> f32 {
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// The scene's view as its view settings name it.
pub(crate) fn display_view(
    scene: ba_blend::Value<'_>,
    name: &str,
) -> Result<DisplayView, CommandError> {
    let refuse = |what: String, hint: &str| {
        Err(CommandError::new(
            ErrorCode::InvalidState,
            format!("Cannot save '{name}' through {what}"),
        )
        .with_hint(format!(
            "{hint}, or pass raw: true to write the stored pixels."
        )))
    };
    let display = scene.string("display_settings.display_device");
    if !matches!(display, "" | "sRGB") {
        return refuse(
            format!("the '{display}' display: the native writer encodes for sRGB only"),
            "Set the scene's display device to sRGB",
        );
    }
    // COLORMANAGE_VIEW_USE_CURVES and COLORMANAGE_VIEW_USE_WHITE_BALANCE.
    let flag = scene.int("view_settings.flag");
    for (bit, what, off) in [
        (1, "the view's curve mapping", "use_curve_mapping"),
        (4, "the view's white balance", "use_white_balance"),
    ] {
        if flag & bit != 0 {
            return refuse(
                format!("{what}: the native writer does not apply it"),
                &format!("Turn off the scene's view_settings.{off}"),
            );
        }
    }
    let view = scene.string("view_settings.view_transform");
    let view = if view.is_empty() { "Standard" } else { view };
    DisplayView::new(
        view,
        scene.string("view_settings.look"),
        scene.float("view_settings.exposure"),
        scene.float("view_settings.gamma"),
    )
    .or_else(|error| {
        refuse(
            format!("the scene's view settings: {error}"),
            &format!(
                "Set the scene's view transform to one of {}",
                DisplayView::VIEWS.join(", ")
            ),
        )
    })
}

/// The image's pixels as the destination's colour space wants them.
/// `associated` colour is divided by its alpha before the view, as Blender
/// treats a float buffer.
pub(crate) fn colour_managed(
    scene: ba_blend::Value<'_>,
    name: &str,
    mut pixels: ImagePixels,
    linear_source: bool,
    associated: bool,
    data: bool,
    format: &str,
) -> Result<ImagePixels, CommandError> {
    if data {
        return Ok(pixels);
    }
    // Scene-linear first: that is what an EXR holds and what a view starts from.
    if !linear_source {
        for pixel in pixels.rgba.as_chunks_mut::<4>().0 {
            for channel in &mut pixel[..3] {
                *channel = srgb_decode(*channel);
            }
        }
    }
    if format == "OPEN_EXR" {
        return Ok(pixels);
    }
    display_view(scene, name)?.apply_rgba(&mut pixels.rgba, associated);
    for pixel in pixels.rgba.as_chunks_mut::<4>().0 {
        for channel in &mut pixel[..3] {
            // An overflowing highlight is white, not a hole.
            *channel = if channel.is_nan() {
                0.
            } else {
                channel.clamp(0., 1.)
            };
        }
    }
    Ok(pixels)
}
pub(crate) fn encode_as_render(
    scene:ba_blend::Value<'_>,
    name:&str,
    pixels:ImagePixels,
    linear:bool,
    associated:bool,
    data:bool,
    format:&str,
    quality:Option<u8>,
)->Result<Vec<u8>,CommandError>{
    let fail=|e:String|failed(format!("Cannot save image '{name}': {e}"));
    let mut pixels=colour_managed(scene,name,pixels,linear,associated,data,format)?;
    let settings=output_settings(scene);
    if format!="OPEN_EXR"&&(format=="JPEG"||settings.channels!=Channels::Rgba){
        for pixel in pixels.rgba.as_chunks_mut::<4>().0{
            let alpha=pixel[3].clamp(0.,1.);
            if !data{for channel in &mut pixel[..3]{*channel*=alpha;}}
            pixel[3]=1.;
        }
    }
    match format{
        "OPEN_EXR"=>encode_exr(&pixels,if scene.int("r.im_format.depth")==16 {16} else {32}).map_err(fail),
        "TIFF"=>encode_tiff_pixels(&pixels,settings.depth,settings.channels).map_err(fail),
        "PNG"=>encode_png_pixels(&pixels,settings.depth,settings.channels,true,png_level(scene.int("r.im_format.compress"))).map_err(fail),
        "JPEG"=>encode_jpeg_pixels(&pixels,quality.unwrap_or(settings.quality),
            if settings.channels==Channels::Gray {Channels::Gray}else{Channels::Rgb}).map_err(fail),
        _=>pixels.encoded(format).map_err(|e|fail(e.message)),
    }
}
/// The image's stored pixels and whether they are scene-linear. A file the
/// image only names is read through the host.
fn stored_pixels(
    ctx: &NativeContext<'_>,
    image: ba_core::dom::Handle,
) -> Result<(ImagePixels, bool), CommandError> {
    let linear =
        |bytes: &[u8]| matches!(image::guess_format(bytes), Ok(image::ImageFormat::OpenExr));
    if let Some(bytes) = ctx.engine.image_packed_bytes(image)? {
        return Ok((decode(&bytes)?, linear(&bytes)));
    }
    let stored = ctx.engine.image_filepath(image)?;
    let value = ctx.engine.value(image)?;
    // IMA_SRC_GENERATED with a size is a fill colour; without a path there is
    // no file either. Everything else is a file, and files are the host's.
    let filled = value.int("source") == 4 && value.int("gen_x") > 0 && value.int("gen_y") > 0;
    if stored.is_empty() || filled {
        return Ok((ctx.engine.image_pixels(image)?, false));
    }
    // IMA_SRC_SEQUENCE and IMA_SRC_MOVIE name a frame the scene picks.
    if matches!(value.int("source"), 2 | 3) {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "an image sequence or movie has no single frame to save",
        ));
    }
    // `//` is relative to the file that owns the image: its library when it
    // is linked, the document otherwise.
    let document = ctx.engine.file_path();
    let owner = match value.follow("id.lib") {
        Some(library) => {
            let path = if library.field("filepath").is_some() {
                library.string("filepath")
            } else {
                library.string("name")
            };
            ba_blend::linked::resolve_library_path(Some(&document), path)
        }
        None => document,
    };
    // Any other path is the host's to place.
    let file = if stored.starts_with("//") {
        if owner.is_empty() || owner.starts_with("//") {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                format!("'{stored}' is relative to a document that has no path"),
            ));
        }
        ba_blend::linked::resolve_library_path(Some(&owner), &stored)
    } else {
        stored
    };
    let bytes = ctx.files.read(&ctx.files.source(Path::new(&file))?)?;
    Ok((decode(&bytes)?, linear(&bytes)))
}

/// image.save: an Image's pixels written to a file.
pub fn save(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    let started = Instant::now();
    let hint = "Pass the image's name and the file to write, e.g. {\"image\": \"AtlasBake\", \"path\": \"/tmp/atlas.png\"}.";
    let name = required_name(params, "image", hint)?;
    let raw_path = required_text(params, "path", hint)?;
    let given = ctx.files.locate(Path::new(raw_path))?;
    if given.is_dir() {
        return Err(invalid(
            format!("Image save path is a directory: '{}'", given.display()),
            "Pass a file path including a supported extension, e.g. /tmp/atlas.png.",
        ));
    }
    let format = format_from_path(&given).ok_or_else(|| {
        invalid(
            format!(
                "Cannot tell the image format from '{}': the path must end in one of {EXTENSIONS}",
                given.display()
            ),
            "Use one of those extensions; the format follows from it.",
        )
    })?;
    let depth = raw_depth(params, format)?;
    let path = ctx.files.destination(Path::new(raw_path))?;
    let image = ctx.engine.find(Kind::Image, name).map_err(|_| {
        CommandError::new(ErrorCode::NotFound, format!("Image '{name}' not found"))
            .with_hint("Pass the exact name of an image in bpy.data.images (D.images in a script).")
    })?;
    let value = ctx.engine.value(image)?;
    // IMA_SRC_TILED: a UDIM set has one buffer per tile.
    if depth.is_some() && value.int("source") == 6 {
        return Err(failed(format!(
            "Cannot save raw image '{name}': Image.pixels exposes only one UDIM tile"
        )));
    }
    let space = value.string("colorspace_settings.name");
    let data = matches!(space, "Non-Color" | "Raw");
    let linear_space = space.starts_with("Linear");
    let (pixels, linear_file) = stored_pixels(ctx, image).map_err(|e| {
        CommandError::new(
            ErrorCode::InvalidState,
            format!("Image '{name}' has no pixels to save: {}", e.message),
        )
        .with_hint("The image has no pixels yet: bake into it, set Image.pixels, or load a file into it first.")
    })?;
    let linear_source = linear_space || linear_file;
    let fail = |e: String| failed(format!("Cannot save image '{name}': {e}"));
    let bytes = match depth {
        Some(depth) if format == "PNG" => encode_png(&pixels, depth).map_err(fail)?,
        Some(depth) => encode_exr(&pixels, depth).map_err(fail)?,
        None => encode_as_render(
            ctx.engine.value(ctx.engine.active_scene()?)?,name,pixels,linear_source,
            linear_file,data,format,None,
        )?,
    };
    let len = bytes.len();
    ctx.files
        .publish(vec![Output::bytes(path.clone(), bytes)])?;
    Ok(json!({
        "path": path.to_string_lossy(),
        "format": format,
        "bytes": len,
        "elapsed_ms": elapsed_ms(started),
    }))
}

pub fn stats(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    measure(ctx, params, false)
}

pub fn diff(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    measure(ctx, params, true)
}

pub fn resize(ctx: &mut NativeContext<'_>, p: &Value) -> Result<Value, CommandError> {
    let fail = |s: String| invalid(s, "See ba describe image.resize.");
    let raw_in = p["path"]
        .as_str()
        .ok_or_else(|| fail("Expected input path".into()))?;
    let raw_out = p["out"]
        .as_str()
        .ok_or_else(|| fail("Expected output path 'out'".into()))?;
    let layer = match &p["layer"] {
        Value::Null => None,
        Value::String(s) if !s.is_empty() => Some(s.as_str()),
        _ => return Err(fail("layer expects a non-empty string".into())),
    };
    let u32_opt = |key: &str| -> Result<Option<u32>, CommandError> {
        match &p[key] {
            Value::Null => Ok(None),
            v => v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| fail(format!("{key} expects a positive integer"))),
        }
    };
    let model = p["model"].as_bool().unwrap_or(false);
    let max_edge = u32_opt("max_edge")?;
    let width = u32_opt("width")?;
    let height = u32_opt("height")?;
    let modes = usize::from(model)
        + usize::from(max_edge.is_some())
        + usize::from(width.is_some() || height.is_some());
    if modes != 1 {
        return Err(fail(
            "Pass exactly one of model:true, max_edge, or width + height".into(),
        ));
    }
    let target = if model {
        ba_imaging::ResizeTarget::Model
    } else if let Some(edge) = max_edge {
        ba_imaging::ResizeTarget::MaxEdge(edge)
    } else {
        match (width, height) {
            (Some(w), Some(h)) => ba_imaging::ResizeTarget::Exact { width: w, height: h },
            _ => return Err(fail("Pass both width and height together".into())),
        }
    };
    let src = ctx.files.source(Path::new(raw_in))?;
    let dst = ctx.files.destination(Path::new(raw_out))?;
    let input_bytes = ctx.files.read(&src)?;
    let resized = ba_imaging::resize_image_bytes(&src, &input_bytes, &dst, target, layer)
        .map_err(fail)?;
    let len = resized.bytes.len();
    ctx.files
        .publish(vec![Output::bytes(dst.clone(), resized.bytes)])?;
    Ok(json!({
        "path": dst.to_string_lossy(),
        "width": resized.width,
        "height": resized.height,
        "source_width": resized.source_width,
        "source_height": resized.source_height,
        "mime": resized.mime,
        "bytes": len,
        "quality": resized.quality,
    }))
}

/// Every directory is resolved before a glob expands, and each match is read
/// through the host's file authority.
fn measure(ctx: &mut NativeContext<'_>, p: &Value, diff: bool) -> Result<Value, CommandError> {
    let fail = |s: String| invalid(s, "See ba describe image.stats or image.diff.");
    let files = &*ctx.files;
    let crop = match &p["box"] {
        Value::Null => Default::default(),
        Value::String(s) => s.parse().map_err(fail)?,
        Value::Array(v) => v
            .iter()
            .map(|n| n.as_f64().unwrap_or(f64::NAN).to_string())
            .collect::<Vec<_>>()
            .join(",")
            .parse()
            .map_err(fail)?,
        _ => return Err(fail("Invalid box".into())),
    };
    let layer = match &p["layer"] {
        Value::Null => None,
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => return Err(fail("layer expects a non-empty string".into())),
    };
    let options = StatsOptions {
        crop,
        luma_above: p["luma_above"].as_f64(),
        luma_below: p["luma_below"].as_f64(),
        mask: p["mask"]
            .as_str()
            .map(str::parse)
            .transpose()
            .map_err(fail)?,
        layer,
    };
    let threshold = p["threshold"].as_f64().unwrap_or_default() as u8;
    let batch = p.get("sequence").is_some() || p.get("paths").is_some();
    let mut paths = Vec::new();
    let mut add = |raw: &Value| -> Result<(), CommandError> {
        let raw = raw
            .as_str()
            .ok_or_else(|| fail("Expected image path".into()))?;
        let path = files.source(Path::new(raw))?;
        if batch {
            let matches = ba_imaging::sequence::expand_checked(
                path.to_str().ok_or_else(|| fail("Invalid path".into()))?,
                |dir| files.source(dir).map(|_| ()).map_err(|e| e.message),
            )
            .map_err(fail)?;
            paths.extend(matches);
        } else {
            paths.push(path);
        }
        Ok(())
    };
    if diff {
        if batch {
            if p.get("a").is_some() || p.get("b").is_some() {
                return Err(fail("Pass either a and b, or sequence".into()));
            }
            add(&p["sequence"])?;
        } else {
            add(&p["a"])?;
            add(&p["b"])?;
        }
        if paths.len() < 2 {
            return Err(fail("sequence needs at least two images".into()));
        }
    } else if let Some(list) = p["paths"].as_array() {
        for path in list {
            add(path)?;
        }
    } else {
        add(&p["path"])?;
    }
    let mut out = Vec::new();
    let mut previous: Option<DiffFrame> = None;
    for (i, path) in paths.iter().enumerate() {
        let data = files.read(path).map_err(|e| fail(e.message))?;
        let mut row = if diff {
            let frame = DiffFrame::from_bytes_layer(path, &data, options.layer.as_deref())
                .map_err(fail)?;
            let Some(last) = previous.replace(frame) else {
                continue;
            };
            let result = last
                .compare(previous.as_ref().unwrap(), crop, threshold)
                .map_err(fail)?;
            let mut row = json!(result);
            row["a"] = json!(paths[i - 1].to_string_lossy());
            row["b"] = json!(path.to_string_lossy());
            row
        } else {
            let mut row = json!(stats_bytes(path, &data, &options).map_err(fail)?);
            row["path"] = json!(path.to_string_lossy());
            row
        };
        row["space"] = json!("srgb8");
        out.push(row);
    }
    if batch {
        Ok(json!({"results": out}))
    } else {
        out.pop().ok_or_else(|| fail("No image".into()))
    }
}
