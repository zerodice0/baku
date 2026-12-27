//! WOFF and WOFF2 containers, unpacked to the SFNT font FreeType reads from them.

use std::borrow::Cow;
use std::io::Read;

/// The SFNT font or collection held by `data`: WOFF and WOFF2 are unpacked, anything else is
/// returned as it is. `None` for a damaged container.
pub(super) fn sfnt(data: &[u8]) -> Option<Cow<'_, [u8]>> {
    match data.get(..4) {
        Some(b"wOFF") => woff(data).map(Cow::Owned),
        Some(b"wOF2") => woff2(data).map(Cow::Owned),
        _ => Some(Cow::Borrowed(data)),
    }
}

type Tag = [u8; 4];

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.array()?))
    }
    fn i16(&mut self) -> Option<i16> {
        Some(i16::from_be_bytes(self.array()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.array()?))
    }
    fn len(&mut self) -> Option<usize> {
        usize::try_from(self.u32()?).ok()
    }
    /// `255UInt16`.
    fn short(&mut self) -> Option<u16> {
        Some(match self.u8()? {
            253 => self.u16()?,
            255 => u16::from(self.u8()?) + 253,
            254 => u16::from(self.u8()?) + 506,
            code => code.into(),
        })
    }
    /// `UIntBase128`.
    fn base128(&mut self) -> Option<usize> {
        let mut value = 0u32;
        for i in 0..5 {
            let byte = self.u8()?;
            if (i == 0 && byte == 0x80) || value & 0xfe00_0000 != 0 {
                return None;
            }
            value = value << 7 | u32::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                return usize::try_from(value).ok();
            }
        }
        None
    }
}

/// Exactly `len` bytes of a compressed stream; nothing is allocated from the declared size.
fn inflate(source: impl Read, len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    source.take(len as u64 + 1).read_to_end(&mut out).ok()?;
    (out.len() == len).then_some(out)
}

fn woff(data: &[u8]) -> Option<Vec<u8>> {
    let mut header = Cursor(data.get(4..)?);
    let flavor = header.array()?;
    header.take(4)?;
    let count = header.u16()?;
    let mut directory = Cursor(data.get(44..)?);
    let mut tables = Vec::with_capacity(count.into());
    for _ in 0..count {
        let tag: Tag = directory.array()?;
        let (offset, packed, len) = (directory.len()?, directory.len()?, directory.len()?);
        directory.take(4)?;
        let bytes = data.get(offset..offset.checked_add(packed)?)?;
        let table = if packed < len {
            Cow::Owned(inflate(flate2::read::ZlibDecoder::new(bytes), len)?)
        } else {
            Cow::Borrowed(bytes)
        };
        tables.push((tag, table));
    }
    let tables: Vec<_> = tables.iter().map(|(tag, table)| (*tag, table.as_ref())).collect();
    assemble(&[(flavor, (0..tables.len()).collect())], &tables, false)
}

const KNOWN: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm",
    b"glyf", b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern",
    b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC",
    b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar",
    b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty",
    b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat",
    b"Gloc", b"Feat", b"Sill",
];

struct Entry {
    tag: Tag,
    transform: Option<u8>,
    /// Length within the decompressed stream.
    stored: usize,
}

fn woff2(data: &[u8]) -> Option<Vec<u8>> {
    let mut header = Cursor(data.get(4..)?);
    let flavor: Tag = header.array()?;
    header.take(4)?;
    let count = header.u16()?;
    header.take(6)?;
    let compressed = header.len()?;
    let mut directory = Cursor(data.get(48..)?);
    let mut entries = Vec::with_capacity(count.into());
    let mut total = 0usize;
    for _ in 0..count {
        let flags = directory.u8()?;
        let tag: Tag = match flags & 0x3f {
            0x3f => directory.array()?,
            index => **KNOWN.get(usize::from(index))?,
        };
        let version = flags >> 6;
        let null = if matches!(&tag, b"glyf" | b"loca") { 3 } else { 0 };
        let transform = (version != null).then_some(version);
        if transform.is_some()
            && !matches!((&tag, version), (b"glyf" | b"loca", 0) | (b"hmtx", 1))
        {
            return None;
        }
        let original = directory.base128()?;
        let stored = if transform.is_some() { directory.base128()? } else { original };
        total = total.checked_add(stored)?;
        entries.push(Entry { tag, transform, stored });
    }
    let collection = &flavor == b"ttcf";
    let fonts = if collection {
        directory.take(4)?;
        let fonts = directory.short()?;
        (0..fonts)
            .map(|_| {
                let tables = directory.short()?;
                let flavor: Tag = directory.array()?;
                let indices = (0..tables)
                    .map(|_| Some(usize::from(directory.short()?)).filter(|&i| i < entries.len()))
                    .collect::<Option<Vec<_>>>()?;
                Some((flavor, indices))
            })
            .collect::<Option<Vec<_>>>()?
    } else {
        vec![(flavor, (0..entries.len()).collect())]
    };
    let stream = directory.0.get(..compressed)?;
    let stream = inflate(brotli_decompressor::Decompressor::new(stream, 1 << 16), total)?;
    let mut stream = Cursor(&stream);
    let mut tables: Vec<Cow<'_, [u8]>> = Vec::with_capacity(entries.len());
    // The `loca` and the glyph left edges rebuilt with each transformed `glyf`.
    let mut outlines: Vec<(usize, Vec<u8>, Vec<i16>)> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let bytes = stream.take(entry.stored)?;
        tables.push(match (&entry.tag, entry.transform) {
            (b"glyf", Some(_)) => {
                let glyphs = glyf(bytes)?;
                outlines.push((index, glyphs.loca, glyphs.x_min));
                Cow::Owned(glyphs.glyf)
            }
            (b"loca", Some(_)) => {
                // `loca` follows the `glyf` it was built from.
                let (_, loca, _) = outlines.last_mut()?;
                if entry.stored != 0 || loca.is_empty() {
                    return None;
                }
                Cow::Owned(std::mem::take(loca))
            }
            _ => Cow::Borrowed(bytes),
        });
    }
    for (index, entry) in entries.iter().enumerate() {
        if entry.tag != *b"hmtx" || entry.transform.is_none() {
            continue;
        }
        let (_, indices) = fonts.iter().find(|(_, indices)| indices.contains(&index))?;
        let find = |tag: &[u8; 4]| indices.iter().copied().find(|&i| &entries[i].tag == tag);
        let glyf = find(b"glyf")?;
        let (_, _, x_min) = outlines.iter().find(|(i, ..)| *i == glyf)?;
        let metrics = Cursor(tables[find(b"hhea")?].get(34..)?).u16()?;
        tables[index] = Cow::Owned(hmtx(&tables[index], metrics.into(), x_min)?);
    }
    // The rebuilt `loca` has 32-bit offsets.
    if !outlines.is_empty() {
        for (index, entry) in entries.iter().enumerate() {
            if entry.tag == *b"head" {
                let head = tables[index].to_mut();
                head.get_mut(50..52)?.copy_from_slice(&1u16.to_be_bytes());
            }
        }
    }
    let tables: Vec<_> =
        entries.iter().zip(&tables).map(|(entry, table)| (entry.tag, table.as_ref())).collect();
    assemble(&fonts, &tables, collection)
}

struct Glyphs {
    glyf: Vec<u8>,
    loca: Vec<u8>,
    x_min: Vec<i16>,
}

/// Rebuild `glyf` and `loca` from the streams of the WOFF2 glyph transform.
fn glyf(data: &[u8]) -> Option<Glyphs> {
    let mut header = Cursor(data);
    header.take(2)?;
    let options = header.u16()?;
    let count = usize::from(header.u16()?);
    header.take(2)?;
    let mut sizes = [0; 7];
    for size in &mut sizes {
        *size = header.len()?;
    }
    let mut stream = |i: usize| header.take(sizes[i]).map(Cursor);
    let mut contours = stream(0)?;
    let mut points = stream(1)?;
    let mut flags = stream(2)?;
    let mut glyphs = stream(3)?;
    let mut composites = stream(4)?;
    let mut boxes = stream(5)?;
    let mut instructions = stream(6)?;
    let overlaps = if options & 1 != 0 { header.take(count.div_ceil(8))? } else { &[] };
    let explicit = boxes.take(count.div_ceil(32) * 4)?;
    let bit = |bits: &[u8], i: usize| bits.get(i / 8).is_some_and(|b| b & (0x80 >> (i % 8)) != 0);
    let mut out = Glyphs {
        glyf: Vec::new(),
        loca: Vec::with_capacity((count + 1) * 4),
        x_min: Vec::with_capacity(count),
    };
    let mut ends = Vec::new();
    let mut outline = Vec::new();
    for index in 0..count {
        out.loca.extend_from_slice(&u32::try_from(out.glyf.len()).ok()?.to_be_bytes());
        let number = contours.i16()?;
        let bounds = if bit(explicit, index) {
            Some([boxes.i16()?, boxes.i16()?, boxes.i16()?, boxes.i16()?])
        } else {
            None
        };
        let x_min = match number {
            0 => {
                if bounds.is_some() {
                    return None;
                }
                0
            }
            -1 => {
                // A composite carries its box; its components are stored as `glyf` has them.
                let bounds = bounds?;
                let start = composites.0;
                let mut instructed = false;
                loop {
                    let flags = composites.u16()?;
                    let arguments = if flags & 1 != 0 { 4 } else { 2 };
                    let scale = if flags & 8 != 0 {
                        2
                    } else if flags & 64 != 0 {
                        4
                    } else if flags & 128 != 0 {
                        8
                    } else {
                        0
                    };
                    composites.take(2 + arguments + scale)?;
                    instructed |= flags & 256 != 0;
                    if flags & 32 == 0 {
                        break;
                    }
                }
                out.glyf.extend_from_slice(&number.to_be_bytes());
                out.glyf.extend(bounds.iter().flat_map(|v| v.to_be_bytes()));
                out.glyf.extend_from_slice(&start[..start.len() - composites.0.len()]);
                if instructed {
                    let len = glyphs.short()?;
                    out.glyf.extend_from_slice(&len.to_be_bytes());
                    out.glyf.extend_from_slice(instructions.take(len.into())?);
                }
                bounds[0]
            }
            1.. => {
                ends.clear();
                outline.clear();
                let mut total = 0usize;
                for _ in 0..number {
                    total += usize::from(points.short()?);
                    ends.push(u16::try_from(total.checked_sub(1)?).ok()?);
                }
                let mut point = [0i32; 2];
                for flag in flags.take(total)? {
                    let [dx, dy] = triplet(flag & 0x7f, &mut glyphs)?;
                    point = [point[0].checked_add(dx)?, point[1].checked_add(dy)?];
                    outline.push((flag & 0x80 == 0, point));
                }
                let bounds = match bounds {
                    Some(bounds) => bounds,
                    None => {
                        let mut min = outline.first()?.1;
                        let mut max = min;
                        for (_, p) in &outline {
                            min = [min[0].min(p[0]), min[1].min(p[1])];
                            max = [max[0].max(p[0]), max[1].max(p[1])];
                        }
                        let narrow = |v: i32| i16::try_from(v).ok();
                        [narrow(min[0])?, narrow(min[1])?, narrow(max[0])?, narrow(max[1])?]
                    }
                };
                out.glyf.extend_from_slice(&number.to_be_bytes());
                out.glyf.extend(bounds.iter().flat_map(|v| v.to_be_bytes()));
                out.glyf.extend(ends.iter().flat_map(|v| v.to_be_bytes()));
                let len = glyphs.short()?;
                out.glyf.extend_from_slice(&len.to_be_bytes());
                out.glyf.extend_from_slice(instructions.take(len.into())?);
                simple_points(&outline, bit(overlaps, index), &mut out.glyf)?;
                bounds[0]
            }
            _ => return None,
        };
        out.x_min.push(x_min);
        out.glyf.resize(out.glyf.len().next_multiple_of(4), 0);
    }
    out.loca.extend_from_slice(&u32::try_from(out.glyf.len()).ok()?.to_be_bytes());
    Some(out)
}

/// One point delta of the WOFF2 triplet coding.
fn triplet(flag: u8, stream: &mut Cursor<'_>) -> Option<[i32; 2]> {
    let flag = i32::from(flag);
    let sign = |flag: i32, value: i32| if flag & 1 != 0 { value } else { -value };
    let size = match flag {
        ..84 => 1,
        84..120 => 2,
        120..124 => 3,
        _ => 4,
    };
    let data = stream.take(size)?;
    let byte = |i: usize| i32::from(data[i]);
    Some(if flag < 10 {
        [0, sign(flag, ((flag & 14) << 7) + byte(0))]
    } else if flag < 20 {
        [sign(flag, (((flag - 10) & 14) << 7) + byte(0)), 0]
    } else if flag < 84 {
        let base = flag - 20;
        [
            sign(flag, 1 + (base & 0x30) + (byte(0) >> 4)),
            sign(flag >> 1, 1 + ((base & 0x0c) << 2) + (byte(0) & 0x0f)),
        ]
    } else if flag < 120 {
        let base = flag - 84;
        [
            sign(flag, 1 + ((base / 12) << 8) + byte(0)),
            sign(flag >> 1, 1 + (((base % 12) >> 2) << 8) + byte(1)),
        ]
    } else if flag < 124 {
        [
            sign(flag, (byte(0) << 4) + (byte(1) >> 4)),
            sign(flag >> 1, ((byte(1) & 0x0f) << 8) + byte(2)),
        ]
    } else {
        [sign(flag, (byte(0) << 8) + byte(1)), sign(flag >> 1, (byte(2) << 8) + byte(3))]
    })
}

/// The flags and coordinates of a simple glyph.
fn simple_points(points: &[(bool, [i32; 2])], overlap: bool, out: &mut Vec<u8>) -> Option<()> {
    let mut last = [0; 2];
    let deltas = points
        .iter()
        .map(|&(_, p)| {
            let delta = [i16::try_from(p[0] - last[0]).ok()?, i16::try_from(p[1] - last[1]).ok()?];
            last = p;
            Some(delta)
        })
        .collect::<Option<Vec<_>>>()?;
    // (short bit, same-or-positive bit) per axis.
    const AXES: [(u8, u8); 2] = [(2, 16), (4, 32)];
    for (i, (&(on, _), delta)) in points.iter().zip(&deltas).enumerate() {
        let mut flag = u8::from(on);
        if i == 0 && overlap {
            flag |= 64;
        }
        for (&value, (short, same)) in delta.iter().zip(AXES) {
            if value == 0 {
                flag |= same;
            } else if value.unsigned_abs() < 256 {
                flag |= short | if value > 0 { same } else { 0 };
            }
        }
        out.push(flag);
    }
    for axis in 0..2 {
        for delta in &deltas {
            let value = delta[axis];
            if value == 0 {
            } else if value.unsigned_abs() < 256 {
                out.push(value.unsigned_abs() as u8);
            } else {
                out.extend_from_slice(&value.to_be_bytes());
            }
        }
    }
    Some(())
}

/// `hmtx` whose left side bearings were left out in favour of the glyph boxes.
fn hmtx(data: &[u8], metrics: usize, x_min: &[i16]) -> Option<Vec<u8>> {
    let mut data = Cursor(data);
    let flags = data.u8()?;
    let rest = x_min.len().checked_sub(metrics)?;
    let mut advances = Cursor(data.take(metrics * 2)?);
    let mut proportional = Cursor(if flags & 1 == 0 { data.take(metrics * 2)? } else { &[] });
    let mut trailing = Cursor(if flags & 2 == 0 { data.take(rest * 2)? } else { &[] });
    let mut out = Vec::with_capacity(metrics * 4 + rest * 2);
    for (index, &edge) in x_min.iter().enumerate() {
        let bearing = if index < metrics {
            out.extend_from_slice(&advances.array::<2>()?);
            if flags & 1 == 0 { proportional.i16()? } else { edge }
        } else if flags & 2 == 0 {
            trailing.i16()?
        } else {
            edge
        };
        out.extend_from_slice(&bearing.to_be_bytes());
    }
    Some(out)
}

fn checksum(data: &[u8]) -> u32 {
    let (words, tail) = data.as_chunks::<4>();
    let mut last = [0; 4];
    last[..tail.len()].copy_from_slice(tail);
    words.iter().chain([&last]).fold(0, |sum, word| sum.wrapping_add(u32::from_be_bytes(*word)))
}

/// Write one font, or a collection whose fonts index into shared tables.
fn assemble(fonts: &[(Tag, Vec<usize>)], tables: &[(Tag, &[u8])], collection: bool) -> Option<Vec<u8>> {
    let mut start = if collection { 12 + fonts.len() * 4 } else { 0 };
    let directories: Vec<usize> = fonts
        .iter()
        .map(|(_, indices)| {
            let at = start;
            start += 12 + indices.len() * 16;
            at
        })
        .collect();
    let mut offsets = Vec::with_capacity(tables.len());
    for (_, table) in tables {
        offsets.push(start);
        start = start.checked_add(table.len().next_multiple_of(4))?;
    }
    let narrow = |v: usize| u32::try_from(v).ok().map(u32::to_be_bytes);
    let mut out = Vec::new();
    out.try_reserve_exact(start).ok()?;
    if collection {
        out.extend_from_slice(b"ttcf\0\x01\0\0");
        out.extend_from_slice(&narrow(fonts.len())?);
        for &directory in &directories {
            out.extend_from_slice(&narrow(directory)?);
        }
    }
    for (flavor, indices) in fonts {
        let count = u16::try_from(indices.len()).ok().filter(|&n| n != 0 && n < 4096)?;
        let power = count.ilog2() as u16;
        out.extend_from_slice(flavor);
        out.extend_from_slice(&count.to_be_bytes());
        out.extend_from_slice(&((1u16 << power) * 16).to_be_bytes());
        out.extend_from_slice(&power.to_be_bytes());
        out.extend_from_slice(&((count - (1 << power)) * 16).to_be_bytes());
        let mut sorted = indices.clone();
        sorted.sort_unstable_by_key(|&i| tables[i].0);
        for i in sorted {
            let (tag, table) = tables[i];
            out.extend_from_slice(&tag);
            out.extend_from_slice(&checksum(table).to_be_bytes());
            out.extend_from_slice(&narrow(offsets[i])?);
            out.extend_from_slice(&narrow(table.len())?);
        }
    }
    for (_, table) in tables {
        out.extend_from_slice(table);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Some(out)
}
