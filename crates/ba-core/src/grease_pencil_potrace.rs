//! System Potrace ABI (potracelib.h, Peter Selinger, GPL-2.0-or-later).
use crate::dom::{Result, ShimError};
use ba_blend::grease_pencil as gp;
use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::ptr::NonNull;

#[repr(C)]
struct Param {
    turdsize: c_int,
    turnpolicy: c_int,
    alphamax: f64,
    opticurve: c_int,
    opttolerance: f64,
}
#[repr(C)]
struct Bitmap {
    w: c_int,
    h: c_int,
    stride: c_int,
    words: *mut c_ulong,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
struct Curve {
    count: c_int,
    tags: *const c_int,
    points: *const [Point; 3],
}
#[repr(C)]
struct Path {
    area: c_int,
    sign: c_int,
    curve: Curve,
    next: *const Path,
}
#[repr(C)]
struct State {
    status: c_int,
    first: *const Path,
}

type ParamDefault = unsafe extern "C" fn() -> *mut Param;
type ParamFree = unsafe extern "C" fn(*mut Param);
type Trace = unsafe extern "C" fn(*const Param, *const Bitmap) -> *mut State;
type StateFree = unsafe extern "C" fn(*mut State);

#[cfg(unix)]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(library: *mut c_void) -> c_int;
}

struct Library(NonNull<c_void>);
impl Drop for Library {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: the handle belongs to this instance, which outlives its symbols.
        unsafe {
            dlclose(self.0.as_ptr());
        }
    }
}

pub(super) struct Potrace {
    _library: Library,
    param_default: ParamDefault,
    param_free: ParamFree,
    trace: Trace,
    state_free: StateFree,
}

#[derive(Default)]
pub(super) struct Paths {
    pub offsets: Vec<usize>,
    pub position: Vec<[f32; 3]>,
    pub left: Vec<[f32; 3]>,
    pub right: Vec<[f32; 3]>,
    pub left_type: Vec<u8>,
    pub right_type: Vec<u8>,
}

impl Potrace {
    pub fn load() -> Option<Self> {
        #[cfg(unix)]
        {
            #[cfg(target_os = "macos")]
            let name = c"libpotrace.0.dylib";
            #[cfg(not(target_os = "macos"))]
            let name = c"libpotrace.so.0";
            // SAFETY: fixed platform soname and RTLD_NOW; never load a path from the document.
            let library = Library(NonNull::new(unsafe { dlopen(name.as_ptr(), 2) })?);
            macro_rules! symbol {
                ($name:expr, $ty:ty) => {{
                    let p = NonNull::new(unsafe { dlsym(library.0.as_ptr(), $name.as_ptr()) })?;
                    // SAFETY: the names and function types match the versioned Potrace C ABI.
                    unsafe { std::mem::transmute::<*mut c_void, $ty>(p.as_ptr()) }
                }};
            }
            Some(Self {
                param_default: symbol!(c"potrace_param_default", ParamDefault),
                param_free: symbol!(c"potrace_param_free", ParamFree),
                trace: symbol!(c"potrace_trace", Trace),
                state_free: symbol!(c"potrace_state_free", StateFree),
                _library: library,
            })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    pub fn paths(
        &self,
        dimensions: [u32; 2],
        pixels: &[f32],
        threshold: f32,
        policy: c_int,
        transform: impl Fn(f32, f32) -> [f32; 3],
        remaining: usize,
    ) -> Result<Paths> {
        let [width, height] = dimensions.map(|v| v as usize);
        let bits = c_ulong::BITS as usize;
        let stride = width.div_ceil(bits);
        let mut words = vec![0 as c_ulong; stride * height];
        let mut boundaries = 0usize;
        for y in 0..height {
            let mut left = false;
            for x in 0..width {
                let p = (y * width + x) * 4;
                let [r, g, b, a] = *pixels[p..p + 4].first_chunk::<4>().unwrap();
                let ink = (r + g + b) * (a / 3.) <= threshold;
                let col = x / bits;
                let mask = (1 as c_ulong) << (bits - 1 - x % bits);
                let above = y > 0 && words[(y - 1) * stride + col] & mask != 0;
                boundaries += usize::from(left != ink) + usize::from(above != ink);
                if ink {
                    words[y * stride + col] |= mask;
                }
                left = ink;
            }
            boundaries += usize::from(left);
            if boundaries > gp::MAX_POINTS {
                return Err(ShimError::range("Grease Pencil trace boundary budget"));
            }
        }
        let bitmap = Bitmap {
            w: dimensions[0] as c_int,
            h: dimensions[1] as c_int,
            stride: stride as c_int,
            words: words.as_mut_ptr(),
        };
        // SAFETY: the bitmap matches the C layout and alive for the entire call; the
        // parameter allocation comes from Potrace and is freed by that library.
        let state = unsafe {
            let mut param = NonNull::new((self.param_default)())
                .ok_or_else(|| ShimError::invalid("cannot allocate Potrace parameters"))?;
            param.as_mut().turdsize = 0;
            param.as_mut().turnpolicy = policy;
            param.as_mut().opttolerance = f64::from(0.2_f32);
            let state = (self.trace)(param.as_ptr(), &bitmap);
            (self.param_free)(param.as_ptr());
            NonNull::new(state)
                .ok_or_else(|| ShimError::invalid("Potrace could not trace the image"))?
        };
        struct ResultGuard(NonNull<State>, StateFree);
        impl Drop for ResultGuard {
            fn drop(&mut self) {
                // SAFETY: this guard owns the allocation returned by potrace_trace.
                unsafe {
                    (self.1)(self.0.as_ptr());
                }
            }
        }
        let guard = ResultGuard(state, self.state_free);
        // SAFETY: the guard keeps the result and all linked paths and arrays alive.
        let state = unsafe { guard.0.as_ref() };
        if state.status != 0 {
            return Err(ShimError::invalid("Potrace returned an incomplete trace"));
        }
        let mut path = state.first;
        let mut output = Paths {
            offsets: vec![0],
            ..Default::default()
        };
        while let Some(ptr) = NonNull::new(path.cast_mut()) {
            // SAFETY: the ABI returns the curve descriptor, its count, and owned arrays.
            let row = unsafe { ptr.as_ref() };
            path = row.next;
            if row.curve.count == 0 {
                continue;
            }
            let n = usize::try_from(row.curve.count)
                .map_err(|_| ShimError::range("Potrace curve count"))?;
            if n > remaining || output.offsets.len() > gp::MAX_RECORDS {
                return Err(ShimError::range("Grease Pencil trace curve budget"));
            }
            let tags = unsafe { std::slice::from_raw_parts(row.curve.tags, n) };
            let points = unsafe { std::slice::from_raw_parts(row.curve.points, n) };
            let count = n + tags.iter().filter(|&&tag| tag == 2).count();
            let start = output.position.len();
            let end = start + count;
            if end > remaining {
                return Err(ShimError::range("Grease Pencil trace point budget"));
            }
            output.position.resize(end, [0.; 3]);
            output.left.resize(end, [0.; 3]);
            output.right.resize(end, [0.; 3]);
            output.left_type.resize(end, 0);
            output.right_type.resize(end, 0);
            let project = |p: Point| transform(p.x.trunc() as f32, p.y.trunc() as f32);
            let mut at = end - 1;
            let next = |i| if i == end - 1 { start } else { i + 1 };
            for (&tag, &[a, b, c]) in tags.iter().zip(points) {
                match tag {
                    1 => {
                        output.right[at] = project(a);
                        at = next(at);
                        output.left[at] = project(b);
                        output.position[at] = project(c);
                    }
                    2 => {
                        output.right_type[at] = 2;
                        at = next(at);
                        output.position[at] = project(b);
                        output.left_type[at] = 2;
                        output.right_type[at] = 2;
                        at = next(at);
                        output.position[at] = project(c);
                        output.left_type[at] = 2;
                    }
                    _ => return Err(ShimError::invalid("unknown Potrace segment tag")),
                }
            }
            for i in start..end {
                let p = glam::Vec3::from_array(output.position[i]);
                if output.left_type[i] == 2 {
                    let other = if i == start { end - 1 } else { i - 1 };
                    output.left[i] = p
                        .lerp(glam::Vec3::from_array(output.position[other]), 1. / 3.)
                        .to_array();
                }
                if output.right_type[i] == 2 {
                    output.right[i] = p
                        .lerp(glam::Vec3::from_array(output.position[next(i)]), 1. / 3.)
                        .to_array();
                }
            }
            output.offsets.push(end);
        }
        Ok(output)
    }
}
