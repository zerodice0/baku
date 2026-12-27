use super::*;
use crate::native_assets_ops::files::{FileHost, Output};
use exr::prelude::{Blocks, Compression, Encoding, Image, LineOrder, SpecificChannels, WritableImage, f16};
use ba_core::blend_bridge::ocean_simulation::{Ocean, eigen};
use crate::native_script_ops::ops::physics_cache::jobs;
use std::path::{Path, PathBuf};

fn encode(n: usize, pixel: impl Fn(usize) -> [f32; 3] + Sync) -> Rna<Vec<u8>> {
    let channels = SpecificChannels::rgba(|at: exr::math::Vec2<usize>| {
        let [r, g, b] = pixel(at.0 * n + (n - 1 - at.1)).map(f16::from_f32);
        (r, g, b, f16::ONE)
    });
    let encoding = Encoding { compression: Compression::ZIP16, blocks: Blocks::ScanLines, line_order: LineOrder::Increasing };
    let image = Image::from_encoded_channels((n, n), encoding, channels);
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write().to_buffered(&mut bytes).map_err(|err| ShimError::invalid(err.to_string()))?;
    Ok(bytes.into_inner())
}

pub(super) fn bake(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    const OP: &str = "object.ocean_bake";
    if r.engine.session_job_running(OP) { return Err(ShimError::value("An Ocean bake job is already running")); }
    let object = require_active(&r.engine, t)?;
    let Some(modifier) = named_modifier(&r.engine, a, t, object, "OceanModifierData")? else { return Ok("CANCELLED"); };
    if flag(a, "free", false)? {
        r.engine.object_ocean_cached(modifier, false)?;
        return Ok("FINISHED");
    }
    let row = r.engine.value(modifier)?;
    let (first, last) = (row.int("bakestart") as i32, row.int("bakeend") as i32);
    let resolution = row.int("resolution");
    let Some(n) = usize::try_from(resolution).ok().filter(|&r| (1..=1024).contains(&r)).map(|r| r * r) else { return Err(ShimError::range("Ocean bake resolution")); };
    if (n as u64).saturating_mul(n as u64).saturating_mul(64) > r.max_heap_bytes {
        return Err(ShimError::range("Ocean FFT exceeds this program's memory budget"));
    }
    let spatial = row.int("spatial_size") as f32;
    if spatial <= 0.0 || first > last { return Ok("CANCELLED"); }
    let times = r.engine.object_ocean_times(object, modifier, first, last)?;
    let path = crate::expand_path(row.string("cachepath"), &r.engine.file_path()).map_err(|err| ShimError::invalid(err.message))?;
    let (coverage, fade) = (row.float("foam_coverage"), row.float("foam_fade"));
    let flags = row.int("flag");
    let sequence = Sequence { first, last, times, n, flags, coverage, fade, path: PathBuf::from(path) };
    if jobs::interactive(r, t) {
        let file = r.engine.document_arc();
        let revision = r.engine.authored_rev();
        let jail = r.jail.clone();
        let count = (last - first + 1) as f32;
        return jobs::start(r.engine, OP, move |control| {
            let row = file.get(modifier.old()).ok_or_else(|| ShimError::missing("Ocean modifier"))?;
            sequence.frames(Ocean::from_modifier(row, n), || control.cancelled(),
                |path, data| jobs::write(&jail, OP, path, &data),
                |frame| control.set_progress((frame - first + 1) as f32 / count))
        }, move |completed, engine| {
            if engine.authored_rev() != revision { return Err(ShimError::value("Ocean bake inputs changed while the job was running")); }
            if completed != 0 { engine.object_ocean_cached(modifier, true)?; }
            Ok(())
        });
    }
    let ocean = Ocean::from_modifier(row, n);
    let mut files = crate::handlers::assets::SessionFiles::new(crate::handlers::assets::Journal::Run(r.commands.files()), Some(&r.jail));
    let mut outputs = Vec::new();
    let mut file_bytes = 0usize;
    let count = sequence.frames(ocean, || r.budget.spent() || r.cancel.as_ref().is_some_and(|check| check()), |path, data| {
        file_bytes = file_bytes.saturating_add(data.len());
        if file_bytes > 512 << 20 { return Err(ShimError::range("Ocean cache output exceeds the file journal limit")); }
        let dest = files.destination(path).map_err(|err| ShimError::invalid(err.message))?;
        outputs.push(Output::bytes(dest, data));
        Ok(())
    }, |_| {})?;
    if count != (last - first + 1) as usize { return Err(ShimError::invalid("Ocean bake cancelled")); }
    files.publish(outputs).map_err(|err| ShimError::invalid(err.message))?;
    r.engine.object_ocean_cached(modifier, true)?;
    Ok("FINISHED")
}

struct Sequence {
    first: i32,
    last: i32,
    times: Vec<f32>,
    n: usize,
    flags: i64,
    coverage: f32,
    fade: f32,
    path: PathBuf,
}

impl Sequence {
    fn frames(self, mut ocean: Ocean, mut cancelled: impl FnMut() -> bool,
        mut write: impl FnMut(&Path, Vec<u8>) -> Rna<()>, mut progress: impl FnMut(i32),
    ) -> Rna<usize> {
        let Self { first, last, times, n, flags, coverage, fade, path } = self;
        let (foam, normals, spray) = (flags & 1 != 0, flags & 2 != 0, flags & 5 == 5);
        let mut previous = if foam { vec![0.0f32; n * n] } else { Vec::new() };
        let mut pixels = vec![[0.0; 3]; n * n];
        let mut output = |prefix: &str, frame: i32, data: Vec<u8>| {
            let name = if frame < 0 { format!("{prefix}_{frame:05}.exr") } else { format!("{prefix}_{frame:04}.exr") };
            write(&path.join(name), data)
        };
        let mut count = 0;
        for (frame, time) in (first..=last).zip(times) {
            if cancelled() { break; }
            ocean.time(time);
            ocean.displacement(&mut pixels);
            output("disp", frame, encode(n, |i| pixels[i])?)?;
            if normals {
                ocean.normals(&mut pixels);
                output("normal", frame, encode(n, |i| pixels[i])?)?;
            }
            if foam {
                ocean.jacobian(&mut pixels);
                for (&p, previous) in pixels.iter().zip(&mut previous) {
                    let (value, plus, _) = eigen(p);
                    let prior = if *previous < 1.0 { *previous * *previous } else { *previous };
                    let e = if plus[2] < 0.0 { (1.0 + plus[2]).max(0.0) } else { 1.0 };
                    *previous = (prior * fade * (0.75 + 0.25 * e) + (-0.005 * value + coverage).clamp(0.0, 1.0)).min(1.0);
                }
                output("foam", frame, encode(n, |i| [previous[i]; 3])?)?;
                if spray {
                    output("spray", frame, encode(n, |i| eigen(pixels[i]).1)?)?;
                    output("spray_inverse", frame, encode(n, |i| eigen(pixels[i]).2)?)?;
                }
            }
            count += 1;
            progress(frame);
        }
        Ok(count)
    }
}
