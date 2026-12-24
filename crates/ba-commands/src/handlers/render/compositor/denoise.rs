use std::io::{Read, Write};
use std::process::{Command, Stdio};

use super::pixels::{Data, frame_pixels};

pub(super) fn apply<'a>(a: &[Data<'a>], scene_quality: i64) -> Result<Data<'a>, String> {
    let source = a[0].realized();
    let Some((shape, color)) = source.plane() else { return Ok(source); };
    let hdr = a[3].scalar("HDR")? != 0.;
    let prefilter = a[4].scalar("Prefilter")? as u32;
    let quality = match a[5].scalar("Quality")? as u32 {
        0 => (scene_quality.clamp(0, 2) + 1) as u32,
        quality => quality,
    };
    let albedo = a[1].shape().is_some();
    let normal = albedo && a[2].shape().is_some();
    let flags = u32::from(hdr) | (u32::from(albedo) << 1) | (u32::from(normal) << 2);
    let worker = ba_core::cycles_live::discover_worker(&[]).map_err(|err| err.to_string())?;
    let mut child = Command::new(worker)
        .arg("--compositor-denoise")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|err| format!("could not start native denoiser: {err}"))?;
    let mut input = child.stdin.take().expect("piped denoiser input");
    let send = (|| -> std::io::Result<()> {
        let header = [shape.w as u32, shape.h as u32, flags, prefilter, quality];
        input.write_all(bytemuck::cast_slice(&header))?;
        input.write_all(bytemuck::cast_slice(color))?;
        for guide in &a[1..1 + usize::from(albedo) + usize::from(normal)] {
            if let Some((_, pixels)) = guide.plane().filter(|(s, _)| *s == shape) {
                input.write_all(bytemuck::cast_slice(pixels))?;
            } else {
                let guide = frame_pixels(shape, |x, y| guide.pixel(shape, x, y));
                input.write_all(bytemuck::cast_slice(&guide))?;
            }
        }
        Ok(())
    })();
    drop(input);
    let mut output = child.stdout.take().expect("piped denoiser output");
    let mut pixels = vec![[0.; 4]; color.len()];
    let receive = output.read_exact(bytemuck::cast_slice_mut(&mut pixels));
    drop(output);
    let result = child.wait_with_output().map_err(|err| format!("native denoiser: {err}"))?;
    if !result.status.success() {
        return Err(format!("native denoiser {}: {}", result.status, String::from_utf8_lossy(&result.stderr).trim()));
    }
    send.and(receive).map_err(|err| format!("native denoiser I/O: {err}"))?;
    Ok(Data::owned(shape, pixels))
}
