use super::*;
use std::{io::Write, process::{Child, Command, Stdio}};

#[derive(Clone, Copy)]
pub(super) struct Container {
    muxer: &'static str,
    extensions: &'static [&'static str],
    forced_codec: Option<&'static str>,
}

pub(super) fn container(code: i64) -> Option<Container> {
    let (muxer, extensions, forced_codec): (_, &[_], _) = match code {
        0 => ("mpeg", &[".mpg", ".mpeg"][..], Some("mpeg1video")),
        1 => ("dvd", &[".dvd", ".vob", ".mpg", ".mpeg"][..], Some("mpeg2video")),
        2 => ("mp4", &[".mp4", ".mpg", ".mpeg"][..], None),
        3 => ("avi", &[".avi"][..], None),
        4 => ("mov", &[".mov"][..], None),
        5 => ("dv", &[".dv"][..], Some("dvvideo")),
        6 => ("avi", &[".avi"][..], Some("libx264")),
        7 => ("avi", &[".avi"][..], Some("mpeg4")),
        8 => ("flv", &[".flv"][..], Some("flv")),
        9 => ("matroska", &[".mkv"][..], None),
        10 => ("ogg", &[".ogv", ".ogg"][..], Some("libtheora")),
        12 => ("webm", &[".webm"][..], None),
        13 => ("mp4", &[".mp4", ".mkv"][..], Some("libaom-av1")),
        _ => return None,
    };
    Some(Container { muxer, extensions, forced_codec })
}

pub(super) fn name(base: &str, range: [i32; 2], format: Container, add_extension: bool) -> String {
    if add_extension && format.extensions.iter().any(|ext| base.get(base.len().saturating_sub(ext.len())..)
        .is_some_and(|end| end.eq_ignore_ascii_case(ext))) { return base.to_owned(); }
    let mut out = super::substitute_frames(base, add_extension, |width| {
        let [a, b] = range.map(|frame| super::frame_number(frame, width));
        format!("{a}-{b}")
    });
    if add_extension { out.push_str(format.extensions[0]); }
    out
}

pub(super) struct Writer {
    child: Option<Child>,
    staged: TempDir,
    output: PathBuf,
    width: u32,
    height: u32,
    video: bool,
    split: Option<Split>,
}

struct Split {
    command: Command,
    audio_seek: Option<usize>,
    index: u32,
    frames: u64,
    seconds_per_frame: f64,
    view_suffix: String,
}

pub(super) fn split_name(path: &Path, index: u32, suffix: &str) -> PathBuf {
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
    let prefix = stem.strip_suffix(suffix).unwrap_or(stem);
    let mut name = std::ffi::OsString::from(format!("{prefix}_{index:03}{suffix}"));
    if let Some(ext) = path.extension() { name.push("."); name.push(ext); }
    path.with_file_name(name)
}

fn error(e: impl std::fmt::Display) -> CommandError {
    io_err(format!("FFmpeg animation: {e}"), "Check the output path and FFmpeg codec settings.")
}

impl Writer {
    pub fn start(
        engine: &NativeEngine, dest: PathBuf, container: Container, [w, h]: [u32; 2],
        [start, end]: [i32; 2], step: usize, sequencer: bool, view_suffix: &str,
    ) -> Result<Self, CommandError> {
        let scene = engine.value(engine.active_scene().map_err(map_err)?).map_err(map_err)?;
        let flags = scene.int("r.ffcodecdata.flags");
        let autosplit = flags & (1 << 1) != 0;
        let data = scene.field("r.ffcodecdata").ok_or_else(|| error("missing movie settings"))?;
        let codec = match (container.forced_codec, data.int("codec")) {
            (Some(codec), _) => Some(codec),
            (None, 0) => None,
            (None, id) => Some(match id {
                1 => "mpeg1video", 2 => "mpeg2video", 12 => "mpeg4", 21 => "flv",
                24 => "dvvideo", 25 => "huffyuv", 27 => "libx264", 30 => "libtheora", 33 => "ffv1",
                55 => "qtrle", 61 => "png", 99 => "dnxhd", 147 => "prores_ks", 167 => "libvpx-vp9",
                173 => "libx265", 226 => "libaom-av1",
                _ => return Err(error(format!("unknown video codec {id}"))),
            }),
        };
        let fps = frame_rate(engine, &Value::Null)?;
        if !fps.1.is_finite() || fps.1 <= 0. { return Err(error("invalid frame rate")); }
        let rate = ba_edit::time::Rate::new((fps.0 as u32).saturating_mul(1000), (fps.1 * 1000.).round().max(1.) as u32)
            .map_err(error)?;
        ensure_parent(&dest)?;
        let dir = TempDir(unique_path(dest.parent().unwrap_or_else(|| Path::new(".")), ".baku-movie"));
        std::fs::create_dir(dir.path()).map_err(error)?;
        let mut command = Command::new("ffmpeg");
        let rate_arg = format!("{}/{}", (fps.0 as u32).saturating_mul(1000), (fps.1 * 1000.).round().max(1.) as u32);
        command.args(["-hide_banner","-loglevel","error"]);
        if codec.is_some() {
            command.args(["-f","rawvideo","-pixel_format","rgba","-video_size",&format!("{w}x{h}"),
                "-framerate",&rate_arg,"-i","pipe:0"]);
        }
        let audio = match data.int("audio_codec") {
            0 => None, 65536 => Some("pcm_s16le"), 86016 => Some("mp2"), 86017 => Some("libmp3lame"),
            86018 => Some("aac"), 86019 => Some("ac3"), 86021 => Some("libvorbis"), 86028 => Some("flac"),
            86076 => Some("libopus"), other => return Err(error(format!("unknown audio codec {other}"))),
        };
        if codec.is_none() && audio.is_none() { return Err(error("no video or audio codec selected")); }
        let mut audio_seek = None;
        let frame_count = (i64::from(end)-i64::from(start))/step as i64+1;
        if audio.is_some() {
            let samples = rate.sample(frame_count).map_err(error)?.max(1);
            let frames = if sequencer { (start..=end).step_by(step).collect() } else { Vec::new() };
            let audio_path = dir.path().join("audio.f32");
            if sequencer && let Some(mut samples) = vse::mix(engine, &frames, fps, samples as usize).map_err(error)? {
                let volume = data.float("audio_volume");
                let mut writer = std::io::BufWriter::new(std::fs::File::create(&audio_path).map_err(error)?);
                for chunk in samples.chunks_mut(1024) {
                    for sample in &mut *chunk { *sample *= volume; }
                    writer.write_all(bytemuck::cast_slice(chunk)).map_err(error)?;
                }
                writer.flush().map_err(error)?;
                command.args(["-f", "f32le", "-ar", "48000", "-ac", "2"]);
                if autosplit {
                    audio_seek = Some(command.get_args().len() + 1);
                    command.args(["-ss","0"]);
                }
                command.arg("-i").arg(&audio_path);
            } else {
                command.args(["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo"]);
            }
        }
        if let Some(audio) = audio {
            command.args(["-map",if codec.is_some() { "1:a:0" } else { "0:a:0" },"-c:a",audio,
                "-ar",&data.int("audio_mixrate").to_string(),"-ac",&data.int("audio_channels").to_string(),
                "-b:a",&format!("{}k",data.int("audio_bitrate"))]);
            if codec.is_some() { command.arg("-shortest"); }
            else { command.args(["-t",&format!("{:.9}",frame_count as f64*f64::from(fps.1)/f64::from(fps.0))]); }
        }
        if let Some(codec) = codec {
            command.args(["-map", "0:v:0", "-c:v", codec]);
            let crf = match data.int("constant_rate_factor") { 128 => data.int("custom_constant_rate_factor"), n => n };
            if crf >= 0 && matches!(codec, "libx264" | "libx265" | "libvpx-vp9" | "libaom-av1") {
                command.args(["-b:v", "0"]);
                match (codec, crf) {
                    ("libvpx-vp9", 0) => { command.args(["-lossless", "1"]); }
                    ("libx265", 0) => { command.args(["-x265-params", "log-level=1:lossless=1"]); }
                    _ => { command.args(["-crf", &crf.to_string()]); }
                }
            } else if data.int("video_bitrate") > 0 {
                command.args(["-b:v", &format!("{}k", data.int("video_bitrate"))]);
                for (flag,field,unit) in [("-minrate","rc_min_rate",1000),("-maxrate","rc_max_rate",1000),("-bufsize","rc_buffer_size",1024)] {
                    let value = data.int(field);
                    if value > 0 { command.args([flag,&value.saturating_mul(unit).to_string()]); }
                }
            }
            if data.int("gop_size") > 0 { command.args(["-g", &data.int("gop_size").to_string()]); }
            if flags & (1 << 3) != 0 { command.args(["-bf", &data.int("max_b_frames").to_string()]); }
            if matches!(codec, "libx264" | "libx265") {
                let preset = match data.int("ffmpeg_preset") { 11 => "slow", 12 => "ultrafast", _ => "medium" };
                command.args(["-preset", preset, "-pix_fmt", if crf == 0 || w % 2 != 0 || h % 2 != 0 { "yuv444p" } else { "yuv420p" }]);
            } else if codec == "prores_ks" {
                command.args(["-profile:v", &data.int("ffmpeg_prores_profile").to_string()]);
            }
        }
        if autosplit && codec.is_some() { command.args(["-flush_packets","1"]); }
        command.args(["-f", container.muxer]).arg(dir.path().join("video"));
        let video = codec.is_some();
        let child = if video { Self::spawn(&mut command)? }
            else { command.stdin(Stdio::null()).stdout(Stdio::null()).spawn().map_err(error)? };
        let split = (autosplit && video).then_some(Split { command, audio_seek, index:0, frames:0,
            seconds_per_frame:f64::from(fps.1)/f64::from(fps.0), view_suffix:view_suffix.to_owned() });
        Ok(Self { child:Some(child),staged:dir,output:dest,width:w,height:h,video,split })
    }

    fn spawn(command: &mut Command) -> Result<Child, CommandError> {
        command.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().map_err(error)
    }

    fn commit_segment(&mut self) -> Result<(), CommandError> {
        let status = self.child.take().ok_or_else(|| error("missing video encoder"))?.wait().map_err(error)?;
        if !status.success() { return Err(error(format!("video encoder exited with {status}"))); }
        let output = if let Some(split) = &self.split {
            approved_output(split_name(&self.output, split.index, &split.view_suffix))
                .map_err(error)?
        } else { self.output.clone() };
        ba_protocol::platform::replace_file(&self.staged.path().join("video"), &output).map_err(error)
    }

    pub fn append(&mut self, image: &RenderOutput) -> Result<(), CommandError> {
        if !self.video { return Ok(()); }
        if image.width != self.width || image.height != self.height || image.rgba.len() != image.pixel_count() * 4 {
            return Err(error("frame does not match the movie dimensions"));
        }
        const SPLIT_BYTES: u64 = 2_000_000_000;
        if self.split.is_some() && std::fs::metadata(self.staged.path().join("video")).is_ok_and(|file| file.len() > SPLIT_BYTES) {
            self.commit_segment()?;
            let split = self.split.as_mut().expect("movie uses splitting");
            split.index += 1;
            let mut next = Command::new(split.command.get_program());
            let seconds = format!("{:.9}",split.frames as f64 * split.seconds_per_frame);
            for (i,arg) in split.command.get_args().enumerate() {
                next.arg(if split.audio_seek == Some(i) { seconds.as_ref() } else { arg });
            }
            self.child = Some(Self::spawn(&mut next)?);
        }
        self.child.as_mut().and_then(|child| child.stdin.as_mut())
            .ok_or_else(|| error("missing video input"))?.write_all(&image.rgba).map_err(error)?;
        if let Some(split) = &mut self.split { split.frames += 1; }
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), CommandError> {
        self.commit_segment()
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() { let _ = child.kill(); let _ = child.wait(); }
    }
}
