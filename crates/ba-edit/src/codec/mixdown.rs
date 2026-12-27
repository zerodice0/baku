use super::*;

pub struct MixdownFormat<'a> {
    pub container: &'a str,
    pub codec: &'a str,
    pub sample_format: &'a str,
    pub rate: i32,
    pub channels: i32,
    pub bitrate: i64,
    pub accuracy: usize,
}

struct Output<'a> { av:&'a Av, raw:*mut Format }
impl Drop for Output<'_>{
    fn drop(&mut self){
        // The dynamic AVIO buffer is independent of the format context.
        unsafe {
            if !(*self.raw).io.is_null(){let mut data=null_mut();(self.av.avio_close_dyn_buf)((*self.raw).io,&mut data);(self.av.av_free)(data.cast());}
            (self.av.avformat_free_context)(self.raw);
        }
    }
}
fn pcm_codec(name:&str)->Result<(&'static CStr,i32)>{
    Ok(match name{
        "U8"=>(c"pcm_u8",0),"S16"=>(c"pcm_s16le",1),"S24"=>(c"pcm_s24le",2),"S32"=>(c"pcm_s32le",2),"F32"=>(c"pcm_f32le",3),"F64"=>(c"pcm_f64le",4),
        _=>anyhow::bail!("unknown PCM sample format {name:?}"),
    })
}

pub fn encode_mixdown(pcm:&[f32],cfg:&MixdownFormat<'_>)->Result<Vec<u8>>{
    let container=match cfg.container{
        "WAV"=>c"wav","FLAC"=>c"flac","OGG"=>c"ogg","MATROSKA"=>c"matroska","AAC"=>c"adts","AC3"=>c"ac3","MP2"=>c"mp2","MP3"=>c"mp3",_=>anyhow::bail!("unknown audio container"),
    };
    let (codec,format)=match cfg.codec{
        "PCM"=>pcm_codec(cfg.sample_format)?,"AAC"=>(c"aac",8),"MP2"=>(c"mp2",1),"AC3"=>(c"ac3",8),"MP3"=>(c"libmp3lame",if cfg.sample_format=="S32"{7}else{6}),"FLAC"=>(c"flac",if cfg.sample_format=="S24"||cfg.sample_format=="S32"{2}else{1}),"VORBIS"=>(c"libvorbis",8),"OPUS"=>(c"libopus",3),_=>anyhow::bail!("unknown audio codec"),
    };
    ensure!((1..=8).contains(&cfg.channels) && cfg.rate>0 && cfg.accuracy>0,"invalid mixdown sample specification");
    let ch=cfg.channels as usize;
    // FFmpeg's channel-count defaults differ from Audaspace for 2.1, quad, and
    // the back-channel variants of 5.0, 5.1 and 6.1.
    let mask = [0x4, 0x3, 0xb, 0x33, 0x37, 0x3f, 0x13f, 0x63f][ch - 1];
    ensure!(pcm.len()%ch==0,"partial interleaved sample");
    let av=sys::get()?;
    // SAFETY: All structures are FFmpeg allocations at the verified ABI. Writes stay inside buffers allocated by av_frame_get_buffer.
    unsafe {
        let mut f=null_mut();
        av.check((av.avformat_alloc_output_context2)(&mut f,null_mut(),container.as_ptr(),null()))?;
        ensure!(!f.is_null(),"unable to allocate audio container");
        let output=Output{av,raw:f};
        let encoder=(av.avcodec_find_encoder_by_name)(codec.as_ptr());
        ensure!(!encoder.is_null(),"FFmpeg bundle does not expose {}",codec.to_string_lossy());
        let ctx=Owned::new((av.avcodec_alloc_context3)(encoder),av.avcodec_free_context)?;
        let params=Owned::new((av.avcodec_parameters_alloc)(),av.avcodec_parameters_free)?;
        let p=&mut *params.0;
        p.kind=1;p.id=(*encoder).id;p.format=format;p.bitrate=cfg.bitrate;p.sample_rate=cfg.rate;
        av.check((av.av_channel_layout_from_mask)(&mut p.layout, mask))?;
        av.check((av.avcodec_parameters_to_context)(ctx.0,params.0))?;
        let mut opts=Options::new(av);
        opts.set(c"time_base",&format!("1/{}",cfg.rate))?;
        opts.set(c"flags","+global_header")?;
        av.check((av.avcodec_open2)(ctx.0,encoder,&mut opts.1))?;
        let stream=(av.avformat_new_stream)(f,encoder);
        ensure!(!stream.is_null(),"unable to allocate audio stream");
        av.check((av.avcodec_parameters_from_context)((*stream).params,ctx.0))?;
        let frame_size=(*(*stream).params).frame_size as usize;
        let clock=[1,cfg.rate];(*stream).clock=clock;
        av.check((av.avio_open_dyn_buf)(&mut (*f).io))?;
        av.check((av.avformat_write_header)(f,null_mut()))?;
        let chunk=if frame_size!=0{frame_size}else{cfg.accuracy};
        let samples=pcm.len()/ch;
        if samples>0 {
            let frame=Owned::new((av.av_frame_alloc)(),av.av_frame_free)?;
            let out=&mut *frame.0;out.format=format;out.samples=i32::try_from(chunk.min(samples))?;out.sample_rate=cfg.rate;
            av.check((av.av_channel_layout_from_mask)(&mut out.layout, mask))?;
            av.check((av.av_frame_get_buffer)(frame.0,0))?;
            let packet=Owned::new((av.av_packet_alloc)(),av.av_packet_free)?;
            let push=|frame:*const Frame|->Result<()>{
                av.check((av.avcodec_send_frame)(ctx.0,frame))?;
                loop{
                    let rc=(av.avcodec_receive_packet)(ctx.0,packet.0);
                    if rc==AGAIN||rc==EOF{break;}
                    av.check(rc)?;
                    (*packet.0).stream=(*stream).index;
                    (av.av_packet_rescale_ts)(packet.0,clock,(*stream).clock);
                    av.check((av.av_interleaved_write_frame)(f,packet.0))?;
                }
                Ok(())
            };
            let mut last=0;
            for start in (0..samples).step_by(chunk){
                last=start;
                fill(av,frame.0,format,&pcm[start*ch..(start+chunk).min(samples)*ch],ch,start)?;
                push(frame.0)?;
            }
            // Audaspace's variable-frame writer keeps the final PCM block pending
            // after already writing it. Its destructor writes that same block once more.
            if cfg.codec=="PCM" && frame_size==0 {
                fill(av,frame.0,format,&pcm[last*ch..],ch,samples)?;
                push(frame.0)?;
            }
            push(null())?;
        }
        av.check((av.av_write_trailer)(f))?;
        let mut ptr=null_mut();let n=(av.avio_close_dyn_buf)((*f).io,&mut ptr);(*f).io=null_mut();
        av.check(n)?;
        let bytes=if n>0&&!ptr.is_null(){slice::from_raw_parts(ptr,n as usize).to_vec()}else{Vec::new()};
        (av.av_free)(ptr.cast());
        drop(output);
        Ok(bytes)
    }
}

unsafe fn fill(av:&Av,out:*mut Frame,format:i32,pcm:&[f32],ch:usize,pts:usize)->Result<()>{
    // SAFETY: format and channel count agree with the allocation; the final frame
    // only decreases the number of valid samples before sending it.
    unsafe{
        av.check((av.av_frame_make_writable)(out))?;
        let f=&mut *out;f.samples=i32::try_from(pcm.len()/ch)?;f.pts=i64::try_from(pts)?;
        let planar=format>=5;
        let base=if planar{format-5}else{format};
        let width=[1,2,4,4,8][base as usize];
        let count=if planar{pcm.len()/ch}else{pcm.len()};
        for plane in 0..if planar{ch}else{1}{
            ensure!(!f.data[plane].is_null()&&f.stride[0]>=i32::try_from(count*width)?,"invalid audio plane");
            let dst=slice::from_raw_parts_mut(f.data[plane],count*width);
            for (i,bytes) in dst.chunks_exact_mut(width).enumerate(){
                let x=pcm[if planar{i*ch+plane}else{i}];
                match base{
                    0=>bytes[0]=if x>=1.{255}else{((x+1.)*127.) as u8},
                    1=>bytes.copy_from_slice(&(if x<=-1.{i16::MIN}else{(x*32767.) as i16}).to_ne_bytes()),
                    2=>bytes.copy_from_slice(&(if x<=-1.{i32::MIN}else{(f64::from(x)*2147483647.) as i32}).to_ne_bytes()),
                    3=>bytes.copy_from_slice(&x.to_ne_bytes()),
                    4=>bytes.copy_from_slice(&f64::from(x).to_ne_bytes()),
                    _=>unreachable!(),
                }
            }
        }
    }
    Ok(())
}
