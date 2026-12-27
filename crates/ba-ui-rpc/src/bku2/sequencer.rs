use super::{BufDec, BufEnc, check};
use std::io;

pub const MAX_PREVIEW_SIDE: u32 = 2048;
pub const MAX_PCM_FRAMES: u32 = 16_384;
pub const PCM_RATE: u32 = 48_000;
pub const PCM_CHANNELS: usize = 2;
pub const WAVEFORM_BINS: u32 = 64;

#[derive(Clone,Copy,Debug,PartialEq,Eq,Hash)]
pub enum OverviewKind {
    Thumbnail {frame:i32,size:[u32;2]},
    Waveform {start_sample:i64,samples_per_bin:u32},
}

#[derive(Clone,Copy,Debug,PartialEq,Eq,Hash)]
pub struct Overview {
    pub area_uid:u64,
    pub strip:u64,
    pub kind:OverviewKind,
}

impl Overview {
    fn validate(self)->io::Result<Self> {
        match self.kind {
            OverviewKind::Thumbnail{size,..}=>check(size.iter().all(|n|(1..=MAX_PREVIEW_SIDE).contains(n)),"invalid thumbnail size")?,
            OverviewKind::Waveform{start_sample,samples_per_bin}=>check(samples_per_bin!=0
                &&start_sample.checked_add(i64::from(samples_per_bin)*i64::from(WAVEFORM_BINS)).is_some(),"invalid waveform range")?,
        }
        Ok(self)
    }

    pub(super) fn encode(self,out:&mut BufEnc)->io::Result<()> {
        self.validate()?;
        out.u64(self.area_uid);
        out.u64(self.strip);
        match self.kind {
            OverviewKind::Thumbnail{frame,size}=>{
                out.u8(0);out.u32(frame as u32);out.u32(size[0]);out.u32(size[1]);
            }
            OverviewKind::Waveform{start_sample,samples_per_bin}=>{
                out.u8(1);out.u64(start_sample as u64);out.u32(samples_per_bin);
            }
        }
        Ok(())
    }

    pub(super) fn decode(input:&mut BufDec<'_>)->io::Result<Self> {
        let area_uid=input.u64()?;
        let strip=input.u64()?;
        let kind=match input.u8()? {
            0=>OverviewKind::Thumbnail{frame:input.u32()? as i32,size:[input.u32()?,input.u32()?]},
            1=>OverviewKind::Waveform{start_sample:input.u64()? as i64,samples_per_bin:input.u32()?},
            _=>return Err(io::Error::new(io::ErrorKind::InvalidData,"unknown sequencer overview kind")),
        };
        Self{area_uid,strip,kind}.validate()
    }
}

/// The reply is a lossless QOI RGBA8 raster, including its actual size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preview {
    pub area_uid: u64,
    pub frame: i32,
    pub subframe: f32,
    pub size: [u32; 2],
}

impl Preview {
    fn validate(self) -> io::Result<Self> {
        check((0.0..1.0).contains(&self.subframe)
            && self.size.iter().all(|side| (1..=MAX_PREVIEW_SIDE).contains(side)),
            "invalid sequencer preview time or dimensions")?;
        Ok(self)
    }

    pub(super) fn encode(self, out: &mut BufEnc) -> io::Result<()> {
        let request = self.validate()?;
        out.u64(request.area_uid);
        out.u32(request.frame as u32);
        out.f32(request.subframe)?;
        out.u32(request.size[0]);
        out.u32(request.size[1]);
        Ok(())
    }

    pub(super) fn decode(input: &mut BufDec<'_>) -> io::Result<Self> {
        Self {
            area_uid: input.u64()?, frame: input.u32()? as i32,
            subframe: input.f32()?, size: [input.u32()?, input.u32()?],
        }.validate()
    }
}

/// Absolute stereo sample frames on the timeline, with frame zero at sample zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pcm {
    pub area_uid: u64,
    pub start_sample: i64,
    pub frames: u32,
}

impl Pcm {
    fn validate(self) -> io::Result<Self> {
        check((1..=MAX_PCM_FRAMES).contains(&self.frames)
            && self.start_sample.checked_add(i64::from(self.frames)).is_some(), "invalid sequencer PCM range")?;
        Ok(self)
    }

    pub(super) fn encode(self, out: &mut BufEnc) -> io::Result<()> {
        let request = self.validate()?;
        out.u64(request.area_uid);
        out.u64(request.start_sample as u64);
        out.u32(request.frames);
        Ok(())
    }

    pub(super) fn decode(input: &mut BufDec<'_>) -> io::Result<Self> {
        Self { area_uid: input.u64()?, start_sample: input.u64()? as i64, frames: input.u32()? }.validate()
    }

    pub fn response(self, samples: &[f32]) -> io::Result<Vec<u8>> {
        self.validate()?;
        check(samples.len() == self.frames as usize * PCM_CHANNELS, "invalid sequencer PCM sample count")?;
        let mut out = Vec::with_capacity(12 + std::mem::size_of_val(samples));
        out.extend_from_slice(&self.start_sample.to_le_bytes());
        out.extend_from_slice(&self.frames.to_le_bytes());
        for &sample in samples { out.extend_from_slice(&sample.to_le_bytes()); }
        Ok(out)
    }
}
