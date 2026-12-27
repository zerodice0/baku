use std::ffi::c_void;
use std::sync::LazyLock;

use flate2::{Compress, FlushCompress};

#[cfg(target_arch = "x86_64")]
pub(super) fn predict(bytes: &mut [u8]) {
    use std::arch::x86_64::*;
    let mut end = bytes.len();
    // Go backward so the previous byte in each vector is still unmodified.
    // SSE2 is available on every x86-64 target.
    unsafe {
        let bias = _mm_set1_epi8(-128);
        let base = bytes.as_mut_ptr();
        while end > 16 {
            let start = end - 16;
            let dst = base.add(start).cast();
            let value = _mm_loadu_si128(dst);
            let prev = _mm_loadu_si128(base.add(start - 1).cast());
            _mm_storeu_si128(dst, _mm_xor_si128(_mm_sub_epi8(value, prev), bias));
            end = start;
        }
    }
    for i in (1..end).rev() {
        bytes[i] = bytes[i].wrapping_sub(bytes[i - 1]).wrapping_add(128);
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub(super) fn predict(bytes: &mut [u8]) {
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    let mut end = bytes.len();
    while end > 8 {
        let start = end - 8;
        let prev = u64::from_ne_bytes(bytes[start - 1..end - 1].try_into().unwrap());
        let next = u64::from_ne_bytes(bytes[start..end].try_into().unwrap());
        // Setting the high bit prevents inter-byte borrows. XOR restores the
        // omitted high bits and includes the ZIP predictor's bias of 128.
        let diff = ((next | HIGH_BITS) - (prev & !HIGH_BITS)) ^ ((next ^ prev) & HIGH_BITS);
        bytes[start..end].copy_from_slice(&diff.to_ne_bytes());
        end = start;
    }
    for i in (1..end).rev() {
        bytes[i] = bytes[i].wrapping_sub(bytes[i - 1]).wrapping_add(128);
    }
}

/// Transpose each four-pixel tile into EXR channel order, then separate
/// even and odd bytes into the ZIP stream without staging another raster.
#[cfg(target_arch = "x86_64")]
pub(super) fn pack_rgba32(pixels: &[[f32; 4]], width: usize, output: &mut [u8]) {
    use std::arch::x86_64::*;
    let (even, odd) = output.split_at_mut(output.len() / 2);
    let stride = width * 8;
    for ((row, even), odd) in pixels.chunks_exact(width).zip(even.chunks_exact_mut(stride)).zip(odd.chunks_exact_mut(stride)) {
        let (tiles, remain) = row.as_chunks::<4>();
        // SSE2 is part of the x86-64 baseline. Each load is within its tile;
        // stores write exactly eight bytes to this channel's scanline span.
        unsafe {
            let mask = _mm_set1_epi16(255);
            let zero = _mm_setzero_si128();
            for (tile, [r, g, b, a]) in tiles.iter().enumerate() {
                let mut r = _mm_loadu_ps(r.as_ptr());
                let mut g = _mm_loadu_ps(g.as_ptr());
                let mut b = _mm_loadu_ps(b.as_ptr());
                let mut a = _mm_loadu_ps(a.as_ptr());
                _MM_TRANSPOSE4_PS(&mut r, &mut g, &mut b, &mut a);
                for (plane, channel) in [a, b, g, r].into_iter().enumerate() {
                    let off = plane * width * 2 + tile * 8;
                    let bits = _mm_castps_si128(channel);
                    let e = _mm_packus_epi16(_mm_and_si128(bits, mask), zero);
                    let o = _mm_packus_epi16(_mm_srli_epi16::<8>(bits), zero);
                    _mm_storel_epi64(even.as_mut_ptr().add(off).cast(), e);
                    _mm_storel_epi64(odd.as_mut_ptr().add(off).cast(), o);
                }
            }
        }
        for (x, pixel) in remain.iter().enumerate() {
            for (plane, value) in pixel.iter().rev().enumerate() {
                let [a, b, c, d] = value.to_le_bytes();
                let i = (plane * width + tiles.len() * 4 + x) * 2;
                even[i..i + 2].copy_from_slice(&[a, c]);
                odd[i..i + 2].copy_from_slice(&[b, d]);
            }
        }
    }
    predict(output);
}

struct Api {
    _library: libloading::Library,
    alloc: unsafe extern "C" fn(i32) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
    compress: unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut u8, usize) -> usize,
}

static API: LazyLock<Option<Api>> = LazyLock::new(|| {
    let names: &[&str] = if cfg!(target_os = "macos") {
        &["libdeflate.0.dylib", "libdeflate.dylib"]
    } else if cfg!(windows) {
        &["deflate.dll", "libdeflate.dll"]
    } else {
        &["libdeflate.so.0"]
    };
    let library = names.iter().find_map(|name| unsafe { libloading::Library::new(name).ok() })?;
    // These are the public libdeflate C entry points; the API owns the library
    // for the entire lifetime of the function pointers.
    unsafe {
        Some(Api {
            alloc: *library.get(b"libdeflate_alloc_compressor\0").ok()?,
            free: *library.get(b"libdeflate_free_compressor\0").ok()?,
            compress: *library.get(b"libdeflate_zlib_compress\0").ok()?,
            _library: library,
        })
    }
});

pub(super) enum Encoder {
    Native(Native),
    Rust(Compress),
}

pub(super) struct Native {
    api: &'static Api,
    handle: std::ptr::NonNull<c_void>,
}

impl Drop for Native {
    fn drop(&mut self) { unsafe { (self.api.free)(self.handle.as_ptr()); } }
}

impl Encoder {
    pub(super) fn new() -> Self {
        if let Some(api) = API.as_ref()
            && let Some(handle) = std::ptr::NonNull::new(unsafe { (api.alloc)(1) })
        {
            return Self::Native(Native { api, handle });
        }
        Self::Rust(Compress::new(flate2::Compression::fast(), true))
    }

    pub(super) fn compress(&mut self, src: &[u8], dst: &mut Vec<u8>) -> exr::error::Result<bool> {
        match self {
            Self::Native(encoder) => {
                let buffer = &mut dst.spare_capacity_mut()[..src.len()];
                // The compressor returns zero when the destination is too small;
                // otherwise it initializes exactly the reported output bytes.
                let len = unsafe { (encoder.api.compress)(encoder.handle.as_ptr(), src.as_ptr(), src.len(),
                    buffer.as_mut_ptr().cast(), buffer.len()) };
                unsafe { dst.set_len(len); }
                Ok(len != 0)
            }
            Self::Rust(encoder) => {
                encoder.reset();
                let result = encoder.compress_vec(src, dst, FlushCompress::Finish)
                    .map_err(|e| exr::error::Error::Invalid(e.to_string().into()))?;
                Ok(result == flate2::Status::StreamEnd)
            }
        }
    }
}
