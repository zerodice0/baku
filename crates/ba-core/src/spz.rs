//! SPZ v2/v3 Gzip and v4 NGSP Gaussian splat streams.
use crate::dom::{Handle, Kind, NativeEngine, Result, ShimError};
use flate2::read::GzDecoder;
use ruzstd::decoding::StreamingDecoder;
use std::f32::consts::FRAC_1_SQRT_2;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

#[path = "spz_extensions.rs"]
mod extensions;

struct Header {
    version: u32,
    points: usize,
    degree: usize,
    fraction: u8,
    flags: u8,
    streams: u8,
}

fn format_error(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Header {
    fn read(reader: &mut impl Read, ngsp: bool) -> io::Result<Self> {
        let mut bytes = [0; 16];
        reader.read_exact(&mut bytes)?;
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let points = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if &bytes[..4] != b"NGSP" || if ngsp { version != 4 } else { !(2..=3).contains(&version) } {
            return Err(format_error("unsupported SPZ header or version"));
        }
        let streams=bytes[15];
        if points > i32::MAX as u32 || bytes[12] > 4 || bytes[13] >= 24
            || ngsp && streams < 6
        {
            return Err(format_error("invalid SPZ point count, SH degree, fractional bits, or stream count"));
        }
        Ok(Self { version, points: points as usize, degree: bytes[12] as usize, fraction: bytes[13], flags: bytes[14], streams: bytes[15] })
    }

    fn sh_count(&self) -> usize { self.degree * (self.degree + 2) }

    fn check_size(&self, limit: u64) -> io::Result<()> {
        let bytes = self.points as u64 * (56 + 12 * self.sh_count() as u64);
        if bytes > limit / 2 { return Err(format_error("SPZ point cloud exceeds the import memory limit")); }
        Ok(())
    }
}

pub(crate) struct Columns {
    pub(crate) positions: Vec<[f32; 3]>,
    pub(crate) base: Vec<[f32; 4]>,
    pub(crate) scales: Vec<[f32; 3]>,
    pub(crate) rotations: Vec<[f32; 4]>,
    pub(crate) harmonics: Vec<Vec<[f32; 3]>>,
    extensions: Vec<Extension>,
    pub(crate) custom: Vec<(String,i64,Vec<u8>)>,
}

impl Columns {
    fn new(h: &Header) -> Self {
        Self { positions: Vec::new(), base: Vec::new(), scales: Vec::new(), rotations: Vec::new(), harmonics: (0..h.sh_count()).map(|_| Vec::new()).collect(), extensions: Vec::new(), custom:Vec::new() }
    }

    fn read_column(&mut self, col: usize, h: &Header, reader: &mut impl Read) -> io::Result<()> {
        let n = h.points;
        let frac = (1u32 << h.fraction) as f32;
        let width = widths(h)[col];
        if width == 0 { return Ok(()); }
        let mut buf = [0u8; 65536];
        let batch = buf.len() / width;
        for start in (0..n).step_by(batch) {
            let end = (start + batch).min(n);
            let bytes = &mut buf[..(end - start) * width];
            reader.read_exact(bytes)?;
            for (i, b) in (start..end).zip(bytes.chunks_exact(width)) {
                match col {
                    0 => {
                        let q = |i| {
                            let s = if b[i + 2] & 128 != 0 { 255 } else { 0 };
                            i32::from_le_bytes([b[i], b[i + 1], b[i + 2], s]) as f32 / frac
                        };
                        self.positions.push([q(0), q(3), q(6)]);
                    }
                    1 => self.base.push([0.0, 0.0, 0.0, f32::from(b[0]) / 255.0]),
                    2 => for (dst, src) in self.base[i][..3].iter_mut().zip(b) {
                        *dst = (f32::from(*src) / 255.0 - 0.5) * (1.0 / 0.15);
                    },
                    3 => self.scales.push(std::array::from_fn(|j| (f32::from(b[j]) / 16.0 - 10.0).exp())),
                    4 => self.rotations.push(decode_rotation(h.version, b)),
                    _ => {
                        for (output, rgb) in self.harmonics.iter_mut().zip(b.chunks_exact(3)) {
                            output.push(std::array::from_fn(|c| (f32::from(rgb[c]) - 128.0) / 128.0));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn widths(h: &Header) -> [usize; 6] { [9, 1, 3, 3, if h.version == 2 { 3 } else { 4 }, 3 * h.sh_count()] }

fn decode_rotation(version: u32, bytes: &[u8]) -> [f32; 4] {
    let [x, y, z, w] = if version == 2 {
        let [x, y, z] = std::array::from_fn(|i| f32::from(bytes[i]) / 127.5 - 1.0);
        [x, y, z, (1.0 - (x*x + y*y + z*z)).max(0.0).sqrt()]
    } else {
        let mut p = u32::from_le_bytes(bytes.try_into().unwrap());
        let largest = (p >> 30) as usize;
        let mut out = [0.0; 4];
        let mut sum = 0.0;
        for i in (0..4).rev() {
            if i == largest { continue; }
            let sign = if p & 512 == 0 { 1.0 } else { -1.0 };
            out[i] = FRAC_1_SQRT_2 * (p & 511) as f32 / 511.0 * sign;
            sum += out[i] * out[i];
            p >>= 10;
        }
        out[largest] = (1.0 - sum).max(0.0).sqrt();
        out
    };
    [w,x,y,z]
}

// Real spherical harmonics rotation about X by +pi/2. The basis and signs match SPZ's GSplat convention.
fn rotate_band(s: &[[f32; 3]; 9], band: usize, dst: &mut [[f32; 3];9]) {
    let mut push = |i: usize, terms: &[(f32, usize)]| {
        dst[i] = std::array::from_fn(|c| terms.iter().map(|&(k, j)| k * s[j][c]).sum());
    };
    match band {
        1 => { push(0, &[(1.,1)]); push(1, &[(-1.,0)]); push(2, &[(1.,2)]); }
        2 => {
            let a = 3f32.sqrt() * 0.5;
            push(0, &[(1.,3)]); push(1, &[(-1.,1)]); push(2, &[(-0.5,2),(-a,4)]);
            push(3, &[(-1.,0)]); push(4, &[(-a,2),(0.5,4)]);
        }
        3 => {
            let a = (5f32 / 8.).sqrt(); let b = (3f32 / 8.).sqrt(); let c = 15f32.sqrt() * 0.25;
            push(0, &[(-a,3),(b,5)]); push(1, &[(-1.,1)]); push(2, &[(-b,3),(-a,5)]);
            push(3, &[(a,0),(b,2)]); push(4, &[(-0.25,4),(-c,6)]);
            push(5, &[(-b,0),(a,2)]); push(6, &[(-c,4),(0.25,6)]);
        }
        4 => {
            let a = 14f32.sqrt() * 0.25; let b = 2f32.sqrt() * 0.25; let c = 7f32.sqrt() * 0.25;
            let d = 5f32.sqrt() * 0.25; let e = 35f32.sqrt() * 0.125;
            push(0, &[(-a,5),(b,7)]); push(1, &[(-0.75,1),(c,3)]); push(2, &[(-b,5),(-a,7)]);
            push(3, &[(c,1),(0.75,3)]); push(4, &[(0.375,4),(d,6),(e,8)]);
            push(5, &[(a,0),(b,2)]); push(6, &[(d,4),(0.5,6),(-c,8)]);
            push(7, &[(-b,0),(a,2)]); push(8, &[(e,4),(-c,6),(0.125,8)]);
        }
        _ => unreachable!(),
    }
}

struct Extension { kind: u32, payload: Vec<u8> }

const COORDINATES: u32 = 0xADBE0003;

fn read_extensions(source: &mut impl Read, mut remaining: u64) -> io::Result<Vec<Extension>> {
    let mut records = Vec::new();
    loop {
        let mut header = [0u8;8];
        if source.read(&mut header[..1])?==0 { return Ok(records); }
        source.read_exact(&mut header[1..])?;
        let kind = u32::from_le_bytes(header[..4].try_into().unwrap());
        let len = u32::from_le_bytes(header[4..].try_into().unwrap());
        remaining = remaining.checked_sub(8+u64::from(len)).ok_or_else(||format_error("SPZ extension exceeds its region or import budget"))?;
        let mut payload = Vec::new();
        source.take(u64::from(len)).read_to_end(&mut payload)?;
        if payload.len()!=len as usize { return Err(format_error("truncated SPZ extension")); }
        records.push(Extension{kind,payload});
    }
}

fn coordinates(data:&Columns) -> io::Result<u32> {
    // Default SPZ is Right-Up-Back; Blender stores Right-Forward-Up.
    let mut coords=data.extensions.iter().filter(|r|r.kind==COORDINATES);
    let Some(record)=coords.next() else {return Ok(4);};
    let value=u32::from_le_bytes(record.payload.as_slice().try_into().map_err(|_|format_error("invalid SPZ coordinate descriptor"))?);
    if !(1..=16).contains(&value) || coords.next().is_some() {return Err(format_error("invalid or ambiguous SPZ coordinate system"));}
    Ok(value)
}

fn signs(source:u32) -> [f32;3] {
    let flips=(source-1) ^ (12-1);
    std::array::from_fn(|i|if flips&(1<<i)==0 {1.0} else {-1.0})
}

fn point_orientation(source:u32,[a,b,c]:[f32;3]) -> [f32;3] {
    let [x,y,z]=signs(source);
    if source<=8 {[a*x,-c*y,b*z]} else {[a*x,b*y,c*z]}
}

fn reorient(data: &mut Columns, h: &Header, source:u32) {
    if source==12 {return;}
    let rotate = source<=8;
    let [x,y,z]=signs(source);
    let q = [y*z,x*z,x*y];
    let sh = [y,z,x,x*y,y*z,1.,x*z,1.,y,x*y*z,y,z,x,z,x,x*y,y*z,x*y,y*z,1.,x*z,1.,x*z,y];
    for p in &mut data.positions {
        *p=point_orientation(source,*p);
    }
    for p in &mut data.rotations {
        let [w,a,b,c] = *p;
        *p = if rotate {[
            FRAC_1_SQRT_2*(w-a),FRAC_1_SQRT_2*(w+a)*q[0],
            FRAC_1_SQRT_2*(b-c)*q[1],FRAC_1_SQRT_2*(b+c)*q[2],
        ]} else {[w,a*q[0],b*q[1],c*q[2]]};
    }
    let mut start = 0;
    for band in 1..=h.degree {
        let width = 2*band+1;
        let cols = &mut data.harmonics[start..start+width];
        let signs = &sh[start..start+width];
        if rotate {
            for i in 0..h.points {
                let mut input = [[0.;3];9];
                let mut output = [[0.;3];9];
                for (row,col) in input.iter_mut().zip(cols.iter()) { *row=col[i]; }
                rotate_band(&input,band,&mut output);
                for ((col,row),&sign) in cols.iter_mut().zip(output).zip(signs) {
                    col[i]=row.map(|v|v*sign);
                }
            }
        } else {
            for (col,&sign) in cols.iter_mut().zip(signs) {
                if sign < 0. { for v in col { *v=v.map(|n|-n); } }
            }
        }
        start+=width;
    }
}

fn read(mut file: impl BufRead + Seek, limit: u64) -> io::Result<(Header, Columns)> {
    let ngsp = file.fill_buf()?.starts_with(b"NGSP");
    if !ngsp {
        let mut stream = BufReader::new(GzDecoder::new(file));
        let h = Header::read(&mut stream, false)?;
        h.check_size(limit)?;
        let mut data = Columns::new(&h);
        for col in 0..6 { data.read_column(col, &h, &mut stream)?; }
        if h.flags & 2 != 0 { data.extensions=read_extensions(&mut stream,limit/2)?; }
        let source=coordinates(&data)?;
        reorient(&mut data,&h,source);
        return Ok((h, data));
    }
    let h = Header::read(&mut file, true)?;
    h.check_size(limit)?;
    let mut tail = [0; 16];
    file.read_exact(&mut tail)?;
    let toc = u64::from(u32::from_le_bytes(tail[..4].try_into().unwrap()));
    let len = file.seek(SeekFrom::End(0))?;
    if toc < 32 || toc > len { return Err(format_error("invalid SPZ table offset")); }
    let mut data = Columns::new(&h);
    if h.flags & 2 != 0 {
        file.seek(SeekFrom::Start(32))?;
        data.extensions=read_extensions(&mut (&mut file).take(toc-32),(toc-32).min(limit/2))?;
    }
    let mut at = toc + 16 * u64::from(h.streams);
    if at > len { return Err(format_error("truncated SPZ stream table")); }
    file.seek(SeekFrom::Start(toc))?;
    let mut streams = [(0, 0); 6];
    for (i, width) in widths(&h).into_iter().enumerate() {
        let mut entry = [0; 16];
        file.read_exact(&mut entry)?;
        let compressed = u64::from_le_bytes(entry[..8].try_into().unwrap());
        let uncompressed = u64::from_le_bytes(entry[8..].try_into().unwrap());
        if uncompressed != h.points as u64 * width as u64 {
            return Err(format_error("invalid SPZ attribute stream length"));
        }
        streams[i] = (at, compressed);
        at = at.checked_add(compressed).filter(|end| *end <= len)
            .ok_or_else(|| format_error("SPZ stream extends past end of file"))?;
    }
    let source=coordinates(&data)?;
    let mut last_stream=None;
    for (col, (pos, len)) in streams.into_iter().enumerate() {
        if len==0 && (h.points==0 || widths(&h)[col]==0) {continue;}
        file.seek(SeekFrom::Start(pos))?;
        let stream=(&mut file).take(len);
        let mut reader=StreamingDecoder::new_with_max_window_size(stream,limit.min(128<<20)).map_err(io::Error::other)?;
        data.read_column(col,&h,&mut reader)?;
        if reader.read(&mut [0])?!=0 {return Err(format_error("excess SPZ core stream data"));}
        last_stream=Some((pos,len,len-reader.get_ref().limit()));
    }
    if let Some(stream)=last_stream {
        data.custom=extensions::columns(&data.extensions,&mut file,stream,h.points,source,limit);
    }
    reorient(&mut data,&h,source);
    Ok((h, data))
}

pub(crate) fn read_geometry(input: impl Read + Seek, limit: u64) -> io::Result<Columns> {
    read_checked(input, limit).map(|(_, columns)| columns)
}

fn read_checked(input: impl Read + Seek, limit: u64) -> io::Result<(Header, Columns)> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(BufReader::new(input), limit)))
        .map_err(|_| format_error("invalid SPZ compression stream"))?
}

/// Import a validated SPZ stream and make the new splat object the active selection.
pub fn import(engine: &mut NativeEngine, input: impl Read + Seek, name: &str, collection: Handle, limit: u64) -> Result<()> {
    let (header, data) = read_checked(input, limit)
        .map_err(|e| ShimError::value(format!("SPZ Read: {e}")))?;
    engine.transaction(|e| {
        let cloud = e.create(Kind::PointCloud, name)?;
        e.pointcloud_upload_gaussians(cloud, data.positions, data.base, data.scales, data.rotations, data.harmonics, data.custom)?;
        if header.flags & 1 != 0 { e.idprop_set(cloud,"spz_antialiased",serde_json::Value::Bool(true))?; }
        for (index, record) in data.extensions.into_iter().enumerate() {
            if let Some((key,value))=extensions::metadata(&record) {
                e.idprop_set(cloud,key,value)?;
            }
            e.idprop_set_bytes(cloud,&format!("spz_ext_{index}_{:08x}",record.kind),&record.payload)?;
        }
        let object = e.create_unlinked_object(name, Some(cloud))?;
        e.link_object(collection, object)?;
        e.select(&[object], Some(object))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::{Cursor, Write};

    #[test]
    fn version_three_coordinates_rotation_and_harmonics() -> io::Result<()> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(b"NGSP\x03\0\0\0\x01\0\0\0\x01\x01\0\0")?;
        encoder.write_all(&[2,0,0, 4,0,0, 250,255,255])?;
        encoder.write_all(&[255, 0,128,255, 160,160,160, 0,0,0,192])?;
        encoder.write_all(&[192,192,192, 160,160,160, 128,128,128])?;
        let (_, columns) = read(Cursor::new(encoder.finish()?),1 << 20)?;
        assert_eq!(columns.positions, [[1., 3., 2.]]);
        assert_eq!(columns.base[0][3], 1.);
        assert_eq!(columns.scales, [[1.; 3]]);
        assert_eq!(columns.rotations, [[FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0., 0.]]);
        assert_eq!(columns.harmonics, [vec![[0.25; 3]], vec![[-0.5; 3]], vec![[0.; 3]]]);
        Ok(())
    }
}
