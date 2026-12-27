use super::*;
use exr::prelude::{AnyChannel, AnyChannels, AttributeValue, FlatImage, FlatSamples, Layer, Text, WritableImage, f16, read_all_flat_layers_from_file};
use std::{collections::BTreeMap, fs, io::{BufRead, BufReader, BufWriter, Read, Write}, path::{Path, PathBuf}, process::Command, sync::atomic::{AtomicU64, Ordering}};

fn invalid(error: impl std::fmt::Display) -> ShimError { ShimError::invalid(error.to_string()) }

struct Staging(PathBuf);
impl Staging {
    fn next(path: &Path) -> Rna<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = path.parent().ok_or_else(|| ShimError::value("output has no directory"))?;
        fs::create_dir_all(parent).map_err(invalid)?;
        loop {
            let dir = parent.join(format!(".ba-exr-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(invalid(error)),
            }
        }
    }
    fn write(&self, image: FlatImage, dest: &Path) -> Rna<()> {
        let path = self.0.join("output.exr");
        image.write().to_file(&path).map_err(invalid)?;
        ba_protocol::platform::replace_file(&path,dest).map_err(invalid)
    }
}
impl Drop for Staging {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn channel_names(name: &str, multiview: bool) -> Option<(String, &str)> {
    let (stem, _) = name.rsplit_once('.')?;
    if multiview {
        let (stem, view) = stem.rsplit_once('.')?;
        let (layer, pass) = stem.rsplit_once('.')?;
        Some((format!("{layer}.{view}"), pass))
    } else {
        let (layer, pass) = stem.rsplit_once('.')?;
        Some((layer.to_owned(), pass))
    }
}

fn qualified_name(part: &Layer<AnyChannels<FlatSamples>>, channel: &Text) -> String {
    let channel = channel.to_string();
    let Some(name) = part.attributes.layer_name.as_ref().map(ToString::to_string) else { return channel; };
    if channel.as_bytes().iter().filter(|&&byte| byte == b'.').count() >= 2 { return channel; }
    if let Some(view) = part.attributes.view_name.as_ref().map(ToString::to_string) {
        let suffix = format!("-{view}");
        let name = name.strip_suffix(&suffix).unwrap_or(&name);
        format!("{name}.{view}.{channel}")
    } else { format!("{name}.{channel}") }
}

fn cast_like(values: impl Iterator<Item = f32>, channel: &FlatSamples) -> FlatSamples {
    match channel {
        FlatSamples::F16(_) => FlatSamples::F16(values.map(f16::from_f32).collect()),
        FlatSamples::F32(_) => FlatSamples::F32(values.collect()),
        FlatSamples::U32(_) => FlatSamples::U32(values.map(|value| value as u32).collect()),
    }
}

struct Count<'a> {
    total: f32,
    adaptive: Option<&'a FlatSamples>,
}
impl Count<'_> {
    fn at(&self, index: usize) -> f32 {
        self.total * self.adaptive.map_or(1., |a| a.value_by_flat_index(index).to_f32())
    }
}

fn samples(image: &FlatImage) -> Rna<BTreeMap<String, Count<'_>>> {
    let attributes = image.attributes.other.iter().chain(image.layer_data.iter().flat_map(|layer| layer.attributes.other.iter()));
    let metadata = attributes.filter_map(|(key, value)| {
        let name = key.to_string();
        let layer = name.strip_prefix("cycles.")?.strip_suffix(".samples")?;
        let value = match value {
            AttributeValue::Text(value) => value.to_string().parse::<u32>().ok()?,
            AttributeValue::I32(value) => u32::try_from(*value).ok()?,
            _ => return None,
        };
        Some((layer.to_owned(), value as f32))
    }).collect::<BTreeMap<_, _>>();
    let mut layers = BTreeMap::new();
    for (part,channel) in image.layer_data.iter().flat_map(|part| part.channel_data.list.iter().map(move |channel| (part,channel))) {
        let name = qualified_name(part,&channel.name);
        let (layer, pass) = channel_names(&name,multiview(image,part)).unwrap_or_else(|| {
            (metadata.keys().next().filter(|_| metadata.len() == 1).cloned().unwrap_or_default(), name.as_str())
        });
        let count: &mut Count<'_> = layers.entry(layer.clone()).or_insert_with(|| Count {
            total: if layer.is_empty() { 1. } else { metadata.get(&layer).copied().unwrap_or_default() }, adaptive: None,
        });
        if count.total <= 0. { return Err(ShimError::value(format!("No sample number specified for layer {layer}"))); }
        if pass == "Debug Sample Count" { count.adaptive = Some(&channel.sample_data); }
    }
    Ok(layers)
}

fn multiview(image: &FlatImage, layer: &Layer<AnyChannels<FlatSamples>>) -> bool {
    layer.attributes.view_name.is_some() || layer.attributes.multi_view_names.as_ref().is_some_and(|names| names.len() >= 2)
        || layer.attributes.other.iter().chain(&image.attributes.other).any(|(key, value)| {
        key.eq("multiView") && matches!(value, AttributeValue::TextVector(list) if list.len() >= 2)
    })
}

type FlatLayer = Layer<AnyChannels<FlatSamples>>;

fn same_part(a: &FlatLayer,b: &FlatLayer) -> bool {
    // Cycles merges the local sample arrays, retaining the first input's window.
    a.size == b.size && a.attributes.layer_name == b.attributes.layer_name
        && a.attributes.view_name == b.attributes.view_name
}

fn flatten_parts(mut image: FlatImage) -> Rna<FlatImage> {
    let first = image.layer_data.first().ok_or_else(|| ShimError::value("Empty EXR parts"))?;
    let (size,origin,encoding) = (first.size,first.attributes.layer_position,first.encoding);
    if image.layer_data.iter().any(|part| part.size != size) {
        return Err(ShimError::value("EXR parts with different sample dimensions cannot be flattened"));
    }
    let mut attrs = exr::prelude::LayerAttributes { layer_position:origin,..Default::default() };
    let mut channels = exr::prelude::SmallVec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut views = Vec::new();
    for mut part in std::mem::take(&mut image.layer_data) {
        if let Some(view) = &part.attributes.view_name
            && !views.contains(view) { views.push(view.clone()); }
        if let Some(names) = &part.attributes.multi_view_names {
            for name in names {
                if !views.contains(name) { views.push(name.clone()); }
            }
        }
        for (key,value) in &part.attributes.other {
            image.attributes.other.entry(key.clone()).or_insert_with(|| value.clone());
        }
        let names: Vec<_> = part.channel_data.list.iter().map(|channel| qualified_name(&part,&channel.name)).collect();
        for (mut channel,name) in part.channel_data.list.drain(..).zip(names) {
            if !seen.insert(name.clone()) {
                return Err(ShimError::value(format!("Ambiguous EXR channel {name} across parts")));
            }
            channel.name = Text::from(name.as_str());
            channels.push(channel);
        }
    }
    if views.len() >= 2 { attrs.multi_view_names = Some(views.into_iter().collect()); }
    image.layer_data.push(Layer::new(size,attrs,encoding,AnyChannels::sort(channels)));
    Ok(image)
}

fn merge_exr(a: &Path, b: &Path, dest: &Path) -> Rna<()> {
    let mut source = [read_all_flat_layers_from_file(a).map_err(invalid)?,read_all_flat_layers_from_file(b).map_err(invalid)?];
    if source[0].layer_data.len() != source[1].layer_data.len()
        || source[0].layer_data.iter().any(|a| !source[1].layer_data.iter().any(|b| same_part(a,b)))
    {
        let [a,b] = source;
        source = [flatten_parts(a)?,flatten_parts(b)?];
    }
    let mut result = exr::prelude::Image::new(source[0].attributes.clone(), exr::prelude::SmallVec::new());
    let counts = [samples(&source[0])?, samples(&source[1])?];
    let mut matches = vec![false; source[1].layer_data.len()];
    for a in &source[0].layer_data {
        let matches_part = |(i,b): &(usize,&FlatLayer)| !matches[*i] && same_part(a,b);
        let Some((i,b)) = source[1].layer_data.iter().enumerate().find(matches_part) else {
            return Err(ShimError::value("Images do not have matching size and data layout."));
        };
        matches[i] = true;
        let multiview = multiview(&source[0], a);
        let mut union: BTreeMap<String, [Option<&AnyChannel<FlatSamples>>; 2]> = BTreeMap::new();
        for (image, part) in [a, b].into_iter().enumerate() {
            for ch in &part.channel_data.list { union.entry(qualified_name(part,&ch.name)).or_default()[image] = Some(ch); }
        }
        let mut channels = exr::prelude::SmallVec::new();
        for (name, ch) in union {
            let first = ch[0].or(ch[1]).unwrap();
            let (layer, pass) = channel_names(&name, multiview).unwrap_or_else(|| {
                let keys = &counts[usize::from(ch[0].is_none())];
                (keys.keys().next().filter(|_| keys.len() == 1).cloned().unwrap_or_default(), name.as_str())
            });
            if matches!(pass, "Depth" | "IndexMA" | "IndexOB") || pass.starts_with("Crypto") {
                channels.push(first.clone());
                continue;
            }
            let sum = ["Debug BVH", "Debug Ray", "Debug Render Time"].iter().any(|prefix| pass.starts_with(prefix));
            let sample_pass = pass.starts_with("Debug Sample Count");
            let counts = counts.each_ref().map(|map| map.get(&layer));
            let len = first.sample_data.len();
            if ch.into_iter().flatten().any(|data| data.sample_data.len() != len || data.sampling != first.sampling)
                || counts.iter().flatten().any(|count| count.adaptive.is_some_and(|data| data.len() != len)) {
                return Err(ShimError::value("Incompatible EXR channel sampling"));
            }
            let nominal: f32 = counts.iter().flatten().map(|count| count.total).sum();
            let pixels = (0..len).map(|index| {
                let values = ch.map(|ch| ch.map_or(0., |ch| ch.sample_data.value_by_flat_index(index).to_f32()));
                if sum { return values[0] + values[1]; }
                let weights = counts.map(|count| count.map_or(0., |count| count.at(index)));
                let total = weights[0] + weights[1];
                if sample_pass { total / nominal } else if total > 0. {
                    values[0] * (weights[0] / total) + values[1] * (weights[1] / total)
                } else { 0. }
            });
            channels.push(AnyChannel {
                name: first.name.clone(),
                quantize_linearly: first.quantize_linearly,
                sampling: first.sampling,
                sample_data: cast_like(pixels, &first.sample_data),
            });
        }
        let mut attributes = a.attributes.clone();
        for name in counts[0].keys().chain(counts[1].keys()).filter(|name| !name.is_empty()) {
            let total = counts.iter().filter_map(|count| count.get(name)).map(|count| count.total).sum::<f32>();
            let key = Text::from(format!("cycles.{name}.samples").as_str());
            let value = AttributeValue::Text(Text::from(format!("{}", total as u32).as_str()));
            attributes.other.insert(key.clone(), value);
            result.attributes.other.remove(&key);
        }
        result.layer_data.push(Layer::new(a.size, attributes, a.encoding, AnyChannels::sort(channels)));
    }
    Staging::next(dest)?.write(result, dest)
}

pub(super) fn merge(run: &mut Run<'_>, k: &Map<String, Value>, _: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let names = [text(k, "input_filepath1")?, text(k, "input_filepath2")?, text(k, "output_filepath")?];
    if names.contains(&"") { return Ok("CANCELLED"); }
    let a = files::input(run, names[0])?;
    let b = files::input(run, names[1])?;
    let out = files::output(run, names[2])?;
    match merge_exr(&a, &b, &out) {
        Ok(()) => Ok("FINISHED"),
        Err(e) => { warnings.push(e.message); Ok("CANCELLED") }
    }
}

fn write_pfm(path: &Path, width: usize, height: usize, channels: [&FlatSamples; 3]) -> Rna<()> {
    let mut dst = BufWriter::new(fs::File::create(path).map_err(invalid)?);
    write!(dst, "PF\n{width} {height}\n-1\n").map_err(invalid)?;
    let mut row = vec![[0f32; 3]; width];
    for y in (0..height).rev() {
        for (x, pixel) in row.iter_mut().enumerate() {
            *pixel = channels.map(|c| f32::from_bits(c.value_by_flat_index(y * width + x).to_f32().to_bits().to_le()));
        }
        dst.write_all(bytemuck::cast_slice(&row)).map_err(invalid)?;
    }
    dst.flush().map_err(invalid)
}

fn read_pfm(path: &Path, width: usize, height: usize) -> Rna<Vec<[f32; 3]>> {
    let mut src = BufReader::new(fs::File::open(path).map_err(invalid)?);
    let mut line = String::new();
    src.read_line(&mut line).map_err(invalid)?;
    if line.trim() != "PF" { return Err(ShimError::value("OIDN did not return RGB PFM data")); }
    line.clear();
    src.read_line(&mut line).map_err(invalid)?;
    let mut dims = line.split_whitespace().map(|s| s.parse::<usize>().ok());
    if dims.next().flatten() != Some(width) || dims.next().flatten() != Some(height) { return Err(ShimError::value("OIDN returned a different image size")); }
    line.clear();
    src.read_line(&mut line).map_err(invalid)?;
    let scale: f32 = line.trim().parse().map_err(invalid)?;
    let mut image = vec![[0_f32; 3]; width * height];
    for row in image.chunks_exact_mut(width).rev() {
        src.read_exact(bytemuck::cast_slice_mut(row)).map_err(invalid)?;
        for value in row.as_flattened_mut() {
            let bits = value.to_bits();
            *value = f32::from_bits(if scale < 0. { u32::from_le(bits) } else { u32::from_be(bits) }) * scale.abs();
        }
    }
    Ok(image)
}

fn denoise_exr(src: &Path, dest: &Path, pass_mode: &str, quality: &str, prefilter: &str, device: &str) -> Rna<()> {
    let mut image = read_all_flat_layers_from_file(src).map_err(invalid)?;
    let work = Staging::next(dest)?;
    let mut channels = BTreeMap::new();
    for (part, layer) in image.layer_data.iter().enumerate() {
        for (slot, channel) in layer.channel_data.list.iter().enumerate() {
            if channels.insert(qualified_name(layer,&channel.name),(part,slot)).is_some() {
                return Err(ShimError::value("Duplicate EXR channel names across render parts"));
            }
        }
    }
    let quality = match quality { "FAST" => "fast", "BALANCED" => "balanced", _ => "high" };
    let execute = |args: &[(&str, &Path)], clean: bool, path: &Path| -> Rna<()> {
        let mut command = Command::new("oidnDenoise");
        command.args(["--device",device,"--quality",quality]);
        for &(option, source) in args { command.arg(option).arg(source); }
        if clean { command.arg("--clean_aux"); }
        let result = command.arg("-o").arg(path).output()
            .map_err(|e| ShimError::unsupported(format!("cannot run oidnDenoise: {e}")))?;
        if result.status.success() { Ok(()) } else {
            let message = if result.stderr.is_empty() { &result.stdout } else { &result.stderr };
            Err(invalid(String::from_utf8_lossy(message)))
        }
    };
    let mut count = 0;
    for (red, &(part, _)) in &channels {
        let Some((layer, suffix)) = red.rsplit_once(".Combined") else { continue; };
        let Some(suffix) = suffix.strip_suffix(".R") else { continue; };
        let find = |pass: &str, letters: [char;3]| {
            let get = |letter| channels.get(&format!("{layer}.{pass}{suffix}.{letter}")).copied();
            let [r,g,b] = letters;
            Some([get(r)?,get(g)?,get(b)?])
        };
        let Some(combined) = find("Combined", ['R','G','B']) else { continue; };
        let Some(noisy) = find("Noisy Image", ['R','G','B']) else { continue; };
        let albedo = if pass_mode != "RGB" {
            Some(find("Denoising Albedo", ['R','G','B']).ok_or_else(|| ShimError::value("Missing Denoising Albedo pass"))?)
        } else { None };
        let normal = if pass_mode == "RGB_ALBEDO_NORMAL" {
            Some(find("Denoising Normal", ['X','Y','Z']).ok_or_else(|| ShimError::value("Missing Denoising Normal pass"))?)
        } else { None };
        let reference = &image.layer_data[part];
        let [width,height] = [reference.size.width(),reference.size.height()];
        let origin = reference.attributes.layer_position;
        let size = reference.size;
        let pfm = [work.0.join("color.pfm"),work.0.join("albedo.pfm"),work.0.join("normal.pfm")];
        let inputs = [Some(noisy),albedo,normal];
        let options = ["--hdr","--alb","--nrm"];
        let mut args = Vec::new();
        let mut filtered = Vec::new();
        for (i, input) in inputs.into_iter().enumerate() {
            let Some(ids) = input else { continue; };
            if ids.iter().any(|&(part,channel)| {
                let layer = &image.layer_data[part];
                layer.size != size || layer.attributes.layer_position != origin || layer.channel_data.list[channel].sample_data.len() != width*height
            }) {
                return Err(ShimError::value("Denoising passes must use the same image window"));
            }
            write_pfm(&pfm[i],width,height,ids.map(|(p,c)| &image.layer_data[p].channel_data.list[c].sample_data))?;
            if i > 0 && prefilter == "ACCURATE" {
                let path = work.0.join(format!("aux-{i}.pfm"));
                execute(&[(options[i],&pfm[i])],false,&path)?;
                filtered.push((i,path));
            }
        }
        for (i, input) in inputs.into_iter().enumerate() {
            if input.is_some() {
                let path = filtered.iter().find(|(index,_)| *index == i).map_or(&pfm[i],|(_,path)| path);
                args.push((options[i],path.as_path()));
            }
        }
        let result = work.0.join("denoised.pfm");
        execute(&args,prefilter != "FAST",&result)?;
        let filtered = read_pfm(&result,width,height)?;
        for (component,(part,slot)) in combined.into_iter().enumerate() {
            let data = &mut image.layer_data[part].channel_data.list[slot].sample_data;
            *data = cast_like(filtered.iter().map(|pixel| pixel[component]),data);
        }
        count += 1;
    }
    if count == 0 { return Err(ShimError::value("No paired Combined and Noisy Image color passes found")); }
    work.write(image,dest)
}

fn temporal_denoise(paths: &[(PathBuf,PathBuf)], passes: &str, quality: &str, prefilter: &str) -> Rna<()> {
    let (_,first) = paths.first().ok_or_else(|| ShimError::value("No input file paths specified."))?;
    let worker = ba_core::cycles_live::discover_binary(Path::new("")).map_err(|_| invalid("Failed to create denoiser"))?;
    let staged = paths.iter().map(|(_,dest)| Staging::next(dest)).collect::<Rna<Vec<_>>>()?;
    let manifest = staged[0].0.join("manifest.json");
    let outputs: Vec<_> = staged.iter().map(|stage| stage.0.join("denoised.exr")).collect();
    let frames: Vec<_> = paths.iter().zip(&outputs).map(|((source,_),output)| (source,output)).collect();
    let file = fs::File::create(manifest.as_path()).map_err(invalid)?;
    serde_json::to_writer(file,&serde_json::json!({ "frames":frames,"passes":passes,"quality":quality,"prefilter":prefilter }))
        .map_err(invalid)?;
    let result = Command::new(worker).arg("--denoise-animation").arg(manifest)
        .stdin(std::process::Stdio::null()).output().map_err(invalid)?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let message = stderr.trim();
        return Err(invalid(if message.is_empty() { "Failed to create denoiser" } else { message }));
    }
    if outputs.iter().any(|output| !output.is_file()) {
        return Err(invalid(format!("Failed to write denoised animation at {}",first.display())));
    }
    for (output,(_,dest)) in outputs.iter().zip(paths) { ba_protocol::platform::replace_file(output,dest).map_err(invalid)?; }
    Ok(())
}

pub(super) fn denoise(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let source = text(k, "input_filepath")?;
    let destination = text(k, "output_filepath")?;
    let scene = t.scene(run.engine)?;
    let data = run.engine.value(scene)?;
    let mut paths = Vec::new();
    if !source.is_empty() {
        paths.push((files::input(run, source)?, files::output(run, if destination.is_empty() { source } else { destination })?));
    } else {
        let base = run.engine.get_json(scene, "render.filepath")?;
        let base = base.as_str().unwrap_or_default();
        let format = run.engine.get_json(scene, "render.image_settings.file_format")?;
        let extension = run.engine.get_json(scene, "render.use_file_extension")?;
        let suffix = files::image_suffix(format.as_str().unwrap_or("PNG"), extension.as_bool().unwrap_or(true));
        let dest = if destination.is_empty() { base } else { destination };
        for frame in data.int("r.sfra") as i32..=data.int("r.efra") as i32 {
            let source = files::input(run, &operator::output_name(base, Some(frame), suffix))?;
            if !source.is_file() {
                warnings.push(format!("Frame '{}' not found, animation must be complete", source.display()));
                return Ok("CANCELLED");
            }
            paths.push((source, files::output(run, &operator::output_name(dest, Some(frame), suffix))?));
        }
    }
    let setting = |path| run.engine.get_json(scene, path).ok().and_then(|v| v.as_str().map(str::to_owned));
    let passes = setting("cycles.denoising_input_passes");
    let quality = setting("cycles.denoising_quality");
    let prefilter = setting("cycles.denoising_prefilter");
    let passes = passes.as_deref().unwrap_or("RGB_ALBEDO_NORMAL");
    let quality = quality.as_deref().unwrap_or("HIGH");
    let prefilter = prefilter.as_deref().unwrap_or("ACCURATE");
    if setting("cycles.denoiser").as_deref() == Some("OPTIX") {
        temporal_denoise(&paths,passes,quality,prefilter)?;
        return Ok("FINISHED");
    }
    let gpu = run.engine.get_json(scene,"cycles.denoising_use_gpu").ok().and_then(|v| v.as_bool()).unwrap_or(false);
    for (src, out) in paths {
        if let Err(e) = denoise_exr(&src,&out,passes,quality,prefilter,if gpu { "default" } else { "cpu" }) {
            warnings.push(e.message);
            return Ok("CANCELLED");
        }
    }
    Ok("FINISHED")
}
