//! Standalone MP4s are packet remuxes. No frame duration is derived from a
//! rounded segment duration. Video advances by q on a p-Hz clock; movie and
//! AAC edit list count samples on one 48 kHz clock.
use super::*;

use std::path::Path;

struct Scale(&'static Av, Ptr);

impl Drop for Scale {
    fn drop(&mut self) {
        unsafe { (self.0.sws_freeContext)(self.1) };
    }
}

struct ProxyWriter {
    writer: Writer,
    memory: bool,
    ctx: Owned<std::ffi::c_void>,
    frame: Owned<Frame>,
    packet: Owned<Packet>,
    scaler: Option<Scale>,
    input_layout: Option<(i32, bool)>,
    full_range: bool,
    clock: Rational,
    stream_clock: Rational,
}

impl Drop for ProxyWriter {
    fn drop(&mut self) {
        if !self.memory { return; }
        let (av,f)=(self.writer.0,self.writer.1);
        // SAFETY: A memory-backed writer owns a dynamic IO buffer, not a file handle.
        unsafe {
            if !(*f).io.is_null(){
                let mut bytes=null_mut();
                (av.avio_close_dyn_buf)((*f).io,&mut bytes);
                (*f).io=null_mut();
                (av.av_free)(bytes.cast());
            }
        }
    }
}

impl ProxyWriter {
    fn new(path: Option<&Path>, percent: u32, quality: u8, source: &Frame, timing: MovieTiming) -> Result<Self> {
        ensure!((1..=100).contains(&percent), "invalid proxy size");
        let path = path.map(filename).transpose()?;
        let [w, h] = [source.w, source.h].map(|n| ((n * percent as i32 / 100 + 1) & !1).max(2));
        let av = sys::get()?;
        // SAFETY: The SDL-free codec SDK owns all frame and stream buffers. The
        // scaler borrows source planes only for each call and writes into a writable frame.
        unsafe {
            let descriptor = (av.avcodec_find_encoder_by_name)(c"libx264".as_ptr())
                .as_ref().context("H.264 proxy encoder unavailable")?;
            let ctx = Owned::new((av.avcodec_alloc_context3)(descriptor), av.avcodec_free_context)?;
            let params = Owned::new((av.avcodec_parameters_alloc)(), av.avcodec_parameters_free)?;
            let p = &mut *params.0;
            p.kind = descriptor.kind;
            p.id = descriptor.id;
            p.w = w;
            p.h = h;
            p.sar = timing.display.aspect;
            p.rate = timing.rate;
            p.range = source.range;
            p.primaries = source.primaries;
            p.transfer = source.transfer;
            p.space = source.space;
            p.format = (av.av_get_pix_fmt)(c"yuv420p".as_ptr());
            let output_format = p.format;
            av.check((av.avcodec_parameters_to_context)(ctx.0, p))?;
            let mut options = Options::new(av);
            options.set(c"flags", "+global_header")?;
            options.set(c"time_base", &format!("{}/{}", timing.clock[0], timing.clock[1]))?;
            options.set(c"preset", "veryfast")?;
            options.set(c"tune", "fastdecode")?;
            options.set(c"crf", &((32. - f32::from(quality.min(100)) * 0.15).round() as u8).to_string())?;
            options.set(c"g", "10")?;
            options.set(c"bf", "0")?;
            av.check((av.avcodec_open2)(ctx.0, descriptor, &mut options.1))?;
            options.consumed()?;
            let frame = Owned::new((av.av_frame_alloc)(), av.av_frame_free)?;
            let f = &mut *frame.0;
            f.w = w;
            f.h = h;
            f.format = output_format;
            av.check((av.av_frame_get_buffer)(frame.0, 0))?;
            let packet = Owned::new((av.av_packet_alloc)(), av.av_packet_free)?;
            let mut output = null_mut();
            av.check((av.avformat_alloc_output_context2)(&mut output, null_mut(), c"mp4".as_ptr(),
                path.as_ref().map_or(null(), |p| p.as_ptr())))?;
            ensure!(!output.is_null(), "MP4 proxy muxer unavailable");
            let mut result = Self { writer: Writer(av, output), memory: path.is_none(),
                ctx, frame, packet, scaler: None, input_layout: None, full_range: source.range == 2,
                clock: timing.clock, stream_clock: timing.clock };
            let s = (av.avformat_new_stream)(output, null()).as_mut().context("new proxy stream")?;
            av.check((av.avcodec_parameters_from_context)(s.params, result.ctx.0))?;
            s.clock = timing.clock;
            s.fps = timing.rate;
            s.aspect = timing.display.aspect;
            if let Some(matrix) = timing.display.matrix {
                let p = &mut *s.params;
                let side = (av.av_packet_side_data_new)(&mut p.coded_side_data, &mut p.nb_coded_side_data,
                    DISPLAY_MATRIX, matrix.len(), 0).as_mut().context("allocating movie display transform")?;
                ptr::copy_nonoverlapping(matrix.as_ptr(), side.data, matrix.len());
            }
            if let Some(path) = path {
                av.check((av.avio_open)(&mut (*output).io, path.as_ptr(), 2))?;
            } else {
                av.check((av.avio_open_dyn_buf)(&mut (*output).io))?;
            }
            av.check((av.avformat_write_header)(output, null_mut()))?;
            result.stream_clock = s.clock;
            Ok(result)
        }
    }

    fn push(&mut self, source: &Frame) -> Result<()> {
        let av = self.writer.0;
        let input_layout = (source.format, source.range == 2);
        if self.input_layout != Some(input_layout) {
            // A decoder may change pixel layout without changing its raster size.
            // The old scaler would still read the former layout's planes.
            let out = unsafe { &*self.frame.0 };
            self.scaler = if [out.w, out.h, out.format] == [source.w, source.h, source.format]
                && input_layout.1 == self.full_range
            {
                None
            } else {
                const SWS_FAST_BILINEAR: i32 = 1;
                const SWS_CS_DEFAULT: i32 = 5;
                unsafe {
                    let s = (av.sws_getContext)(source.w, source.h, source.format, out.w, out.h, out.format,
                        SWS_FAST_BILINEAR, null_mut(), null_mut(), null());
                    ensure!(!s.is_null(), "cannot create proxy scaler");
                    let scaler = Scale(av, s);
                    if input_layout.1 || self.full_range {
                        let coeff = (av.sws_getCoefficients)(SWS_CS_DEFAULT);
                        av.check((av.sws_setColorspaceDetails)(s, coeff, i32::from(input_layout.1),
                            coeff, i32::from(self.full_range), 0, 1 << 16, 1 << 16))?;
                    }
                    Some(scaler)
                }
            };
            self.input_layout = Some(input_layout);
        }
        let input = if let Some(Scale(_, scale)) = &self.scaler {
            // SAFETY: both frames belong to the same SDK and are live for the scale call.
            unsafe {
                av.check((av.av_frame_make_writable)(self.frame.0))?;
                let out = &mut *self.frame.0;
                let rows = (av.sws_scale)(*scale, source.data.as_ptr().cast(), source.stride.as_ptr(),
                    0, source.h, out.data.as_ptr(), out.stride.as_ptr());
                av.check(rows)?;
                ensure!(rows == out.h, "incomplete scaled proxy frame");
                out.pts = source.pts;
                self.frame.0.cast_const()
            }
        } else {
            source
        };
        self.send(input, None)
    }

    fn send(&mut self, frame: *const Frame, last_duration: Option<(i64, i64)>) -> Result<()> {
        let (av, output) = (self.writer.0, self.writer.1);
        // SAFETY: receive writes the owned packet; the muxer consumes its reference.
        unsafe {
            av.check((av.avcodec_send_frame)(self.ctx.0, frame))?;
            loop {
                let rc = (av.avcodec_receive_packet)(self.ctx.0, self.packet.0);
                if rc == EOF || rc == AGAIN { break; }
                av.check(rc)?;
                let packet = &mut *self.packet.0;
                packet.stream = 0;
                if let Some((last, duration)) = last_duration && packet.pts == last {
                    packet.duration = duration;
                }
                (av.av_packet_rescale_ts)(packet, self.clock, self.stream_clock);
                av.check((av.av_interleaved_write_frame)(output, packet))?;
            }
        }
        Ok(())
    }

    fn finish(mut self, last: i64, duration: i64) -> Result<Option<Vec<u8>>> {
        self.send(null(), Some((last, duration)))?;
        let (av,f)=(self.writer.0,self.writer.1);
        // SAFETY: detach dynamic IO before freeing its owned bytes.
        unsafe{
            av.check((av.av_write_trailer)(f))?;
            if !self.memory {
                av.check((av.avio_closep)(&mut (*f).io))?;
                return Ok(None);
            }
            let mut bytes=null_mut();
            let len=(av.avio_close_dyn_buf)((*f).io,&mut bytes);
            (*f).io=null_mut();
            let result=if len>0&&!bytes.is_null(){Some(slice::from_raw_parts(bytes,len as usize).to_vec())}else{None};
            (av.av_free)(bytes.cast());
            av.check(len)?;
            Ok(Some(result.context("empty proxy output")?))
        }
    }
}

fn encode_proxies(
    path: &Path, stream: u32, destinations: &[(u32, Option<&Path>)], quality: u8,
    read: Option<&mut VisitFrame<'_>>,
    mut progress: impl FnMut(u32)->Result<()>,
) -> Result<Vec<Vec<u8>>> {
    let mut reader = MovieReader::open(path, stream)?;
    let mut writers = Vec::new();
    let mut last: Option<i64> = None;
    let mut duration = 1;
    let mut write = |index: u32, timing: MovieTiming, frame: &Frame| {
        progress(index)?;
        if let Some(previous) = last {
            duration = frame.pts.saturating_sub(previous);
            ensure!(duration > 0, "non-increasing proxy timestamp");
        } else if timing.rate.iter().all(|&n| n > 0) {
            duration = (i64::from(timing.clock[1]) * i64::from(timing.rate[1])
                / (i64::from(timing.rate[0]) * i64::from(timing.clock[0]))).max(1);
        }
        if index == 0 {
            writers = destinations.iter().map(|&(size, path)|
                ProxyWriter::new(path, size, quality, frame, timing)).collect::<Result<_>>()?;
        }
        for w in &mut writers { w.push(frame)?; }
        last = Some(frame.pts);
        Ok(())
    };
    reader.advance(0, None, Some(MovieVisitor::Native(&mut write,read)), &|| false)?;
    ensure!(reader.count != 0, "proxy source contains no frames");
    if writers.is_empty() { return Ok(Vec::new()); }
    let last = last.context("proxy source contains no frames")?;
    let duration = reader.timing.end.filter(|&end| end > last).map_or(duration, |end| end - last);
    let mut bytes = Vec::new();
    for w in writers { bytes.extend(w.finish(last, duration)?); }
    Ok(bytes)
}

pub fn encode_movie_proxy(path:&Path,percent:u32,quality:u8,stream:u32)->Result<Vec<u8>> {
    encode_proxies(path,stream,&[(percent,None)],quality,None,|_|Ok(()))?.pop().context("proxy source contains no frames")
}

pub fn write_movie_proxies(
    path:&Path,destinations:&[(u32,&Path)],quality:u8,rgb:bool,mut visit:impl FnMut(u32,Option<&RgbImage>)->Result<()>,
)->Result<()>{
    let destinations=destinations.iter().map(|&(size,p)|(size,Some(p))).collect::<Vec<_>>();
    if rgb{
        encode_proxies(path,0,&destinations,quality,Some(&mut |i,_,image|visit(i,Some(&image))),|_|Ok(()))?;
    }else{
        encode_proxies(path,0,&destinations,quality,None,|i|visit(i,None))?;
    }
    Ok(())
}

struct Writer(&'static Av, *mut Format);
impl Drop for Writer {
    fn drop(&mut self) {
        // SAFETY: owns the allocated format and its (possibly unopened) IO.
        unsafe {
            let io = &mut (*self.1).io;
            if !io.is_null() {
                (self.0.avio_closep)(io);
            }
            (self.0.avformat_free_context)(self.1)
        }
    }
}

impl Writer {
    fn add(&mut self, kind: Kind, data: &Packets) -> Result<()> {
        let av = self.0;
        ensure!(
            !data.header.is_empty() && data.header.len() <= 1 << 20,
            "invalid codec header"
        );
        // SAFETY: avformat_new_stream attaches a fresh, owned stream to the
        // format. extradata requires AV_INPUT_BUFFER_PADDING_SIZE zero bytes
        // and is freed with the parameters by avformat_free_context.
        unsafe {
            let s = (av.avformat_new_stream)(self.1, null())
                .as_mut()
                .context("new stream")?;
            let p = s.params.as_mut().context("new stream parameters")?;
            kind.configure(av, p)?;
            s.clock = match kind {
                Kind::Picture(_) => {
                    s.fps = p.rate;
                    [1, p.rate[0]]
                }
                Kind::Sound => [1, HZ],
            };
            p.priming = data.priming;
            p.extra_len = data.header.len() as i32;
            p.extra = (av.av_mallocz)(data.header.len() + 64).cast();
            ensure!(!p.extra.is_null(), "codec header allocation");
            ptr::copy_nonoverlapping(data.header.as_ptr(), p.extra, data.header.len());
        }
        Ok(())
    }

    fn write(
        &self,
        packet: &mut Owned<Packet>,
        stream: i32,
        bytes: &[u8],
        pts: i64,
        duration: i64,
        key: bool,
    ) -> Result<()> {
        let av = self.0;
        ensure!(!bytes.is_empty() && duration > 0, "empty or untimed packet");
        // SAFETY: av_new_packet allocates the payload, then the muxer takes
        // ownership (including on error), blanking the reusable packet.
        unsafe {
            av.check((av.av_new_packet)(packet.0, bytes.len().try_into()?))?;
            let p = &mut *packet.0;
            ptr::copy_nonoverlapping(bytes.as_ptr(), p.data, bytes.len());
            p.stream = stream;
            p.pts = pts;
            p.dts = pts;
            p.duration = duration;
            p.flags = i32::from(key);
            av.check((av.av_interleaved_write_frame)(self.1, packet.0))
        }
    }
}

fn filename(path: &Path) -> Result<CString> {
    ensure!(path.is_absolute(), "movie path must be absolute");
    Ok(CString::new(
        path.to_str().context("non-UTF-8 media path")?,
    )?)
}

struct RenderScaler(&'static Av, Ptr);

impl Drop for RenderScaler {
    fn drop(&mut self) {
        // SAFETY: This is the single owner of the initialized scale context.
        unsafe { (self.0.sws_freeContext)(self.1) }
    }
}

/// Write an ordinary render MP4, not an edit-cache GOP. Blender's default
/// MPEG4/H.264 settings use x264 medium, all intra, and limited Rec.709.
pub fn encode_render_movie(
    path: &Path,
    video: Video,
    count: usize,
    mut read: impl FnMut(usize) -> Result<image::RgbaImage>,
    audio: Option<(&Packets, i64)>,
) -> Result<()> {
    ensure!(!video.hdr && count != 0, "expected SDR render movie frames");
    let frames = i64::try_from(count)?;
    let av = sys::get()?;
    let path = filename(path)?;
    let kind = Kind::Picture(video);
    let codec = kind.encoder(av)?;
    let mut fmt = null_mut();
    // SAFETY: Each SDK allocation has a matching destructor below; the format
    // owns its stream and its codec parameters.
    unsafe {
        av.check((av.avformat_alloc_output_context2)(&mut fmt, null_mut(), c"mp4".as_ptr(), path.as_ptr()))?;
        ensure!(!fmt.is_null(), "MP4 muxer unavailable");
        let mut writer = Writer(av, fmt);
        let stream = (av.avformat_new_stream)(fmt, null()).as_mut().context("new video stream")?;
        let params = stream.params.as_mut().context("new video parameters")?;
        kind.configure(av, params)?;
        [params.primaries, params.transfer, params.space] = [1, 1, 1];
        let [w, h] = [params.w, params.h];
        let clock = [params.rate[1], params.rate[0]];
        stream.clock = clock;
        stream.fps = params.rate;
        stream.aspect = params.sar;

        let ctx = Owned::new((av.avcodec_alloc_context3)(codec), av.avcodec_free_context)?;
        av.check((av.avcodec_parameters_to_context)(ctx.0, params))?;
        let mut options = Options::new(av);
        options.set(c"flags", "+global_header")?;
        options.set(c"time_base", &format!("{}/{}", clock[0], clock[1]))?;
        options.set(c"preset", "medium")?;
        options.set(c"crf", &video.crf.to_string())?;
        options.set(c"g", "0")?;
        options.set(c"bf", "0")?;
        av.check((av.avcodec_open2)(ctx.0, codec, &mut options.1))?;
        options.consumed()?;
        av.check((av.avcodec_parameters_from_context)(params, ctx.0))?;

        let src = Owned::new((av.av_frame_alloc)(), av.av_frame_free)?;
        let dst = Owned::new((av.av_frame_alloc)(), av.av_frame_free)?;
        for (frame, format) in [(src.0, (av.av_get_pix_fmt)(c"rgba".as_ptr())), (dst.0, params.format)] {
            let f = &mut *frame;
            f.format = format;
            f.w = w;
            f.h = h;
            av.check((av.av_frame_get_buffer)(frame, 0))?;
        }
        let scaler = (av.sws_getContext)(w, h, (*src.0).format, w, h, (*dst.0).format, 4, null_mut(), null_mut(), null());
        ensure!(!scaler.is_null(), "cannot convert RGBA to YUV420");
        let scaler = RenderScaler(av, scaler);
        let rec709 = (av.sws_getCoefficients)(1);
        let default = (av.sws_getCoefficients)(5);
        av.check((av.sws_setColorspaceDetails)(scaler.1, default, 1, rec709, 0, 0, 1 << 16, 1 << 16))?;

        let mut options = Options::new(av);
        if let Some((sound, samples)) = audio {
            ensure!(
                video.rate.sample(frames)? == samples && samples > 0 && sound.priming > 0
                    && sound.units.len() as i64 == (samples + i64::from(sound.priming) + AU - 1) / AU,
                "incompatible audio print"
            );
            writer.add(Kind::Sound, sound)?;
            options.set(c"movie_timescale", "48000")?;
            options.set(c"video_track_timescale", &clock[1].to_string())?;
            options.set(c"use_editlist", "1")?;
            options.set(c"movflags", "+faststart")?;
        }
        av.check((av.avio_open)(&mut (*fmt).io, path.as_ptr(), 2))?;
        av.check((av.avformat_write_header)(fmt, &mut options.1))?;
        options.consumed()?;
        let video_clock = (**(*fmt).streams).clock;
        if audio.is_some() {
            ensure!(video_clock == [1, clock[1]] && (**(*fmt).streams.add(1)).clock == [1, HZ],
                "MP4 changed track clocks");
        }
        let video_packet = Owned::new((av.av_packet_alloc)(), av.av_packet_free)?;
        let mut sound_packet = audio.map(|_| Owned::new((av.av_packet_alloc)(), av.av_packet_free)).transpose()?;
        let mut sound = audio.map(|(sound, samples)| (sound.units.iter(), -i64::from(sound.priming), samples));
        let mut write_audio = |until: i128| -> Result<()> {
            let Some((music, at, samples)) = &mut sound else { return Ok(()); };
            let packet = sound_packet.as_mut().unwrap();
            while *at < *samples && i128::from(*at) * i128::from(clock[1]) <= until {
                let duration = AU.min(*samples - *at);
                writer.write(packet, 1, music.next().context("missing audio unit")?, *at, duration, true)?;
                *at += duration;
            }
            Ok(())
        };
        let stride = usize::try_from((*src.0).stride[0])?;
        let row = w as usize * 4;
        ensure!(stride >= row, "unexpected RGBA stride");
        for i in 0..=count {
            if i == count {
                av.check((av.avcodec_send_frame)(ctx.0, null()))?;
            } else {
                let rgba = read(i)?;
                ensure!(rgba.width() >= w as u32 && rgba.height() >= h as u32, "invalid movie frame size");
                av.check((av.av_frame_make_writable)(dst.0))?;
                for (y, source) in rgba.as_raw().chunks_exact(rgba.width() as usize * 4).take(h as usize).enumerate() {
                    ptr::copy_nonoverlapping(source.as_ptr(), (*src.0).data[0].add(y * stride), row);
                }
                let planes = (*src.0).data.map(|p| p.cast_const());
                let lines = (av.sws_scale)(scaler.1, planes.as_ptr(), (*src.0).stride.as_ptr(), 0, h,
                    (*dst.0).data.as_ptr(), (*dst.0).stride.as_ptr());
                av.check(lines)?;
                ensure!(lines == h, "incomplete RGBA to YUV420 conversion");
                (*dst.0).pts = i as i64;
                av.check((av.avcodec_send_frame)(ctx.0, dst.0))?;
            }
            loop {
                let result = (av.avcodec_receive_packet)(ctx.0, video_packet.0);
                if result == EOF || result == AGAIN { break; }
                av.check(result)?;
                let packet = &mut *video_packet.0;
                write_audio(i128::from(packet.dts) * i128::from(clock[0]) * i128::from(HZ))?;
                packet.stream = 0;
                packet.duration = 1;
                (av.av_packet_rescale_ts)(video_packet.0, clock, video_clock);
                av.check((av.av_interleaved_write_frame)(fmt, video_packet.0))?;
            }
        }
        write_audio(i128::MAX)?;
        av.check((av.av_write_trailer)(fmt))?;
        av.check((av.avio_closep)(&mut (*fmt).io))
    }
}

pub fn mux(
    path: &Path,
    v: Video,
    segments: &[Packets],
    audio: &Packets,
    samples: i64,
) -> Result<()> {
    let av = sys::get()?;
    let path = filename(path)?;
    let first = segments.first().context("empty picture playlist")?;
    let mut frames = 0i64;
    for seg in segments {
        ensure!(
            seg.header == first.header
                && (1..=48).contains(&seg.units.len())
                && idr(&seg.units[0], v.hdr),
            "incompatible video headers or open GOP"
        );
        frames += seg.units.len() as i64;
    }
    ensure!(
        v.rate.sample(frames)? == samples
            && samples > 0
            && audio.priming > 0
            && audio.units.len() as i64 == (samples + i64::from(audio.priming) + AU - 1) / AU,
        "incompatible audio print"
    );
    let mut fmt = null_mut();
    // SAFETY: literal format, absolute filesystem path and out-pointer live for the call.
    av.check(unsafe {
        (av.avformat_alloc_output_context2)(&mut fmt, null_mut(), c"mp4".as_ptr(), path.as_ptr())
    })?;
    ensure!(!fmt.is_null(), "MP4 muxer unavailable");
    let mut writer = Writer(av, fmt);
    writer.add(Kind::Picture(v), first)?;
    writer.add(Kind::Sound, audio)?;
    let mut opts = Options::new(av);
    opts.set(c"movie_timescale", "48000")?;
    opts.set(c"video_track_timescale", &v.rate.num.to_string())?;
    opts.set(c"movflags", "+faststart")?;
    opts.set(c"use_editlist", "1")?;
    // SAFETY: writer owns fmt; the two freshly added streams live until drop.
    unsafe {
        av.check((av.avio_open)(&mut (*fmt).io, path.as_ptr(), 2))?;
        av.check((av.avformat_write_header)(fmt, &mut opts.1))?;
        opts.consumed()?;
        for (i, ts) in [v.rate.num as i32, HZ].into_iter().enumerate() {
            ensure!(
                (**(*fmt).streams.add(i)).clock == [1, ts],
                "MP4 changed track clock"
            );
        }
    }
    // SAFETY: owned packet allocation is paired with av_packet_free.
    let mut pkt = unsafe { Owned::new((av.av_packet_alloc)(), av.av_packet_free)? };
    let mut music = audio.units.iter();
    let mut a = -i64::from(audio.priming);
    let mut video = 0;
    let mut write_audio = |pkt: &mut Owned<Packet>, until: i64| -> Result<()> {
        while a < samples && a * i64::from(v.rate.num) <= until {
            let duration = AU.min(samples - a);
            writer.write(
                pkt,
                1,
                music.next().context("missing audio unit")?,
                a,
                duration,
                true,
            )?;
            a += duration;
        }
        Ok(())
    };
    for seg in segments {
        for (i, unit) in seg.units.iter().enumerate() {
            write_audio(&mut pkt, video * i64::from(HZ))?;
            writer.write(&mut pkt, 0, unit, video, i64::from(v.rate.den), i == 0)?;
            video += i64::from(v.rate.den);
        }
    }
    write_audio(&mut pkt, i64::MAX)?;
    // SAFETY: header written, all packets submitted. Check trailer *and* IO flush.
    unsafe {
        av.check((av.av_write_trailer)(fmt))?;
        av.check((av.avio_closep)(&mut (*fmt).io))
    }
}

struct Decoder {
    av: &'static Av,
    ctx: Owned<std::ffi::c_void>,
    frame: Owned<Frame>,
}
impl Decoder {
    fn new(av: &'static Av, stream: &Stream, kind: Kind) -> Result<Self> {
        // SAFETY: the caller keeps the format alive throughout stream setup.
        // Parameters are copied by the SDK into the owned decoder context.
        unsafe {
            let p = stream
                .params
                .as_ref()
                .context("missing decoder parameters")?;
            let codec = kind.encoder(av)?;
            ensure!(p.kind == codec.kind && p.id == codec.id, "unexpected codec");
            match kind {
                Kind::Picture(v) => {
                    let signal = [p.primaries, p.transfer, p.space];
                    ensure!(
                        [p.w as u32, p.h as u32] == v.size
                            && p.format == kind.format(av)
                            // Masters built before the sRGB tag say BT.709.
                            && (signal == tags(v.hdr) || !v.hdr && signal == [1, 1, 1])
                            && p.range == 1
                            && stream.clock == [1, v.rate.num as i32],
                        "wrong video signal, dimensions or clock"
                    );
                }
                Kind::Sound => ensure!(
                    p.sample_rate == HZ && p.layout.channels == 2 && stream.clock == [1, HZ],
                    "wrong audio format"
                ),
            }
            Self::open(av, p)
        }
    }

    fn open(av: &'static Av, p: &Params) -> Result<Self> {
        // SAFETY: p is borrowed from the live input. The decoder owns a copy
        // of its parameters and all its buffers, including delayed frames.
        unsafe {
            let codec = (av.avcodec_find_decoder)(p.id);
            ensure!(!codec.is_null(), "missing decoder");
            let ctx = Owned::new((av.avcodec_alloc_context3)(codec), av.avcodec_free_context)?;
            av.check((av.avcodec_parameters_to_context)(ctx.0, p))?;
            let threads = if p.kind == 0 {
                crate::parallel::workers(u64::try_from(p.w)? * u64::try_from(p.h)?).min(10)
            } else {
                1
            };
            let threads = CString::new(threads.to_string())?;
            av.check((av.av_opt_set)(
                ctx.0,
                c"threads".as_ptr(),
                threads.as_ptr(),
                0,
            ))?;
            av.check((av.av_opt_set)(
                ctx.0,
                c"err_detect".as_ptr(),
                c"explode".as_ptr(),
                0,
            ))?;
            av.check((av.avcodec_open2)(ctx.0, codec, null_mut()))?;
            Ok(Self {
                av,
                ctx,
                frame: Owned::new((av.av_frame_alloc)(), av.av_frame_free)?,
            })
        }
    }

    fn push(
        &mut self,
        pkt: *const Packet,
        mut read: impl FnMut(&Frame) -> Result<()>,
    ) -> Result<()> {
        let av = self.av;
        // SAFETY: the demux packet remains live until send returns. A null
        // packet flushes the decoder. Each borrowed frame expires before unref.
        unsafe {
            av.check((av.avcodec_send_packet)(self.ctx.0, pkt))?;
            loop {
                let rc = (av.avcodec_receive_frame)(self.ctx.0, self.frame.0);
                if rc == EOF || (!pkt.is_null() && rc == AGAIN) {
                    break;
                }
                av.check(rc)?;
                let f = &*self.frame.0;
                ensure!(
                    f.flags & 1 == 0 && f.decode_errors == 0,
                    "corrupt decoded frame at {}",
                    f.pts
                );
                read(f)?;
                (av.av_frame_unref)(self.frame.0);
            }
        }
        Ok(())
    }
}

// Validate every plane, including chroma on frames that need only a
// black-frame decision. Keep borrowed rows inside the decoder callback.
fn rows(frame: &Frame, ten_bit: bool, i: usize) -> Result<impl Iterator<Item = &[u8]>> {
    let subsample = usize::from(i > 0);
    let width = (usize::try_from(frame.w)? >> subsample) << usize::from(ten_bit);
    let height = usize::try_from(frame.h)? >> subsample;
    let stride = usize::try_from(frame.stride[i])?;
    ensure!(
        stride >= width && !frame.data[i].is_null(),
        "unexpected decoder plane"
    );
    Ok((0..height).map(move |row| {
        // SAFETY: decoded shape and format checked by the caller; the
        // frame stays referenced through this borrow. Ignore row padding.
        unsafe { slice::from_raw_parts(frame.data[i].add(stride * row), width) }
    }))
}

pub(crate) fn decode_black(
    path: &Path,
    v: Video,
    frames: u32,
    samples: usize,
    mut read: impl FnMut(u32, bool),
) -> Result<Vec<f32>> {
    decode_frames(path, v, frames, samples, |index, frame| {
        let _u = rows(frame, v.hdr, 1)?;
        let _v = rows(frame, v.hdr, 2)?;
        let black = rows(frame, v.hdr, 0)?.all(|row| {
            if v.hdr {
                row.as_chunks::<2>()
                    .0
                    .iter()
                    .all(|x| u16::from_le_bytes(*x) <= 68)
            } else {
                row.iter().all(|&y| y <= 17)
            }
        });
        read(index, black);
        Ok(())
    })
}

/// Full presentation check, including delayed decoder output. `read` gets
/// packed YUV planes only for the lifetime of one video frame. Audio decoder
/// padding is allowed only beyond the independently verified AAC edit.
pub fn decode(
    path: &Path,
    v: Video,
    frames: u32,
    samples: usize,
    read: impl FnMut(u32, [&[u8]; 3]) -> Result<()>,
) -> Result<Vec<f32>> {
    decode_selected(path, v, frames, samples, |_| true, read)
}

pub(crate) fn decode_selected(
    path: &Path,
    v: Video,
    frames: u32,
    samples: usize,
    want: impl Fn(u32) -> bool,
    mut read: impl FnMut(u32, [&[u8]; 3]) -> Result<()>,
) -> Result<Vec<f32>> {
    let mut planes: [Vec<u8>; 3] = Default::default();
    decode_frames(path, v, frames, samples, |index, frame| {
        let selected = want(index);
        pack(frame, v.hdr, &mut planes, selected)?;
        if selected {
            read(index, planes.each_ref().map(Vec::as_slice))?;
        }
        Ok(())
    })
}

fn pack(frame: &Frame, ten_bit: bool, planes: &mut [Vec<u8>; 3], selected: bool) -> Result<()> {
    for (i, plane) in planes.iter_mut().enumerate() {
        let rows = rows(frame, ten_bit, i)?;
        if selected {
            plane.clear();
            for row in rows {
                plane.extend_from_slice(row);
            }
        }
    }
    Ok(())
}

fn open_input(av: &'static Av, path: &Path) -> Result<Owned<Format>> {
    let path = filename(path)?;
    let mut opts = Options::new(av);
    opts.set(c"protocol_whitelist", "file")?;
    opts.set(c"format_whitelist", "mov,mp4,m4a,3gp,3g2,mj2,avi,matroska,webm,mpeg,mpegts,flv,ogg")?;
    opts.set(c"enable_drefs", "0")?;
    let mut fmt = null_mut();
    // SAFETY: local absolute file, no protocols/playlist expansion. Input
    // context and packet outlive all dependent stream and frame borrows.
    unsafe {
        av.check((av.avformat_open_input)(
            &mut fmt,
            path.as_ptr(),
            null_mut(),
            &mut opts.1,
        ))?;
        let input = Owned::new(fmt, av.avformat_close_input)?;
        av.check((av.avformat_find_stream_info)(fmt, null_mut()))?;
        ensure!(!(*fmt).streams.is_null(), "missing stream table");
        Ok(input)
    }
}

fn decode_frames(
    path: &Path,
    v: Video,
    frames: u32,
    samples: usize,
    mut read: impl FnMut(u32, &Frame) -> Result<()>,
) -> Result<Vec<f32>> {
    let av = sys::get()?;
    let input = open_input(av, path)?;
    let fmt = input.0;
    // SAFETY: the format owns both streams until after the decoders drop.
    let (pkt, mut decoders) = unsafe {
        ensure!((*fmt).count == 2, "expected one video, one audio stream");
        let streams = (*fmt).streams;
        let video = Decoder::new(av, &**streams, Kind::Picture(v))?;
        let sound = Decoder::new(av, &**streams.add(1), Kind::Sound)?;
        (
            Owned::new((av.av_packet_alloc)(), av.av_packet_free)?,
            [video, sound],
        )
    };
    let mut index = 0;
    let mut audio = Vec::with_capacity(samples.min(48_000 * 180) * 2);
    let mut feed = |i: usize, packet: *const Packet| {
        decoders[i].push(packet, |frame| {
            if i == 0 {
                ensure!(
                    index < frames
                        && frame.pts == i64::from(index) * i64::from(v.rate.den)
                        && [frame.w as u32, frame.h as u32] == v.size
                        && frame.format == Kind::Picture(v).format(av),
                    "invalid video frame {index} or PTS {}",
                    frame.pts
                );
                read(index, frame)?;
                index += 1;
            } else {
                ensure!(
                    frame.format == FLTP
                        && frame.sample_rate == HZ
                        && frame.layout.channels == 2
                        && (1..=AU as i32).contains(&frame.samples)
                        && frame.stride[0] >= frame.samples * 4
                        && frame.pts == audio.len() as i64 / 2
                        && audio.len() / 2 < samples,
                    "invalid AAC frame or PTS {}",
                    frame.pts
                );
                let len = frame.samples as usize;
                ensure!(
                    !frame.data[0].is_null() && !frame.data[1].is_null(),
                    "missing AAC plane"
                );
                // SAFETY: verified stereo FLTP from AAC within this decoder callback.
                let [l, r] = [0, 1]
                    .map(|c| unsafe { slice::from_raw_parts(frame.data[c].cast::<f32>(), len) });
                audio.extend(l.iter().zip(r).flat_map(|(&l, &r)| [l, r]));
            }
            Ok(())
        })
    };
    loop {
        // SAFETY: the demuxer fills our reusable packet. Feed both decoders in
        // order, releasing the demuxer's reference after every successful read.
        unsafe {
            let rc = (av.av_read_frame)(fmt, pkt.0);
            if rc == EOF {
                break;
            }
            av.check(rc)?;
            let p = &*pkt.0;
            ensure!(
                (0..2).contains(&p.stream) && p.flags & 2 == 0 && p.dts == p.pts && p.size > 0,
                "corrupt or reordered packet"
            );
            feed(p.stream as usize, pkt.0)?;
            (av.av_packet_unref)(pkt.0);
        }
    }
    feed(0, null())?;
    feed(1, null())?;
    ensure!(
        index == frames && (samples..samples + AU as usize).contains(&(audio.len() / 2)),
        "truncated or extra media: {index}/{frames} frames, {}/{samples} samples",
        audio.len() / 2
    );
    audio.truncate(samples * 2);
    Ok(audio)
}

/// Count presented pictures, not track samples or a duration × nominal rate.
/// Probe drains the same decoder as import, without packing or converting pixels.
pub(crate) fn probe_movie(path: &Path) -> Result<u32> {
    Ok(movie_frames(path, None, None, None)?.frames)
}

/// Stream a single video track at its decoded resolution. Audio, timecode
/// and cover art are not pictures. Unlike master QA this permits reordered
/// packets, arbitrary track clocks and movies without an audio track.
pub(crate) fn import_movie(
    path: &Path,
    mut read: impl FnMut(RgbImage) -> Result<()>,
) -> Result<()> {
    movie_frames(path, None, None, Some(&mut |_,_,rgb| read(rgb)))?;
    Ok(())
}

/// Source dimensions, presentation length and average rate of the video stream.
pub struct MovieInfo {
    pub size: [u32; 2],
    pub frames: u32,
    pub fps: f32,
    /// The demuxer's average frame-rate rational, without an f32 round trip.
    pub rate: [i32; 2],
}

pub fn movie_info(path: &Path) -> Result<MovieInfo> {
    movie_frames(path, None, None, None)
}

pub fn movie_metadata(path: &Path) -> Result<Option<std::collections::BTreeMap<String, String>>> {
    let av = sys::get()?;
    let input = open_input(av, path)?;
    let mut tags = std::collections::BTreeMap::new();
    // SAFETY: the format context owns the dictionary and both C strings until
    // it is dropped; the loop does not mutate or release the dictionary.
    unsafe {
        let dictionary = (*input.0).metadata;
        let mut entry = null();
        loop {
            entry = (av.av_dict_iterate)(dictionary, entry);
            let Some(entry) = entry.as_ref() else { break; };
            tags.insert(CStr::from_ptr(entry.key).to_string_lossy().into_owned(),
                CStr::from_ptr(entry.value).to_string_lossy().into_owned());
        }
    }
    Ok((!tags.is_empty()).then_some(tags))
}

pub fn movie_info_stream(path:&Path, stream:u32)->Result<MovieInfo>{
    movie_frames(path,Some(stream),None,None)
}

pub fn movie_frame_stream(path:&Path, stream:u32, index:u32)->Result<RgbImage>{
    read_movie_frame(path,Some(stream),index)?.0.context("movie frame is outside the decoded stream")
}

/// Decode once in presentation order, releasing each image after the callback.
pub fn visit_movie_frames(path: &Path, through: Option<u32>, mut visit: impl FnMut(u32, f32, RgbImage) -> Result<()>) -> Result<()> {
    movie_frames(path, None, through.map(|i| (0,i)), Some(&mut |i,t,rgb|visit(i,t.fps(),rgb)))?;
    Ok(())
}

pub fn visit_movie_frames_stream(path:&Path, stream:u32, through:Option<u32>, visit:impl FnMut(u32,f32,RgbImage)->Result<()>)->Result<()> {
    visit_movie_frame_range(path,stream,0..=through.unwrap_or(u32::MAX),visit)
}

pub fn visit_movie_frame_range(
    path:&Path,stream:u32,range:std::ops::RangeInclusive<u32>,mut visit:impl FnMut(u32,f32,RgbImage)->Result<()>,
)->Result<()> {
    movie_frames(path,Some(stream),Some((*range.start(),*range.end())),Some(&mut |i,t,rgb|visit(i,t.fps(),rgb)))?;
    Ok(())
}

pub fn movie_frame(path: &Path, index: u32) -> Result<RgbImage> {
    read_movie_frame(path, None, index)?.0.context("movie frame is outside the decoded stream")
}

/// Blender image users clamp to the last decoded presentation frame.
pub fn movie_frame_clamped(path: &Path, index: u32) -> Result<RgbImage> {
    let (frame, decoded) = read_movie_frame(path, None, index)?;
    match frame {
        Some(frame) => Ok(frame),
        None => movie_frame(path, decoded - 1),
    }
}

fn read_movie_frame(path: &Path, stream:Option<u32>, index: u32) -> Result<(Option<RgbImage>, u32)> {
    let mut image = None;
    let info = movie_frames(path, stream, Some((index,index)), Some(&mut |_,_,pixels| {
        image = Some(pixels);
        Ok(())
    }))?;
    Ok((image, info.frames))
}

const DISPLAY_MATRIX:i32=5;

#[derive(Clone,Copy)]
struct MovieDisplay {
    aspect:sys::Rational,
    matrix:Option<[u8;36]>,
}

#[derive(Clone,Copy)]
struct MovieTiming {
    clock:[i32;2],
    rate:[i32;2],
    pts:i64,
    end:Option<i64>,
    display:MovieDisplay,
}

impl MovieTiming{
    fn fps(self)->f32 {
        if self.rate.iter().all(|&n|n>0){self.rate[0] as f32/self.rate[1] as f32}else{0.}
    }
}

type VisitFrame<'a> = dyn FnMut(u32, MovieTiming, RgbImage) -> Result<()> + 'a;
type VisitTrackingFrame<'a> = dyn FnMut(u32, MovieTrackingFrame) -> Result<()> + 'a;
type VisitNativeFrame<'a> = dyn FnMut(u32, MovieTiming, &Frame) -> Result<()> + 'a;

enum MovieVisitor<'a, 'b> {
    Rgb(&'a mut VisitFrame<'a>),
    Tracking(&'a mut VisitTrackingFrame<'a>),
    Native(&'a mut VisitNativeFrame<'a>,Option<&'a mut VisitFrame<'b>>),
}

/// Decoded pixels sampled on demand by the motion tracker's search windows.
pub struct MovieTrackingFrame {
    size: [u32; 2],
    pixels: TrackingPixels,
}

enum TrackingPixels {
    Rgb(RgbImage),
    Yuv420 { planes: [Vec<u8>; 3], black: f32, gain: f32, chroma: f32, kr: f32, kb: f32 },
}

impl MovieTrackingFrame {
    pub fn size(&self) -> [usize; 2] { self.size.map(|n| n as usize) }

    pub fn rgb(image: RgbImage) -> Self {
        Self { size: [image.width(), image.height()], pixels: TrackingPixels::Rgb(image) }
    }

    pub fn intensity(&self,x:usize,y:usize,weights:[f32;3])->f32 {
        let [w,h] = self.size();
        let row = h-1-y;
        match &self.pixels {
            TrackingPixels::Rgb(image) => {
                let at = (row*w+x)*3;
                let rgb = &image.as_raw()[at..at+3];
                (((f32::from(rgb[0])*(1./255.))*weights[0])
                 +((f32::from(rgb[1])*(1./255.))*weights[1]))
                 +((f32::from(rgb[2])*(1./255.))*weights[2])
            }
            TrackingPixels::Yuv420 { planes:[luma,u,v],black,gain,chroma,kr,kb } => {
                let c = row/2*(w/2)+x/2;
                let y = (f32::from(luma[row*w+x]) - black)*gain;
                let convert = |v:f32| f32::from(v.round() as u8)*(1./255.);
                if u[c] == 128 && v[c] == 128 {
                    let value=convert(y);
                    return value*weights[0]+value*weights[1]+value*weights[2];
                }
                let r = if weights[0]!=0. || weights[1]!=0. { y+2.*(1.-kr)*(f32::from(v[c])-128.)*chroma }else{0.};
                let b = if weights[2]!=0. || weights[1]!=0. { y+2.*(1.-kb)*(f32::from(u[c])-128.)*chroma }else{0.};
                let g = if weights[1]!=0. { (y-kr*r-kb*b)/(1.-kr-kb) }else{0.};
                convert(r)*weights[0]+convert(g)*weights[1]+convert(b)*weights[2]
            }
        }
    }
}

/// Session-owned demuxer and decode cursor. A forward request consumes only
/// new packets and retains any pictures emitted ahead of the requested frame.
pub struct MovieReader {
    input: Owned<Format>,
    packet: Owned<Packet>,
    decoder: Decoder,
    track: i32,
    declared: i64,
    size: [i32; 2],
    timing: MovieTiming,
    formats: [i32; 3],
    planes: [Vec<u8>; 3],
    pictures: std::collections::VecDeque<(u32, std::sync::Arc<RgbImage>)>,
    last_pts: Option<i64>,
    count: u32,
    packets: i64,
    drained: bool,
}

impl MovieReader {
    pub fn open(path: &Path, stream: u32) -> Result<Self> {
        Self::open_track(path, Some(stream))
    }

    fn open_track(path: &Path, stream: Option<u32>) -> Result<Self> {
    ensure!(
        path.is_absolute() && path.is_file(),
        "expected an absolute movie file path"
    );
    let av = sys::get()?;
    let input = open_input(av, path)?;
    let fmt = input.0;
    // SAFETY: open_input checked the stream table. The SDK owns its count
    // entries and parameters; no stream borrow survives the first read.
    let (track, declared, size, timing, decoder) = unsafe {
        let mut video = None;
        let mut number=0;
        for i in 0..(*fmt).count {
            let s = (*(*fmt).streams.add(i as usize))
                .as_ref()
                .context("missing movie stream")?;
            let p = s.params.as_ref().context("missing movie parameters")?;
            const ATTACHED_PIC: i32 = 0x400;
            if p.kind != 0 || s.disposition & ATTACHED_PIC != 0 {
                continue;
            }
            if stream.is_some_and(|n|n!=number) {number+=1;continue;}
            ensure!(video.is_none(), "ambiguous movie: multiple video tracks");
            ensure!(
                s.index == i as i32 && s.clock.iter().all(|&n| n > 0),
                "invalid video track"
            );
            video = Some((s.index, s.frames, s.clock, p));
            if stream.is_some(){break;}
        }
        let (track, declared, clock, p) = video.context("requested movie video track is unavailable")?;
        ensure!(
            [p.w, p.h]
                .iter()
                .all(|n| (1..=16384).contains(n))
                && p.w * p.h <= 64 * 1024 * 1024,
            "unsupported video raster {}x{}",
            p.w,
            p.h
        );
        let s=&**(*fmt).streams.add(track as usize);
        let aspect=if s.aspect.iter().all(|&n|n>0){s.aspect}else{p.sar};
        let matrix=if p.nb_coded_side_data>0&&!p.coded_side_data.is_null(){
            slice::from_raw_parts(p.coded_side_data,p.nb_coded_side_data as usize).iter()
                .find(|side|side.kind==DISPLAY_MATRIX && side.size==36 && !side.data.is_null())
                .map(|side|std::array::from_fn(|i|*side.data.add(i)))
        }else{None};
        let timing=MovieTiming{clock,rate:s.fps,pts:0,end:s.end_pts(),display:MovieDisplay{aspect,matrix}};
        (track, declared, [p.w, p.h], timing, Decoder::open(av, p)?)
    };
    // SAFETY: static format names, owned packet paired with its destructor.
    let (yuv, jpeg, pq, pkt) = unsafe {
        (
            (av.av_get_pix_fmt)(c"yuv420p".as_ptr()),
            (av.av_get_pix_fmt)(c"yuvj420p".as_ptr()),
            (av.av_get_pix_fmt)(c"yuv420p10le".as_ptr()),
            Owned::new((av.av_packet_alloc)(), av.av_packet_free)?,
        )
    };
        Ok(Self {
            input, packet: pkt, decoder, track, declared, size, timing, formats: [yuv, jpeg, pq],
            planes: Default::default(), pictures: Default::default(), last_pts: None,
            count: 0, packets: 0, drained: false,
        })
    }

    pub fn can_read(&self, index: u32) -> bool {
        index >= self.count || self.pictures.iter().any(|&(at, _)| at == index)
    }

    pub fn frame(&mut self, index: u32, cancelled: &dyn Fn() -> bool) -> Result<std::sync::Arc<RgbImage>> {
        let mut pictures = std::mem::take(&mut self.pictures);
        while pictures.front().is_some_and(|(at, _)| *at < index) {
            pictures.pop_front();
        }
        let result = self.advance(index, Some(index), Some(MovieVisitor::Rgb(&mut |at, _, image| {
            pictures.push_back((at, std::sync::Arc::new(image)));
            Ok(())
        })), cancelled);
        self.pictures = pictures;
        result?;
        self.pictures.front().filter(|(at, _)| *at == index).map(|(_, frame)| frame.clone())
            .context("movie frame is outside the decoded stream")
    }

    /// Visit a contiguous decode window without retaining full-size frames.
    pub fn visit_window(
        &mut self,first:u32,last:u32,cancelled:&dyn Fn()->bool,
        mut visit:impl FnMut(u32,RgbImage)->Result<()>,
    )->Result<()> {
        ensure!(self.count<=first && first<=last,"movie window precedes the decode cursor");
        self.advance(first,Some(last),Some(MovieVisitor::Rgb(&mut |index,_,pixels|visit(index,pixels))),cancelled)
    }

    pub fn visit_tracking_window(
        &mut self, first:u32, last:u32, mut visit:impl FnMut(u32,MovieTrackingFrame)->Result<()>,
    )->Result<()> {
        ensure!(self.count<=first && first<=last,"movie window precedes the decode cursor");
        self.advance(first,Some(last),Some(MovieVisitor::Tracking(&mut visit)),&||false)
    }

    fn advance(
        &mut self,
        first: u32,
        through: Option<u32>,
        mut read: Option<MovieVisitor<'_, '_>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let Self { input, packet, decoder, track, declared, size, timing, formats,
            planes, last_pts, count, packets, drained, .. } = self;
        let av = decoder.av;
        let [yuv, jpeg, pq] = *formats;
        let size = *size;
        let timing = *timing;
        let fmt = input.0;
        while !*drained && through.is_none_or(|end| *count <= end) {
            ensure!(!cancelled(), "movie request cancelled");
            let mut present = |f: &Frame| -> Result<()> {
                let index = *count;
        ensure!([f.w, f.h] == size, "video raster changed at frame {index}");
        ensure!(
            f.pts != i64::MIN && last_pts.is_none_or(|pts| f.pts >= pts),
            "invalid presentation timestamp at frame {index}"
        );
        *last_pts = Some(f.pts);
        let hdr = f.format == pq;
        let planar = !hdr && (f.format == yuv || f.format == jpeg);
        let other = if hdr || planar { None } else { PixelLayout::of(av, f.format) };
        ensure!(
            f.format >= 0
                && if hdr {
                    f.range == 1 && [f.primaries, f.transfer, f.space] == [9, 16, 9]
                } else if planar {
                    matches!(f.range, 0..=2)
                        && matches!(f.space, 1 | 2 | 5 | 6)
                        && matches!(f.transfer, 1 | 2 | 4..=7 | 13)
                } else {
                    other.is_some()
                },
            "unsupported video pixel format at frame {index}"
        );
        ensure!(
            other.is_some() || size.iter().all(|n| n % 2 == 0),
            "4:2:0 video needs even dimensions at frame {index}"
        );
        let selected = index >= first;
        let timing=MovieTiming{pts:f.pts,..timing};
        if let Some(MovieVisitor::Native(visit,_))=&mut read && selected{
            visit(index,timing,f)?;
        }
        let needs_pixels=selected&&read.is_some()&&!matches!(read,Some(MovieVisitor::Native(_,None)));
        if other.is_none() {
            pack(f, hdr, planes, needs_pixels)?;
        }
        *count = index.checked_add(1).context("too many video frames")?;
        if let Some(callback) = &mut read && needs_pixels {
            let size = size.map(|n| n as u32);
            let full = f.range == 2 || f.format == jpeg;
            if planar && let MovieVisitor::Tracking(visit) = callback {
                let (kr,kb)=if f.space==1 {(0.2126,0.0722)}else{(0.299,0.114)};
                let (black,gain,chroma)=if full {(0.,1.,1.)}else{(16.,255./219.,255./224.)};
                visit(index,MovieTrackingFrame{size,pixels:TrackingPixels::Yuv420{
                    planes:std::mem::take(planes),black,gain,chroma,kr,kb,
                }})?;
            } else {
                let data = planes.each_ref().map(Vec::as_slice);
                let rgb = if let Some(layout) = other {
                    layout.to_rgb(f, size)?
                } else if hdr {
                    color::to_rgb(size, data, hdr)?
                } else {
                    sdr_rgb(size, data, full, f.space == 1)
                };
                match callback {
                    MovieVisitor::Rgb(visit)=>visit(index,timing,rgb)?,
                    MovieVisitor::Tracking(visit)=>visit(index,MovieTrackingFrame::rgb(rgb))?,
                    MovieVisitor::Native(_,Some(visit))=>visit(index,timing,rgb)?,
                    MovieVisitor::Native(_,None)=>unreachable!(),
                }
            }
        }
        Ok(())
    };
            // SAFETY: input and packet remain owned and live throughout
            // this step. Unref the packet even when validation fails.
            unsafe {
                let rc = (av.av_read_frame)(fmt, packet.0);
                if rc == EOF {
                    *drained = true;
                    decoder.push(null(), present)?;
                    ensure!(*packets >= *declared, "truncated movie: {packets}/{declared} video packets");
                    break;
                }
                av.check(rc)?;
                    let result: Result<()> = (|| {
                    let p = &*packet.0;
                    ensure!((p.stream as u32) < (*fmt).count, "invalid movie stream index");
                    if p.stream == *track {
                        ensure!(p.flags & 2 == 0 && p.size > 0 && !p.data.is_null(), "corrupt video packet");
                        decoder.push(packet.0, &mut present)?;
                        *packets += 1;
                    }
                    Ok(())
                })();
                (av.av_packet_unref)(packet.0);
                result?;
            }
        }
        Ok(())
    }
}

fn movie_frames(
    path: &Path,
    stream: Option<u32>,
    wanted: Option<(u32,u32)>,
    mut read: Option<&mut VisitFrame<'_>>,
) -> Result<MovieInfo> {
    let mut reader = MovieReader::open_track(path, stream)?;
    // Probing deliberately avoids RGB conversion.
    let has_visitor = read.is_some();
    let mut visit = |i, timing, image| {
        if wanted.is_none_or(|(_, end)| i <= end) && let Some(callback) = &mut read {
            callback(i, timing, image)?;
        }
        Ok(())
    };
    reader.advance(wanted.map_or(0, |(first, _)| first), wanted.map(|(_, end)| end),
        has_visitor.then_some(MovieVisitor::Rgb(&mut visit)), &|| false)?;
    let frames = reader.count;
    ensure!(frames > 0, "movie has no decoded video frames");
    Ok(MovieInfo { size: reader.size.map(|n| n as u32), frames, fps: reader.timing.fps(), rate: reader.timing.rate })
}

/// A decoded pixel format other than the 4:2:0 ones the edit pipeline writes.
#[derive(Clone, Copy)]
enum PixelLayout {
    /// Byte offsets of red, green and blue in a packed pixel of `step` bytes.
    Packed { rgb: [usize; 3], step: usize },
    Gray,
    /// Planar YUV with `shift` halvings of the chroma width; `deep` samples are 10-bit.
    Planar { shift: u32, deep: bool, full: bool },
}

impl PixelLayout {
    fn of(av: &Av, format: i32) -> Option<Self> {
        use PixelLayout::{Gray, Packed, Planar};
        let packed = |rgb, step| Packed { rgb, step };
        let planar = |shift, deep, full| Planar { shift, deep, full };
        [
            (c"rgb24", packed([0, 1, 2], 3)),
            (c"bgr24", packed([2, 1, 0], 3)),
            (c"rgba", packed([0, 1, 2], 4)),
            (c"rgb0", packed([0, 1, 2], 4)),
            (c"bgra", packed([2, 1, 0], 4)),
            (c"bgr0", packed([2, 1, 0], 4)),
            (c"argb", packed([1, 2, 3], 4)),
            (c"abgr", packed([3, 2, 1], 4)),
            (c"gray", Gray),
            (c"yuv422p", planar(1, false, false)),
            (c"yuvj422p", planar(1, false, true)),
            (c"yuv444p", planar(0, false, false)),
            (c"yuvj444p", planar(0, false, true)),
            (c"yuv422p10le", planar(1, true, false)),
            (c"yuv444p10le", planar(0, true, false)),
        ]
        .into_iter()
        // SAFETY: a static format name.
        .find(|(name, _)| unsafe { (av.av_get_pix_fmt)(name.as_ptr()) } == format)
        .map(|(_, layout)| layout)
    }

    fn to_rgb(self, frame: &Frame, [w, h]: [u32; 2]) -> Result<RgbImage> {
        let plane = |i: usize, width: usize| -> Result<Vec<&[u8]>> {
            // A bottom-up picture has a negative stride from its last row in memory.
            let stride = frame.stride[i] as isize;
            ensure!(stride.unsigned_abs() >= width && !frame.data[i].is_null(), "unexpected decoder plane");
            Ok((0..h as isize)
                // SAFETY: the plane has `h` rows `stride` bytes apart; the frame outlives the borrow.
                .map(|row| unsafe { slice::from_raw_parts(frame.data[i].offset(stride * row), width) })
                .collect())
        };
        let w_bytes = w as usize;
        Ok(match self {
            Self::Packed { rgb, step } => {
                let rows = plane(0, w_bytes * step)?;
                RgbImage::from_fn(w, h, |x, y| {
                    let at = x as usize * step;
                    image::Rgb(rgb.map(|c| rows[y as usize][at + c]))
                })
            }
            Self::Gray => {
                let rows = plane(0, w_bytes)?;
                RgbImage::from_fn(w, h, |x, y| image::Rgb([rows[y as usize][x as usize]; 3]))
            }
            Self::Planar { shift, deep, full } => {
                let chroma_width = (w_bytes + (1 << shift) - 1) >> shift;
                let bytes = 1 + usize::from(deep);
                let luma = plane(0, w_bytes * bytes)?;
                let u = plane(1, chroma_width * bytes)?;
                let v = plane(2, chroma_width * bytes)?;
                let sample = |row: &[u8], x: usize| if deep {
                    f32::from(u16::from_le_bytes([row[2 * x], row[2 * x + 1]])) / 4.
                } else {
                    f32::from(row[x])
                };
                let (kr, kb) = if frame.space == 1 { (0.2126_f32, 0.0722) } else { (0.299, 0.114) };
                let (black, gain, chroma) = if full || frame.range == 2 {
                    (0., 1., 1.)
                } else {
                    (16., 255. / 219., 255. / 224.)
                };
                RgbImage::from_fn(w, h, |x, y| {
                    let (x, y) = (x as usize, y as usize);
                    let value = (sample(luma[y], x) - black) * gain;
                    let cb = (sample(u[y], x >> shift) - 128.) * chroma;
                    let cr = (sample(v[y], x >> shift) - 128.) * chroma;
                    let r = value + 2. * (1. - kr) * cr;
                    let b = value + 2. * (1. - kb) * cb;
                    let g = (value - kr * r - kb * b) / (1. - kr - kb);
                    image::Rgb([r, g, b].map(|x| x.round() as u8))
                })
            }
        })
    }
}

// Take the codes as players show them. Ordinary camera/graphics sources can
// use JPEG range or a 601 matrix. Treat untagged YUV as the conventional 601
// conversion to display RGB.
fn sdr_rgb([w, h]: [u32; 2], [y, u, v]: [&[u8]; 3], full: bool, bt709: bool) -> RgbImage {
    let (kr, kb) = if bt709 {
        (0.2126_f32, 0.0722)
    } else {
        (0.299, 0.114)
    };
    let (black, luma, chroma) = if full {
        (0., 1., 1.)
    } else {
        (16., 255. / 219., 255. / 224.)
    };
    RgbImage::from_fn(w, h, |x, row| {
        let c = ((row / 2) * (w / 2) + x / 2) as usize;
        let y = (f32::from(y[(row * w + x) as usize]) - black) * luma;
        let r = y + 2. * (1. - kr) * (f32::from(v[c]) - 128.) * chroma;
        let b = y + 2. * (1. - kb) * (f32::from(u[c]) - 128.) * chroma;
        let g = (y - kr * r - kb * b) / (1. - kr - kb);
        image::Rgb([r, g, b].map(|x| x.round() as u8))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(hdr: bool) -> Video {
        Video {
            rate: Rate::default(),
            size: [96, 64],
            hdr,
            crf: 15,
        }
    }

    #[test]
    fn reject_non_files() {
        assert!(probe_movie(Path::new("relative.mp4")).is_err());
        assert!(import_movie(&std::env::temp_dir(), |_| unreachable!()).is_err());
    }

    #[test]
    fn tracking_luma_matches_display_rgb_in_both_ranges_and_channel_subsets() {
        let size=[4,2];
        let planes=[vec![16,235,90,48,49,129,78,208],vec![70,128],vec![200,128]];
        for (kr,kb) in [(0.2126,0.0722),(0.299,0.114)]{
            for full in [false,true]{
                let (black,gain,chroma)=if full{(0.,1.,1.)}else{(16.,255./219.,255./224.)};
                let rgb=sdr_rgb(size,planes.each_ref().map(Vec::as_slice),full,kr==0.2126);
                let expected=MovieTrackingFrame::rgb(rgb);
                let actual=MovieTrackingFrame{size,pixels:TrackingPixels::Yuv420{
                    planes:planes.clone(),black,gain,chroma,kr,kb,
                }};
                for w in [[0.2126,0.7152,0.0722],[1.,0.,0.],[0.,1.,0.],[0.,0.,1.]]{
                    for y in 0..2{for x in 0..4{
                        assert!((actual.intensity(x,y,w)-expected.intensity(x,y,w)).abs()<=1e-7,
                            "({x}, {y}), full range {full}, weights {w:?}");
                    }}
                }
            }
        }
    }

    #[test]
    fn camera_ranges() {
        for (full, y, u, v) in [(true, 76, 85, 255), (false, 81, 90, 240)] {
            let image = sdr_rgb([2, 2], [&[y; 4], &[u], &[v]], full, false);
            assert!(
                image
                    .pixels()
                    .all(|p| p[0] >= 253 && p[1] <= 1 && p[2] <= 1)
            );
        }
    }

    #[test]
    #[ignore = "requires the bundled edit codec SDK"]
    fn import_masters_and_reject_damage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("master.mp4");
        for hdr in [false, true] {
            let v = video(hdr);
            let samples = v.rate.sample(5)?;
            let sound = audio(&vec![0.; 2 * samples as usize])?;
            let segment = picture(v, 5, |i| {
                Ok(RgbImage::from_pixel(
                    96,
                    64,
                    image::Rgb([40 + 40 * i as u8, 90, 160]),
                ))
            })?;
            mux(&path, v, &[segment], &sound, samples)?;
            assert_eq!(probe_movie(&path)?, 5);
            let mut i = 0;
            import_movie(&path, |frame| {
                assert_eq!(frame.dimensions(), (96, 64));
                assert!(frame[(32, 32)][0].abs_diff(40 + 40 * i) < 10);
                i += 1;
                Ok(())
            })?;
            assert_eq!(i, 5);
            decode(&path, v, 5, samples as usize, |_, _| Ok(()))?;
            let file = std::fs::OpenOptions::new().write(true).open(&path)?;
            file.set_len(file.metadata()?.len() - 128)?;
            assert!(probe_movie(&path).is_err());
            assert!(import_movie(&path, |_| Ok(())).is_err());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires the bundled edit codec SDK"]
    fn silent_mov_in_display_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("silent.mov");
        silent_mov(&path, [2; 3])?;
        assert_eq!(probe_movie(&path)?, 7);
        let project = crate::Project::open(dir.path())?;
        project.init(crate::Timeline {
            canvas: [96, 64],
            ..Default::default()
        })?;
        project.apply(0,"trim",serde_json::from_value(serde_json::json!([
            {"op":"take.add","shot":"s","take":"base","media":{"available":[0,7],"source":{"kind":"solid","rgb":[0,0,0]}}},
            {"op":"clip.set","clip":{"id":"c","shot":"s","at":[0,3],"source_in":3}},
            {"op":"media.set","shot":"s","path":"silent.mov"}
        ]))?)?;
        let cut = project.snapshot()?;
        assert_eq!(cut.selected("s")?.available, [0, 7]);
        assert_eq!(cut.clips[0].source_in, 3);
        let mut values = Vec::new();
        import_movie(&path, |image| {
            values.push(image[(0, 0)][0]);
            Ok(())
        })?;
        assert_eq!(values.len(), 7);
        assert!(values.windows(2).all(|ab| ab[0] < ab[1]), "{values:?}");
        let mut calls = 0;
        let err = import_movie(&path, |_| {
            calls += 1;
            anyhow::bail!("stop here")
        })
        .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(err.to_string(), "stop here");
        assert!(decode(&path, video(false), 7, 14000, |_, _| Ok(())).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires the bundled edit codec SDK"]
    fn bt709_video_keeps_its_codes_in_and_out() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let [source, master] = ["camera.mov", "master.mp4"].map(|name| dir.path().join(name));
        silent_mov(&source, [1, 1, 1])?;
        let read = |path: &Path| -> Result<Vec<RgbImage>> {
            let mut frames = Vec::new();
            import_movie(path, |frame| {
                frames.push(frame);
                Ok(())
            })?;
            Ok(frames)
        };
        let frames = read(&source)?;
        let codes: Vec<_> = frames.iter().map(|f| f[(48, 32)][0]).collect();
        for (i, &code) in codes.iter().enumerate() {
            let shown = (30. * i as f32 * 255. / 219.).round() as u8;
            assert!(code.abs_diff(shown) <= 2, "{codes:?}");
        }
        let v = video(false);
        let samples = v.rate.sample(7)?;
        let sound = audio(&vec![0.; 2 * samples as usize])?;
        let segment = picture(v, 7, |i| Ok(frames[i].clone()))?;
        mux(&master, v, &[segment], &sound, samples)?;
        for (frame, code) in read(&master)?.iter().zip(codes) {
            let shown = frame[(48, 32)].0;
            assert!(shown.iter().all(|c| c.abs_diff(code) <= 2), "{shown:?} {code}");
        }
        Ok(())
    }

    // The production encoder and muxer deliberately forbid B-frames. Use
    // x264 directly for a reordered, video-only QuickTime file.
    fn silent_mov(path: &Path, signal: [i32; 3]) -> Result<()> {
        let av = sys::get()?;
        let path = filename(path)?;
        let kind = Kind::Picture(video(false));
        let codec = kind.encoder(av)?;
        let mut fmt = null_mut();
        // SAFETY: as in Encoder/Writer, each SDK allocation is paired with
        // its destructor and writable frame planes have the configured shape.
        unsafe {
            av.check((av.avformat_alloc_output_context2)(
                &mut fmt,
                null_mut(),
                c"mov".as_ptr(),
                path.as_ptr(),
            ))?;
            let _writer = Writer(av, fmt);
            let stream = (av.avformat_new_stream)(fmt, null())
                .as_mut()
                .context("video stream")?;
            stream.clock = [1, 24];
            let p = stream.params.as_mut().context("video parameters")?;
            kind.configure(av, p)?;
            [p.primaries, p.transfer, p.space] = signal;
            let ctx = Owned::new((av.avcodec_alloc_context3)(codec), av.avcodec_free_context)?;
            av.check((av.avcodec_parameters_to_context)(ctx.0, p))?;
            let mut opts = Options::new(av);
            opts.set(c"flags", "+global_header")?;
            opts.set(c"time_base", "1/24")?;
            opts.set(c"x264-params", "bframes=2:b-adapt=0:scenecut=0")?;
            av.check((av.avcodec_open2)(ctx.0, codec, &mut opts.1))?;
            opts.consumed()?;
            av.check((av.avcodec_parameters_from_context)(p, ctx.0))?;
            av.check((av.avio_open)(&mut (*fmt).io, path.as_ptr(), 2))?;
            opts.set(c"video_track_timescale", "24")?;
            av.check((av.avformat_write_header)(fmt, &mut opts.1))?;
            let frame = Owned::new((av.av_frame_alloc)(), av.av_frame_free)?;
            let pkt = Owned::new((av.av_packet_alloc)(), av.av_packet_free)?;
            (*frame.0).format = kind.format(av);
            (*frame.0).w = 96;
            (*frame.0).h = 64;
            av.check((av.av_frame_get_buffer)(frame.0, 0))?;
            let mut reordered = false;
            for i in 0..=7 {
                if i < 7 {
                    av.check((av.av_frame_make_writable)(frame.0))?;
                    let f = &mut *frame.0;
                    f.pts = i;
                    for (c, value) in [16 + 30 * i as u8, 128, 128].into_iter().enumerate() {
                        let height = if c == 0 { 64 } else { 32 };
                        ptr::write_bytes(f.data[c], value, height * usize::try_from(f.stride[c])?);
                    }
                    av.check((av.avcodec_send_frame)(ctx.0, frame.0))?;
                } else {
                    av.check((av.avcodec_send_frame)(ctx.0, null()))?;
                }
                loop {
                    let rc = (av.avcodec_receive_packet)(ctx.0, pkt.0);
                    if rc == EOF || rc == AGAIN {
                        break;
                    }
                    av.check(rc)?;
                    let p = &mut *pkt.0;
                    reordered |= p.pts != p.dts;
                    p.duration = 1;
                    av.check((av.av_interleaved_write_frame)(fmt, pkt.0))?;
                }
            }
            assert!(reordered);
            av.check((av.av_write_trailer)(fmt))?;
            av.check((av.avio_closep)(&mut (*fmt).io))
        }
    }
}
