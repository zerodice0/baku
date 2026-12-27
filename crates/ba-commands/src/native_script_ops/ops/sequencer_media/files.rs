use super::*;
use std::{path::{Path,PathBuf},sync::Arc};

pub(super) fn err(err:impl std::fmt::Display)->ShimError{ShimError::value(err.to_string())}
pub(super) fn write(run:&mut Run<'_>,op:&str,path:&Path,bytes:&[u8])->Rna<()> {
    let path=path.to_str().ok_or_else(||ShimError::value("media path is not UTF-8"))?;
    let jail=Arc::clone(&run.jail);
    let files=run.commands.files();
    let mut tracked=None;
    let result=jail.write(op,path,bytes,&mut |full|{tracked=files.before_write(full)?;Ok(())});
    if let Some(key)=tracked{files.after_write(&key);}
    let path=result.map_err(err)?.to_string_lossy().into_owned();
    if !run.files.contains(&path){run.files.push(path);}
    Ok(())
}
pub(super) fn logical_path(e:&NativeEngine,raw:&str)->PathBuf {
    if let Some(rel)=raw.strip_prefix("//") {Path::new(&e.file_path()).parent().unwrap_or(Path::new("")).join(rel)}else{PathBuf::from(raw)}
}
pub(super) fn media_path(run:&Run<'_>,op:&str,raw:&str)->Rna<PathBuf>{
    let p=logical_path(run.engine,raw);
    run.jail.resolve(op,&p.to_string_lossy(),false).map_err(err)
}
fn main_sound(e:&NativeEngine,t:&Targets)->Rna<Option<Handle>>{
    let Some(strip)=active(e,t)?else{return Ok(None);};
    if e.value(strip)?.int("type")!=4{return Ok(None);}
    e.ptr(strip,"sound")
}
pub(super) fn sound_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    active(e,t).ok().flatten().and_then(|h|e.value(h).ok()).is_some_and(|v|v.int("type")==4)
}
pub(super) fn open<const MONO:bool>(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let file=operator_string(p,"filepath","")?;
    if file.is_empty(){return Ok(if t.invoked(){"INTERFACE"}else{CANCELLED});}
    let path=media_path(run,"sound.open",file)?;
    std::fs::File::open(&path).map_err(err)?;
    let name=path.file_name().and_then(|n|n.to_str()).unwrap_or("Sound");
    let raw=if file.starts_with("//"){file}else{path.to_str().ok_or_else(||ShimError::value("invalid sound path"))?};
    let button=t.member("button_pointer").zip(t.member_value("button_prop").and_then(Value::as_str));
    let sound=run.engine.vse_sound_open(name,raw,operator_bool(p,"mono",MONO)?,operator_bool(p,"cache",false)?,button.is_none())?;
    if let Some((h,prop))=button {
        run.engine.set_ptr(h,prop,Some(sound))?;
    }
    run.touched = true;
    Ok(FINISHED)
}
pub(super) fn pack(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=main_sound(run.engine,t)?else{return Ok(CANCELLED);};
    let s=run.engine.value(h)?;
    if s.ptr("packedfile")!=0{return Ok(CANCELLED);}
    let file=media_path(run,"sound.pack",s.string("filepath"))?;
    run.engine.vse_sound_pack(h,&std::fs::read(&file).map_err(err)?)?;
    Ok(FINISHED)
}
pub(super) fn unpack(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let name=operator_string(p,"id","")?;
    if name.is_empty(){
        return Ok(if t.invoked()&&main_sound(run.engine,t)?.and_then(|h|run.engine.value(h).ok()).is_some_and(|s|s.ptr("packedfile")!=0){"INTERFACE"}else{CANCELLED});
    }
    let Ok(h)=run.engine.find(Kind::Sound,name) else{return Ok(CANCELLED);};
    let s=run.engine.value(h)?;
    let Some(bytes)=ba_core::dom::vse::packed_sound_bytes(s) else{return Ok(CANCELLED);};
    let method=choice(p,"method","USE_LOCAL",&["USE_LOCAL","WRITE_LOCAL","USE_ORIGINAL","WRITE_ORIGINAL","REMOVE"])?;
    if method=="REMOVE"{run.engine.vse_sound_unpack(h,None)?;return Ok(FINISHED);}
    let original=s.string("filepath").to_owned();
    let local=Path::new(&original).file_name().and_then(|x|x.to_str()).unwrap_or(name);
    let next=if method.ends_with("LOCAL"){format!("//sounds/{local}")}else{original};
    let output=logical_path(run.engine,&next);
    let confined=run.jail.resolve("sound.unpack",&output.to_string_lossy(),true).map_err(err)?;
    if method.starts_with("WRITE")||!confined.is_file(){let bytes=bytes.to_vec();write(run,"sound.unpack",&output,&bytes)?;}
    run.engine.vse_sound_unpack(h,Some(&next))?;
    Ok(FINISHED)
}
pub(super) fn flags(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    e.vse_audio_animation_flags(t.scene(e)?)?;Ok(FINISHED)
}
pub(super) fn bake(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,w:&mut Vec<String>)->Rna<&'static str>{
    let sc=t.scene(e)?;
    flags(e,p,t,w)?;
    crate::handlers::render::vse::sound::bake_animation(e,sc).map_err(err)?;
    Ok(FINISHED)
}
pub(super) fn mixdown(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let raw=operator_string(p,"filepath","")?;
    if raw.is_empty(){return Ok(if t.invoked(){"INTERFACE"}else{CANCELLED});}
    let path=logical_path(run.engine,raw);
    run.jail.resolve("sound.mixdown",&path.to_string_lossy(),true).map_err(err)?;
    let scene=t.scene(run.engine)?;
    run.engine.vse_audio_animation_flags(scene)?;
    let s=run.engine.value(scene)?;
    let first=s.int("r.sfra") as i32;
    let last=s.int("r.efra") as i32;
    let fps=fps(s);
    let rate=operator_int(p,"mixrate",48000)?.clamp(8000,192000);
    let count=i64::from(last)-i64::from(first)+1;
    if count<=0{return Err(ShimError::range("invalid scene range"));}
    let frames=(count as f64*f64::from(rate)/fps).floor() as usize;
    let layout=choice(p,"channels","STEREO",&["MONO","STEREO","STEREO_LFE","SURROUND4","SURROUND5","SURROUND51","SURROUND61","SURROUND71"])?;
    let ch=match layout{"MONO"=>1,"STEREO"=>2,"STEREO_LFE"=>3,"SURROUND4"=>4,"SURROUND5"=>5,"SURROUND51"=>6,"SURROUND61"=>7,_=>8};
    let jail=Arc::clone(&run.jail);
    let accuracy=operator_int(p,"accuracy",1024)?.clamp(1,16777216) as usize;
    let rendered=crate::handlers::render::vse::sound::scene_mixdown(run.engine,scene,first,last,frames,rate,ch,accuracy,&|path|jail.resolve("sound.mixdown",&path.to_string_lossy(),false).map_err(anyhow::Error::msg)).map_err(err)?;
    let split=operator_bool(p,"split_channels",false)?;
    let container=choice(p,"container","FLAC",&["AAC","AC3","FLAC","MATROSKA","MP2","MP3","OGG","WAV"])?;
    let codec=choice(p,"codec","FLAC",&["AAC","AC3","FLAC","MP2","MP3","PCM","VORBIS"])?;
    let format=choice(p,"format","S16",&["U8","S16","S24","S32","F32","F64"])?;
    let cfg=ba_edit::codec::MixdownFormat{container,codec,sample_format:format,rate,channels:if split{1}else{ch as i32},accuracy,bitrate:i64::from(operator_int(p,"bitrate",192)?.clamp(32,512))*1000};
    if split {
        let name = path.file_name().and_then(|s|s.to_str()).ok_or_else(|| ShimError::value("missing sound output filename"))?;
        let (stem, extension) = name.split_at(name.rfind('.').unwrap_or(name.len()));
        let mut pcm = Vec::with_capacity(frames);
        for channel in 0..ch {
            let target = path.with_file_name(format!("{stem}_{}{extension}", channel+1));
            pcm.clear();
            pcm.extend(rendered.chunks_exact(ch).map(|row|row[channel]));
            let bytes=write_mixdown(&pcm,&cfg)?;
            write(run,"sound.mixdown",&target,&bytes)?;
        }
    }else{
        let bytes=write_mixdown(&rendered,&cfg)?;
        write(run,"sound.mixdown",&path,&bytes)?;
    }
    Ok(FINISHED)
}

/// Audaspace tries its FFmpeg writer and then libsndfile, which takes only the container for
/// FLAC and WAV.
fn write_mixdown(pcm:&[f32],cfg:&ba_edit::codec::MixdownFormat<'_>)->Rna<Vec<u8>>{
    ba_edit::codec::encode_mixdown(pcm,cfg).or_else(|error|{
        let codec=match cfg.container{"FLAC"=>"FLAC","WAV"=>"PCM",_=>return Err(error)};
        ba_edit::codec::encode_mixdown(pcm,&ba_edit::codec::MixdownFormat{
            container:cfg.container,codec,sample_format:cfg.sample_format,rate:cfg.rate,
            channels:cfg.channels,accuracy:cfg.accuracy,bitrate:cfg.bitrate,
        })
    }).map_err(|_|ShimError::value("The file couldn't be written with any installed writer."))
}

pub(super) fn subtitle_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e, t).ok().flatten().is_some_and(|h| e.value(h).is_ok_and(|s| s.int("type") == 41))
}

pub(super) fn export_subtitles(
    run: &mut Run<'_>, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    use std::fmt::Write;
    let raw = operator_string(p, "filepath", "")?;
    if raw.is_empty() { return Ok(if t.invoked() { "INTERFACE" } else { CANCELLED }); }
    let mut path = logical_path(run.engine, raw);
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("srt")) {
        let mut name = path.into_os_string();
        name.push(".srt");
        path = PathBuf::from(name);
    }
    let e = &*run.engine;
    let scene = e.value(scene(e, t)?)?;
    let rate = fps(scene);
    let start = scene.int("r.sfra") as i32;
    let displayed = e.value(parent(e, t)?)?;
    let muted = displayed.list("channels").filter(|c| c.int("flag") & 2 != 0)
        .map(|c| c.int("index")).collect::<std::collections::HashSet<_>>();
    let mut subtitles = e.collection_items(editor(e, t)?, "strips_all")?.into_iter()
        .filter_map(|h| e.value(h).ok())
        .filter(|v| v.int("type") == 41 && v.int("flag") & 32 == 0 && !muted.contains(&v.int("channel")))
        .filter_map(|v| {
            let [l, r] = bounds(v, rate);
            (r > start).then(|| (l, r, v.int("channel"), v.follow("effectdata").map_or("", |d| d.string("text_ptr"))))
        }).collect::<Vec<_>>();
    if subtitles.is_empty() { return Ok(CANCELLED); }
    subtitles.sort_by_key(|&(l, _, channel, _)| (l, channel));
    let stamp = |f: i32| {
        let time = (f64::from(f.saturating_sub(start).max(0)) / rate) as f32;
        let seconds = time as u32;
        let ms = ((time - seconds as f32) * 1000.).round() as u32;
        format!("{:02}:{:02}:{:02},{:03}", seconds / 3600, seconds / 60 % 60, seconds % 60, ms)
    };
    let mut out = String::new();
    for (i, (l, r, _, text)) in subtitles.into_iter().enumerate() {
        writeln!(out, "{}\n{} --> {}\n{}\n", i + 1, stamp(l), stamp(r), text).unwrap();
    }
    write(run, "sequencer.export_subtitles", &path, out.as_bytes())?;
    Ok(FINISHED)
}

pub(super) fn path_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    active(e,t).ok().flatten().and_then(|h|e.value(h).ok()).is_some_and(|s|matches!(s.int("type"),0|3|4))
}
pub(super) fn chosen_paths(p:&Map<String,Value>)->Rna<Vec<PathBuf>>{
    let dir=operator_string(p,"directory","")?;
    let paths=p.get("files").and_then(Value::as_array).into_iter().flatten().filter_map(|v|v.get("name")?.as_str()).map(|file|Path::new(dir).join(file)).collect::<Vec<_>>();
    let path=operator_string(p,"filepath","")?;
    Ok(if paths.is_empty()&&!path.is_empty(){vec![PathBuf::from(path)]}else{paths})
}
pub(in super::super) fn relative_to_blend(engine: &NativeEngine, path: &Path) -> Option<String> {
    let blend = engine.file_path();
    let base = Path::new(&blend).parent()?;
    if !base.is_absolute() || !path.is_absolute() { return None; }
    let mut a = base.components().peekable();
    let mut b = path.components().peekable();
    if a.peek() != b.peek() { return None; }
    while a.peek().is_some() && a.peek() == b.peek() { a.next(); b.next(); }
    let mut relative = PathBuf::new();
    for _ in a { relative.push(".."); }
    for part in b { relative.push(part.as_os_str()); }
    Some(format!("//{}", relative.to_str()?))
}

pub(in super::super) fn image_number(name: &str) -> Option<(&str, &str, i32, usize)> {
    let dot = name.rfind('.').unwrap_or(name.len());
    let end = name[..dot].bytes().rposition(|b| b.is_ascii_digit())? + 1;
    let start = name[..end].bytes().rposition(|b| !b.is_ascii_digit()).map_or(0, |i| i + 1);
    let frame = name[start..end].parse().ok()?;
    Some((&name[..start], &name[end..], frame, end - start))
}

fn image_sequence_names(files: &[PathBuf], detect: bool, placeholders: bool) -> Rna<Vec<String>> {
    let mut names = Vec::with_capacity(files.len());
    for path in files {
        let name = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| ShimError::value("missing image filename"))?;
        names.push(name);
    }
    if !detect { return Ok(names.into_iter().map(str::to_owned).collect()); }
    let mut out = Vec::with_capacity(names.len());
    let mut i = 0;
    while let Some(name) = names.get(i) {
        let Some((head, tail, first, width)) = image_number(name) else {
            out.push((*name).to_owned());
            i += 1;
            continue;
        };
        i += 1;
        let mut members = vec![(first, width)];
        while let Some((h, t, n, w)) = names.get(i).and_then(|name| image_number(name)) {
            if h != head || t != tail { break; }
            members.push((n, w));
            i += 1;
        }
        members.sort_by_key(|&(n, _)| n);
        let (first, width) = members[0];
        if placeholders {
            let last = members[members.len()-1].0;
            if i64::from(last) - i64::from(first) + out.len() as i64 >= 1_048_574 {
                return Err(ShimError::range("image sequence exceeds Blender strip limits"));
            }
            out.extend((first..=last).map(|n| format!("{head}{n:0width$}{tail}")));
        } else {
            out.extend(members.into_iter().map(|(n, _)| format!("{head}{n:0width$}{tail}")));
        }
    }
    Ok(out)
}

pub(super) fn change_path(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(run.engine,t)?else{return Ok(CANCELLED);};
    let files=chosen_paths(p)?;
    let Some(file)=files.first()else{return Ok(if t.invoked(){"INTERFACE"}else{CANCELLED});};
    let resolved=media_path(run,"sequencer.change_path",&file.to_string_lossy())?;
    let kind=run.engine.value(h)?.int("type");
    let fps=fps(run.engine.value(scene(run.engine,t)?)?);
    let path=if file.to_string_lossy().starts_with("//"){file}else{&resolved};
    match kind{
        0 => {
            let names = image_sequence_names(&files, operator_bool(p,"use_sequence_detection",true)?, operator_bool(p,"use_placeholders",false)?)?;
            let raw_dir = file.parent().unwrap_or(Path::new(""));
            let absolute_dir = media_path(run, "sequencer.change_path", &raw_dir.to_string_lossy())?;
            let relative = operator_bool(p,"relative_path",false)?;
            let dir = if relative {
                relative_to_blend(run.engine, &absolute_dir).unwrap_or_else(|| absolute_dir.to_string_lossy().into_owned())
            } else {
                absolute_dir.to_string_lossy().into_owned()
            };
            for name in &names {
                media_path(run, "sequencer.change_path", &absolute_dir.join(name).to_string_lossy())?;
            }
            let handles = bounds(run.engine.value(h)?, fps);
            let (_, dims, _) = super::super::super::rna::vse::media_metadata(&resolved, "IMAGE", fps)?;
            run.engine.vse_replace_images(h, &dir, &names.iter().map(String::as_str).collect::<Vec<_>>(), dims)?;
            run.engine.vse_handles(h, handles.map(|f| f as f32))?;
        },
        3=>{
            let (n,dims,rate)=super::super::super::rna::vse::media_metadata(&resolved,"MOVIE",fps)?;
            run.engine.set_json(h,"filepath",json!(path.to_string_lossy()))?;
            run.engine.vse_reload_metadata(h,n,dims,rate,true)?;
        },
        4=>{
            let Some(sound)=run.engine.ptr(h,"sound")?else{return Ok(CANCELLED);};
            run.engine.vse_sound_filepath(sound,&path.to_string_lossy())?;
        },
        _=>return Ok(CANCELLED),
    }
    Ok(FINISHED)
}
fn strip_path(e:&NativeEngine,h:Handle)->Rna<String>{
    let s=e.value(h)?;
    if let Some(sound)=s.follow("sound"){return Ok(sound.string("filepath").to_owned());}
    let Some(data)=s.follow("data")else{return Ok(String::new());};
    let Some(el)=data.follow("stripdata")else{return Ok(String::new());};
    Ok(Path::new(data.string("dirpath")).join(el.string("filename")).to_string_lossy().into_owned())
}
pub(super) fn reload(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,w:&mut Vec<String>)->Rna<&'static str>{
    let fps=fps(run.engine.value(scene(run.engine,t)?)?);
    let keep=!operator_bool(p,"adjust_length",false)?;
    for s in strips(run.engine,t)?.into_iter().filter(Strip::selected){
        let v=run.engine.value(s.h)?;
        let (kind,len)=match s.ty{
            0=>("IMAGE",v.follow("data").map_or(1,|v|v.int("stripdata_num")) as i32),3=>("MOVIE",0),4=>("SOUND",0),
            2=>{if let Some(c)=v.follow("scene"){let n=(c.int("r.efra")-c.int("r.sfra")+1) as i32;run.engine.vse_reload_metadata(s.h,n,[0;2],0.,keep)?;}continue;},_=>continue,
        };
        let path=strip_path(run.engine,s.h)?;
        if path.is_empty(){continue;}
        let resolved=media_path(run,"sequencer.reload",&path)?;
        match super::super::super::rna::vse::media_metadata(&resolved,kind,fps){
            Ok((n,dim,fps))=>run.engine.vse_reload_metadata(s.h,n.max(len),dim,fps,keep)?,
            Err(err)=>w.push(err.message),
        }
    }
    run.engine.reclaim_idle_caches();
    Ok(FINISHED)
}
pub(super) fn refresh(e:&mut NativeEngine,_:&Map<String,Value>,_:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    e.reclaim_idle_caches();Ok(FINISHED)
}
pub(super) fn scene_asset(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    if !t.invoked(){return Ok("PASS_THROUGH");}
    let relative=operator_string(p,"relative_asset_identifier","")?;
    let library=operator_string(p,"asset_library_identifier","")?;
    let kind=operator_string(p,"asset_library_type","LOCAL")?;
    let e=&mut *run.engine;
    let handle=if let Some(asset)=t.member("asset").filter(|&h|e.kind(h).is_ok_and(|k|k==Kind::Scene)){
        e.vse_scene_copy(asset, true)?
    }else if kind=="LOCAL" {
        let Ok(scene)=e.find(Kind::Scene,relative.strip_prefix("Scene/").unwrap_or(relative))else{return Ok(CANCELLED);};
        e.vse_scene_copy(scene, true)?
    }else{
        let Some((filepath,name))=relative.rsplit_once("/Scene/")else{return Ok(CANCELLED);};
        if filepath.is_empty()||name.is_empty(){return Ok(CANCELLED);}
        let combined=Path::new(library).join(filepath);
        let file=run.jail.resolve("sequencer.add_scene_strip_from_scene_asset",&combined.to_string_lossy(),false).map_err(err)?;
        let bytes=std::fs::read(&file).map_err(err)?;
        let blend=ba_blend::Blend::parse(&bytes).map_err(err)?;
        let Some(source)=blend.ids("SC").find(|v|v.id_name()==name)else{return Ok(CANCELLED);};
        e.load_ids(&blend,&file.to_string_lossy(),&[source.old()],ba_blend::linker::Mode::Append)?
            .into_iter().next().ok_or_else(||ShimError::missing("imported scene"))?
    };
    let label=e.value(handle)?.id_name().to_owned();
    timeline::add(e,p,t,"SCENE",&label,Some(handle),None,0)?;
    Ok(FINISHED)
}

pub(super) fn add_text(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let files=if p.get("files").and_then(Value::as_array).is_some_and(|a|!a.is_empty()){chosen_paths(p)?}else{vec![]};
    if files.is_empty(){
        // `filepath` only names the strip; its content is read for `files`.
        let name=Path::new(operator_string(p,"filepath","")?).file_name().and_then(|s|s.to_str()).unwrap_or("Text");
        timeline::add(run.engine,p,t,"TEXT",name,None,Some(operator_string(p,"text","")?),0)?;
    }else{
        let mut offset=0;
        for file in files{
            let name=file.file_name().and_then(|s|s.to_str()).unwrap_or("Text");
            let path=media_path(run,"sequencer.text_strip_add",&file.to_string_lossy())?;
            let text=std::fs::read_to_string(&path).map_err(err)?;
            let h=timeline::add(run.engine,p,t,"TEXT",name,None,Some(&text),offset)?;
            let v=run.engine.value(h)?;
            let range=bounds(v,fps(run.engine.value(scene(run.engine,t)?)?));
            offset+=range[1]-range[0];
        }
    }
    Ok(FINISHED)
}
fn resized_image_proxy(src:&image::DynamicImage,percent:u32,quality:u8,source:&str,target:&str)->Rna<Vec<u8>> {
    use image::GenericImageView;
    let (source_w, source_h) = src.dimensions();
    let (w, h) = ((source_w * percent / 100).max(1), (source_h * percent / 100).max(1));
    let step = |src, dst| ((u64::from(src) << 16) + u64::from(dst / 2)) / u64::from(dst);
    let step_x = step(source_w, w);
    let step_y = step(source_h, h);
    // ImBuf's fixed-point nearest sampler starts at the bottom-left pixel.
    let sample = |x, y| {
        let x = ((u64::from(x) * step_x) >> 16) as u32;
        let y = ((u64::from(h - 1 - y) * step_y) >> 16) as u32;
        (x.min(source_w - 1), source_h - 1 - y.min(source_h - 1))
    };
    let float=matches!(src.color(),image::ColorType::Rgb32F|image::ColorType::Rgba32F);
    let source=if source.is_empty(){if float{"Linear Rec.709"}else{"sRGB"}}else{source};
    let target=if target.is_empty(){"sRGB"}else{target};
    let transform=ba_imaging::view::ColorTransform::new(source,target).ok_or_else(||
        ShimError::value(format!("unsupported proxy color conversion from '{source}' to '{target}'")))?;
    if float {
        let scaled = image::Rgba32FImage::from_fn(w, h, |x, y| {
            let (x, y) = sample(x, y);
            let (rgb, a) = match src {
                image::DynamicImage::ImageRgba32F(im) => {
                    let [r, g, b, a] = im.get_pixel(x, y).0;
                    ([r, g, b], a)
                }
                image::DynamicImage::ImageRgb32F(im) => (im.get_pixel(x, y).0, 1.),
                _ => unreachable!("float source checked above"),
            };
            let [r, g, b] = transform.apply(rgb);
            image::Rgba([r, g, b, a])
        });
        use ba_imaging::exr_io::{ExrChannels, ExrCodec, ExrDepth, ExrOptions, ExrWindow, encode_exr_single};
        let window = ExrWindow::full(scaled.width(), scaled.height());
        let pixels = scaled.into_raw();
        encode_exr_single(pixels.as_chunks::<4>().0, ExrOptions {
            depth: ExrDepth::Half,
            channels: ExrChannels::Rgba,
            codec: ExrCodec::Dwaa,
            window,
        }).map_err(err)
    }else{
        let mut scaled = image::RgbImage::from_fn(w, h, |x, y| {
            let (x, y) = sample(x, y);
            let [r, g, b, _] = src.get_pixel(x, y).0;
            let [r, g, b] = transform.apply([r, g, b].map(|v| f32::from(v) / 255.))
                .map(|v| (v.clamp(0., 1.) * 255.).round() as i32);
            // JPEG's full-range BT.601 conversion; libjpeg rounds Y ties up
            // and Cb/Cr ties down to keep saturated primaries in range.
            image::Rgb([
                ((19595*r + 38470*g + 7471*b + 0x8000) >> 16) as u8,
                ((-11059*r - 21709*g + 32768*b + 0x807fff) >> 16) as u8,
                ((32768*r - 27439*g - 5329*b + 0x807fff) >> 16) as u8,
            ])
        });
        // The Rust encoder takes every other chroma sample. Place the
        // libjpeg 2x2 box averages there, including pixels duplicated by padding.
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let [rx, ry] = [(x + 1).min(w - 1), (y + 1).min(h - 1)];
                let a = scaled.get_pixel(x, y).0;
                let b = scaled.get_pixel(rx, y).0;
                let c = scaled.get_pixel(x, ry).0;
                let d = scaled.get_pixel(rx, ry).0;
                let bias = 1 + (x / 2) % 2;
                let mean = |i: usize| ((u32::from(a[i]) + u32::from(b[i]) + u32::from(c[i]) + u32::from(d[i]) + bias) / 4) as u8;
                let [cb, cr] = [mean(1), mean(2)];
                for yy in y..=ry {
                    for xx in x..=rx {
                        scaled.get_pixel_mut(xx, yy).0[1..].copy_from_slice(&[cb, cr]);
                    }
                }
            }
        }
        let width = u16::try_from(w).map_err(err)?;
        let height = u16::try_from(h).map_err(err)?;
        let mut bytes = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, quality);
        encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
        encoder.encode(scaled.as_raw(), width, height, jpeg_encoder::ColorType::Ycbcr).map_err(err)?;
        Ok(bytes)
    }
}

pub(super) fn rebuild_proxy(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let scene = scene(run.engine, t)?;
    let editor = editor(run.engine, t)?;
    let blend = PathBuf::from(run.engine.file_path());
    let doc = run.engine.document_arc();
    let context_scene = doc.get(scene.old()).ok_or_else(|| ShimError::missing("proxy scene"))?;
    let editor = doc.get(editor.old()).ok_or_else(|| ShimError::missing("proxy sequence editor"))?;
    let scene_space = context_scene.string("sequencer_colorspace_settings.name");
    let mut seen=std::collections::HashSet::new();
    for row in strips(run.engine,t)?.into_iter().filter(|r|r.selected()&&matches!(r.ty,0|3)&&r.flag&(1<<15)!=0){
        let s = doc.get(row.h.old()).ok_or_else(|| ShimError::missing("proxy strip"))?;
        let Some(data)=s.follow("data")else{continue;};
        let Some(proxy)=data.follow("proxy")else{continue;};
        let quality=proxy.int("quality").clamp(1,100) as u8;
        let sizes=proxy.int("build_size_flags");
        let skip=proxy.int("build_flags")&1!=0;
        let dir=logical_path(run.engine,data.string("dirpath"));
        if proxy.int("storage") & 2 != 0 { continue; }
        let storage=crate::handlers::render::vse::ProxyStorage::new(&blend,editor,proxy);
        let stream=s.int("streamindex");
        let source_space=data.string("colorspace_settings.name");
        let stereo = (row.ty == 0).then(|| crate::handlers::render::vse::stereo::PackedStereo::from_strip(context_scene, s)).flatten();
        for element in data.array("stripdata").take(data.int("stripdata_num").max(0) as usize) {
            let media=dir.join(element.string("filename"));
            let sources = crate::handlers::render::vse::individual_media_sources(context_scene, s, &media);
            let count = if stereo.is_some() { 2 } else { sources.as_ref().map_or(1, Vec::len) };
            let mut packed = None;
            for view in 0..count {
                let source = sources.as_ref().and_then(|items| items.get(view)).unwrap_or(&media);
                let input = match run.jail.resolve("sequencer.rebuild_proxy", &source.to_string_lossy(), false) {
                    Ok(input) => input,
                    Err(_) if view > 0 => continue,
                    Err(error) => return Err(err(error)),
                };
                let base = if row.ty == 0 { &media } else { source };
                let mut src=None;
                for (_,percent) in [25,50,75,100].into_iter().enumerate().filter(|(i,_)|sizes&(1<<i)!=0){
                    let Some(output)=storage.generated(base,row.ty,percent,stream,view)else{continue;};
                    if !seen.insert(output.clone()){continue;}
                    let confined=run.jail.resolve("sequencer.rebuild_proxy",&output.to_string_lossy(),true).map_err(err)?;
                    if skip&&confined.is_file(){continue;}
                    let bytes=if row.ty==0{
                        if src.is_none(){
                            let decode = || image::ImageReader::open(&input).map_err(err)?
                                .with_guessed_format().map_err(err)?.decode().map_err(err);
                            src = if let Some(stereo) = stereo {
                                if packed.is_none() { packed = Some(decode()?); }
                                Some(stereo.image(packed.as_ref().unwrap(), view)
                                    .ok_or_else(|| ShimError::value("invalid packed stereo proxy dimensions"))?)
                            } else { Some(decode()?) };
                        }
                        resized_image_proxy(src.as_ref().expect("decoded proxy source"),percent,quality,source_space,scene_space)?
                    }else{ba_edit::codec::encode_movie_proxy(&input,percent,quality,u32::try_from(stream).map_err(err)?).map_err(err)?};
                    write(run,"sequencer.rebuild_proxy",&output,&bytes)?;
                }
            }
        }
    }
    run.engine.reclaim_idle_caches();Ok(FINISHED)
}
