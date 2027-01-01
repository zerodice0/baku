//! The slice path borrows raw data. The reader path decompresses directly
//! into the backing store, including Blender's concatenated zstd frames.
use crate::{Error, Result};
use flate2::read::MultiGzDecoder;
use rayon::prelude::*;
use ruzstd::{
    decoding::{FrameDecoder, StreamingDecoder},
    encoding::{CompressionLevel, compress},
};
use std::{
    borrow::Cow,
    cell::RefCell,
    io::{self, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind},
};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Compression {
    Raw,
    Zstd,
}

pub(crate) fn decode(input: &[u8], limit: usize) -> Result<Cow<'_, [u8]>> {
    if input.starts_with(b"BLENDER") {
        return Ok(Cow::Borrowed(input));
    }
    if let Some(result) = catch_unwind(|| seekable(input, limit))
        .map_err(|_| Error::Invalid("invalid seekable stream"))?
    {
        return result.map(Cow::Owned);
    }
    read(input, limit).map(Cow::Owned)
}

pub(crate) fn encode(input: &[u8], mode: Compression) -> Result<Vec<u8>> {
    match mode {
        Compression::Raw => Ok(input.to_vec()),
        Compression::Zstd => {
            let mut bytes = Vec::new();
            write_zstd(input, &mut bytes)?;
            Ok(bytes)
        }
    }
}

pub(crate) const FRAME: usize = 1 << 20;
/// Shorter frames are recompressed with their neighbours rather than carried over, so that
/// repeated saves do not fragment the stream.
const REUSE_MIN: u32 = 64 << 10;

/// One frame of a seekable stream: where it decodes to and where its compressed bytes lie.
#[derive(Clone, Copy)]
pub(crate) struct Frame {
    at: usize,
    pub(crate) len: u32,
    from: usize,
    size: u32,
}

impl Frame {
    pub(crate) fn end(&self) -> usize {
        self.at + self.len as usize
    }
}

/// The frames of a stream that carries a seek table (zstd contrib/seekable_format) covering it.
pub(crate) fn seek_table(input: &[u8]) -> Option<Vec<Frame>> {
    let word = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().unwrap());
    let footer = input.last_chunk::<9>()?;
    if footer[4..] != [0, 0xb1, 0xea, 0x92, 0x8f] {
        return None;
    }
    let n = word(&footer[..4]) as usize;
    let start = input.len().checked_sub(n.checked_mul(8)?.checked_add(17)?)?;
    let table = &input[start..];
    if table[..4] != [0x5e, 0x2a, 0x4d, 0x18] || word(&table[4..8]) as usize != n * 8 + 9 {
        return None;
    }
    let (mut at, mut from) = (0usize, 0usize);
    let mut frames = Vec::with_capacity(n);
    for record in table[8..8 + n * 8].as_chunks::<8>().0 {
        let (size, len) = (word(&record[..4]), word(&record[4..]));
        frames.push(Frame { at, len, from, size });
        at = at.checked_add(len as usize)?;
        from = from.checked_add(size as usize)?;
    }
    (from == start).then_some(frames)
}

/// A decoded stream, the frames it was decoded from and their compressed bytes.
pub(crate) struct Reuse<'a> {
    pub(crate) decoded: &'a [u8],
    pub(crate) frames: &'a [Frame],
    pub(crate) compressed: &'a [u8],
}

enum Job<'a> {
    Copy { frame: &'a [u8], len: u32 },
    Compress { pieces: Vec<&'a [u8]>, len: usize },
}

struct Pieces<'a, I> {
    chunks: I,
    current: &'a [u8],
}

impl<'a, I: Iterator<Item = &'a [u8]>> Read for Pieces<'a, I> {
    fn read(&mut self, mut out: &mut [u8]) -> io::Result<usize> {
        let len = out.len();
        while !out.is_empty() {
            if self.current.is_empty() {
                let Some(next) = self.chunks.next() else { break };
                self.current = next;
            }
            let n = self.current.len().min(out.len());
            out[..n].copy_from_slice(&self.current[..n]);
            self.current = &self.current[n..];
            out = &mut out[n..];
        }
        Ok(len - out.len())
    }
}

/// Compress the jobs that need it on the workers, write every frame in order and record its
/// sizes for the seek table.
fn emit(jobs: &[Job<'_>], out: &mut impl Write, table: &mut Vec<(u32, u32)>) -> Result<()> {
    let compressed = jobs
        .par_iter()
        .map(|job| match job {
            Job::Copy { .. } => Ok(Vec::new()),
            Job::Compress { pieces, len } => catch_unwind(AssertUnwindSafe(|| {
                let mut frame = Vec::with_capacity(len / 2 + 64);
                let input = Pieces { chunks: pieces.iter().copied(), current: &[] };
                compress(input, &mut frame, CompressionLevel::Fastest);
                frame
            }))
            .map_err(|_| Error::Invalid("zstd compression failed")),
        })
        .collect::<Result<Vec<_>>>()?;
    for (job, compressed) in jobs.iter().zip(&compressed) {
        let (frame, len) = match job {
            Job::Copy { frame, len } => (*frame, *len),
            Job::Compress { len, .. } => (compressed.as_slice(), *len as u32),
        };
        write_frame(out, table, frame, len)?;
    }
    Ok(())
}

fn write_frame(out: &mut impl Write, table: &mut Vec<(u32, u32)>, frame: &[u8], len: u32) -> Result<()> {
    out.write_all(frame)?;
    let size = u32::try_from(frame.len()).map_err(|_| Error::Invalid("oversized zstd frame"))?;
    table.push((size, len));
    Ok(())
}

/// The skippable frame Blender appends so a reader can seek to any frame.
fn finish(mut out: impl Write, table: &[(u32, u32)]) -> Result<()> {
    let count = u32::try_from(table.len()).ok().filter(|&n| n <= (u32::MAX - 9) / 8);
    let count = count.ok_or(Error::Invalid("too many zstd frames"))?;
    let mut tail = Vec::with_capacity(table.len() * 8 + 17);
    tail.extend_from_slice(&[0x5e, 0x2a, 0x4d, 0x18]);
    tail.extend_from_slice(&(count * 8 + 9).to_le_bytes());
    for (size, len) in table {
        tail.extend_from_slice(&size.to_le_bytes());
        tail.extend_from_slice(&len.to_le_bytes());
    }
    tail.extend_from_slice(&count.to_le_bytes());
    tail.extend_from_slice(&[0, 0xb1, 0xea, 0x92, 0x8f]);
    out.write_all(&tail)?;
    out.flush()?;
    Ok(())
}

/// Cuts spans into frames and writes them as soon as every worker has one.
struct Framer<'a, W> {
    out: W,
    table: Vec<(u32, u32)>,
    jobs: Vec<Job<'a>>,
    pieces: Vec<&'a [u8]>,
    filled: usize,
    workers: usize,
    /// Stream offsets where a frame must end, ascending, and the offset written so far.
    cuts: &'a [usize],
    position: usize,
}

impl<'a, W: Write> Framer<'a, W> {
    fn push(&mut self, mut span: &'a [u8]) -> Result<()> {
        while !span.is_empty() {
            while let [first, rest @ ..] = self.cuts
                && *first <= self.position
            {
                self.cuts = rest;
            }
            let until_cut = self.cuts.first().map_or(usize::MAX, |&cut| cut - self.position);
            let len = span.len().min(FRAME - self.filled).min(until_cut);
            let (head, tail) = span.split_at(len);
            self.pieces.push(head);
            self.filled += len;
            self.position += len;
            span = tail;
            if self.filled == FRAME || len == until_cut {
                self.cut()?;
            }
        }
        Ok(())
    }

    /// End the current frame.
    fn cut(&mut self) -> Result<()> {
        if self.filled != 0 {
            let job = Job::Compress {
                pieces: std::mem::take(&mut self.pieces),
                len: std::mem::take(&mut self.filled),
            };
            self.add(job)?;
        }
        Ok(())
    }

    fn add(&mut self, job: Job<'a>) -> Result<()> {
        // A retained frame has no work for the pool. In particular an
        // unchanged seekable input can be written without waking any workers.
        let job = match job {
            Job::Copy { frame, len } if self.jobs.is_empty() => {
                return write_frame(&mut self.out, &mut self.table, frame, len);
            }
            job => job,
        };
        if self.workers == 0 {
            self.workers = rayon::current_num_threads().max(1);
        }
        self.jobs.push(job);
        if self.jobs.len() >= self.workers {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.jobs.is_empty() {
            return Ok(());
        }
        emit(&self.jobs, &mut self.out, &mut self.table)?;
        self.jobs.clear();
        Ok(())
    }
}

/// Compress discontiguous spans. Spans of `reuse.decoded` that hold whole frames of it carry
/// those frames over as they are; the rest is cut at `cuts` and every [`FRAME`] bytes, so a
/// stream without reuse depends only on its content.
pub(crate) fn write_zstd_chunks<'a>(
    chunks: impl Iterator<Item = &'a [u8]>,
    reuse: Option<Reuse<'a>>,
    cuts: &'a [usize],
    out: impl Write,
) -> Result<()> {
    let mut framer = Framer {
        out, table: Vec::new(), jobs: Vec::new(), pieces: Vec::new(), filled: 0, workers: 0,
        cuts, position: 0,
    };
    for chunk in chunks {
        let mut rest = chunk;
        if let Some(reuse) = &reuse
            && !chunk.is_empty()
            && let Some(at) = (chunk.as_ptr() as usize).checked_sub(reuse.decoded.as_ptr() as usize)
            && at.checked_add(chunk.len()).is_some_and(|end| end <= reuse.decoded.len())
        {
            let end = at + chunk.len();
            let mut cursor = at;
            let first = reuse.frames.partition_point(|frame| frame.at < at);
            for frame in &reuse.frames[first..] {
                if frame.end() > end {
                    break;
                }
                if frame.len == 0 || (frame.len < REUSE_MIN && frame.end() != reuse.decoded.len()) {
                    continue;
                }
                let Some(bytes) = reuse.compressed.get(frame.from..frame.from + frame.size as usize) else {
                    break;
                };
                framer.push(&reuse.decoded[cursor..frame.at])?;
                framer.cut()?;
                framer.add(Job::Copy { frame: bytes, len: frame.len })?;
                framer.position += frame.len as usize;
                cursor = frame.end();
            }
            rest = &reuse.decoded[cursor..end];
        }
        framer.push(rest)?;
    }
    framer.cut()?;
    // An empty input still yields one valid empty frame.
    if framer.jobs.is_empty() && framer.table.is_empty() {
        framer.jobs.push(Job::Compress { pieces: Vec::new(), len: 0 });
    }
    framer.flush()?;
    finish(framer.out, &framer.table)
}

/// Compress `input` as concatenated zstd frames of fixed size, one per worker at a
/// time, written in order, followed by their seek table.
pub(crate) fn write_zstd(mut input: impl Read, mut out: impl Write) -> Result<()> {
    let workers = rayon::current_num_threads().max(1);
    let mut blocks = vec![Vec::new(); workers];
    let mut table = Vec::new();
    loop {
        let mut filled = 0;
        for block in &mut blocks {
            block.clear();
            (&mut input).take(FRAME as u64).read_to_end(block)?;
            if block.is_empty() {
                break;
            }
            filled += 1;
        }
        if filled == 0 && !table.is_empty() {
            break;
        }
        // An empty input still yields one valid empty frame.
        let jobs: Vec<_> = blocks[..filled.max(1)]
            .iter()
            .map(|block| Job::Compress { pieces: vec![block.as_slice()], len: block.len() })
            .collect();
        emit(&jobs, &mut out, &mut table)?;
        if filled < workers {
            break;
        }
    }
    finish(out, &table)
}

fn append(source: impl Read, out: &mut Vec<u8>, limit: usize) -> Result<()> {
    let remaining = limit.saturating_sub(out.len());
    source
        .take((remaining as u64).saturating_add(1))
        .read_to_end(out)?;
    if out.len() > limit {
        return Err(Error::Invalid("decompression limit exceeded"));
    }
    Ok(())
}

pub(crate) fn read(mut source: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut prefix = [0; 4];
    source.read_exact(&mut prefix)?;
    let mut out = Vec::new();
    if prefix == *b"BLEN" {
        append(prefix.as_slice().chain(source), &mut out, limit)?;
        return Ok(out);
    }
    // Third-party decompressors are isolated from callers even on a malformed
    // entropy stream. Never allocate based on an advertised frame content size.
    catch_unwind(AssertUnwindSafe(|| {
        if prefix.starts_with(&[0x1f, 0x8b, 8]) {
            append(
                MultiGzDecoder::new(prefix.as_slice().chain(source)),
                &mut out,
                limit,
            )?;
        } else {
            let mut scratch = DecodeScratch::default();
            loop {
                match u32::from_le_bytes(prefix) {
                    0xfd2f_b528 => {
                        let before = out.len();
                        let remaining = limit - before;
                        let (head, n, window) = frame_prefix(&mut source, remaining)?;
                        let input = head[..n].chain(&mut source);
                        let stream = StreamingDecoder::new_with_decoder(input, scratch.decoder(window))
                            .map_err(|_| Error::Invalid("bad zstd frame"))?;
                        if stream.decoder.content_size() > remaining as u64 {
                            return Err(Error::Invalid("zstd size exceeds limit"));
                        }
                        append(stream, &mut out, limit)?;
                        scratch.verify(head[4], window, out.len() - before)?;
                    }
                    // Blender appends a skippable seek table.
                    0x184d_2a50..=0x184d_2a5f => {
                        let mut size = [0; 4];
                        source.read_exact(&mut size)?;
                        let n = u64::from(u32::from_le_bytes(size));
                        if io::copy(&mut source.by_ref().take(n), &mut io::sink())? != n {
                            return Err(Error::Invalid("truncated zstd seek table"));
                        }
                    }
                    _ => return Err(Error::Invalid("unknown file or compression header")),
                }
                if source.read(&mut prefix[..1])? == 0 {
                    break;
                }
                source.read_exact(&mut prefix[1..])?;
            }
        }
        Ok(out)
    }))
    .map_err(|_| Error::Invalid("invalid compressed stream"))?
}

// The advertised window for a streaming compressor may be much larger
// than its entire output. No valid backreference can extend further than
// the maximum number of bytes left to produce. Bound the history to the
// next representable window above that budget (minimum 1 KiB).
fn window_size(wd: u8) -> u64 {
    (8 + u64::from(wd & 7)) << (7 + (wd >> 3))
}

fn frame_prefix(source: &mut impl Read, remaining: usize) -> Result<([u8; 6], usize, u64)> {
    let mut prefix = [0x28, 0xb5, 0x2f, 0xfd, 0, 0];
    source.read_exact(&mut prefix[4..5])?;
    if prefix[4] & 0x20 != 0 {
        // For a single-segment frame window == decoded size. ruzstd
        // checks this limit before allocating the history.
        return Ok((prefix, 5, remaining as u64));
    }
    source.read_exact(&mut prefix[5..])?;
    if usize::try_from(window_size(prefix[5])).is_err() {
        return Err(Error::Invalid("unsupported zstd window"));
    }
    if let Some(wd) = (0..prefix[5]).find(|&wd| window_size(wd) >= remaining as u64) {
        prefix[5] = wd;
    }
    Ok((prefix, 6, window_size(prefix[5])))
}

#[derive(Default)]
struct DecodeScratch {
    decoder: FrameDecoder,
    buffered: u64,
}

impl DecodeScratch {
    fn decoder(&mut self, window: u64) -> &mut FrameDecoder {
        if window > self.buffered {
            // Reset reserves the declared window. Only reset if a successful older frame
            // already needed at least that much history; otherwise grow on demand.
            self.decoder = FrameDecoder::new();
            self.buffered = 0;
        }
        self.decoder.set_max_window_size(window);
        &mut self.decoder
    }

    fn verify(&mut self, descriptor: u8, window: u64, produced: usize) -> Result<()> {
        verify_frame(&self.decoder, descriptor, produced)?;
        let window = if descriptor & 0x20 != 0 {
            self.decoder.content_size()
        } else {
            window
        };
        self.buffered = self.buffered.max(window.min(produced as u64));
        Ok(())
    }
}

fn verify_frame(decoder: &FrameDecoder, descriptor: u8, produced: usize) -> Result<()> {
    if descriptor & 0xe0 != 0 && decoder.content_size() != produced as u64 {
        return Err(Error::Invalid("zstd content size mismatch"));
    }
    if let Some(expected) = decoder.get_checksum_from_data()
        && decoder.get_calculated_checksum() != Some(expected)
    {
        return Err(Error::Invalid("zstd checksum mismatch"));
    }
    Ok(())
}
/// Blender stores a seek table (zstd contrib/seekable_format) after its
/// independent frames. For large inputs use it to partition one destination
/// buffer among a bounded number of decoders. Other streams take the serial
/// path. Table entries are hints: check every frame consumes exactly its
/// advertised input and output before publishing the buffer.
fn seekable(input: &[u8], limit: usize) -> Option<Result<Vec<u8>>> {
    let word = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().unwrap()) as usize;
    let footer = input.last_chunk::<9>()?;
    if footer[4..] != [0, 0xb1, 0xea, 0x92, 0x8f] {
        return None;
    }
    let n = word(&footer[..4]);
    if n < 4 {
        return None;
    }
    let start = input
        .len()
        .checked_sub(n.checked_mul(8)?.checked_add(17)?)?;
    let (data, table) = input.split_at(start);
    if table[..4] != [0x5e, 0x2a, 0x4d, 0x18] || word(&table[4..8]) != n * 8 + 9 {
        return None;
    }
    let entries = table[8..8 + n * 8].as_chunks::<8>().0;
    let (mut compressed, mut size) = (0usize, 0usize);
    for record in entries {
        let len = word(&record[4..]);
        if !data
            .get(compressed..)?
            .starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
        {
            return None;
        }
        compressed = compressed.checked_add(word(&record[..4]))?;
        size = size.checked_add(len)?;
    }
    if compressed != data.len()
        || size < 4 << 20
        || size > limit
        || size > data.len().saturating_mul(16)
    {
        return None;
    }
    if std::thread::available_parallelism().ok()?.get() < 2 {
        return None;
    }
    // Let the allocator supply zeroed pages; a separate resize faults in
    // the whole output serially before any of the decoder workers can run.
    let mut out = bytemuck::allocation::try_zeroed_vec::<u8>(size).ok()?;
    let mut source = data;
    let mut target = out.as_mut_slice();
    let mut jobs: Vec<_> = entries.iter().map(|record| {
        let (frame, rest) = source.split_at(word(&record[..4]));
        source = rest;
        let (dst, rest) = std::mem::take(&mut target).split_at_mut(word(&record[4..]));
        target = rest;
        (frame, dst)
    }).collect();
    // Keep work stealable while amortizing entropy/history allocations across
    // several frames. The indexed collection keeps errors in file order.
    let batch = jobs.len().div_ceil(rayon::current_num_threads() * 2).max(4);
    let results: Vec<_> = jobs.par_chunks_mut(batch).map(|jobs| {
        catch_unwind(AssertUnwindSafe(|| {
            let mut scratch = DecodeScratch::default();
            jobs.iter_mut().try_for_each(|(frame, dst)| decode_seek_frame(frame, dst, &mut scratch))
        })).unwrap_or(Err(Error::Invalid("invalid compressed stream")))
    }).collect();
    Some(results.into_iter().collect::<Result<()>>().map(|_| out))
}

thread_local! {
    // DCtx's destructor only frees its own native context.
    static SEEK_DECODER: RefCell<Option<zstd_safe::DCtx<'static>>> = const { RefCell::new(None) };
}

fn decode_seek_frame(frame: &[u8], target: &mut [u8], scratch: &mut DecodeScratch) -> Result<()> {
    let descriptor = *frame.get(4).ok_or(Error::Invalid("short seekable frame"))?;
    let window = if descriptor & 0x20 != 0 {
        target.len() as u64
    } else {
        window_size(*frame.get(5).ok_or(Error::Invalid("short seekable frame"))?)
    };
    let size = target.len();
    // One-shot zstd otherwise also accepts concatenation and trailing skippable
    // frames. The seek table must describe exactly one frame per entry.
    if zstd_safe::find_frame_compressed_size(frame) == Ok(frame.len())
        && (descriptor & 0xe0 == 0 || zstd_safe::get_frame_content_size(frame).ok().flatten() == Some(size as u64))
        && SEEK_DECODER.with(|decoder| {
            let mut decoder = decoder.borrow_mut();
            if decoder.is_none() {
                *decoder = zstd_safe::DCtx::try_create();
            }
            decoder.as_mut().is_some_and(|decoder| decoder.decompress(target, frame) == Ok(size))
        })
    {
        return Ok(());
    }

    // Preserve the public format, size and checksum errors from the reader.
    let mut stream = StreamingDecoder::new_with_decoder(frame, scratch.decoder(window))
        .map_err(|_| Error::Invalid("invalid seekable frame"))?;
    stream.read_exact(target)?;
    if stream.read(&mut [0])? != 0 || !stream.get_ref().is_empty() {
        return Err(Error::Invalid("inconsistent zstd seek table"));
    }
    scratch.verify(descriptor, window, target.len())
}

#[cfg(test)]
#[test]
fn seek_frame_keeps_output_and_reports_bad_checksum_or_table() {
    let raw = b"serialized block stream";
    let mut frame = ruzstd::encoding::compress_to_vec(raw.as_slice(), CompressionLevel::Fastest);
    assert_ne!(frame[4] & 4, 0);
    let mut target = [0; b"serialized block stream".len()];
    let mut scratch = DecodeScratch::default();
    decode_seek_frame(&frame, &mut target, &mut scratch).unwrap();
    assert_eq!(&target, raw);

    *frame.last_mut().unwrap() ^= 1;
    assert!(matches!(decode_seek_frame(&frame, &mut target, &mut scratch),
        Err(Error::Invalid("zstd checksum mismatch"))));
    *frame.last_mut().unwrap() ^= 1;
    // The same output length is possible if the trailing bytes are a
    // skippable frame, but the seek table may describe only one frame.
    frame.extend_from_slice(&[0x5e, 0x2a, 0x4d, 0x18, 0, 0, 0, 0]);
    assert!(matches!(decode_seek_frame(&frame, &mut target, &mut scratch),
        Err(Error::Invalid("inconsistent zstd seek table"))));
}
