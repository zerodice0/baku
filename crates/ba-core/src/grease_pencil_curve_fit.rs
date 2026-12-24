use crate::dom::{Result, ShimError};
use std::{
    ffi::{c_int, c_uint, c_void},
    ptr,
};

unsafe extern "C" {
    fn curve_fit_cubic_to_points_refit_fl(
        points: *const f32,
        points_len: c_uint,
        dims: c_uint,
        threshold: f32,
        flags: c_uint,
        corners: *const c_uint,
        corners_len: c_uint,
        corner_angle: f32,
        output: *mut *mut f32,
        length: *mut c_uint,
        indices: *mut *mut c_uint,
        output_corners: *mut *mut c_uint,
        output_corners_len: *mut c_uint,
    ) -> c_int;
    fn free(address: *mut c_void);
}

struct NativeBuffer<T>(*mut T);
impl<T> Drop for NativeBuffer<T> {
    fn drop(&mut self) {
        // SAFETY: the fitter returns independent malloc buffers; free also accepts null.
        unsafe {
            free(self.0.cast());
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FitPoint {
    pub controls: [[f32; 3]; 3],
    pub source: usize,
    pub corner: bool,
}

pub(crate) fn refit(points: &[[f32; 3]], threshold: f32, cyclic: bool) -> Result<Vec<FitPoint>> {
    if points.len() < 2 {
        return Ok(points
            .iter()
            .map(|&p| FitPoint {
                controls: [p; 3],
                source: 0,
                corner: false,
            })
            .collect());
    }
    if points.len() > 65_536 || !points.iter().flatten().all(|v| v.is_finite()) {
        return Err(ShimError::range(
            "Grease Pencil fitted curve budget or non-finite coordinate",
        ));
    }
    let mut output = NativeBuffer(ptr::null_mut());
    let mut indices = NativeBuffer(ptr::null_mut());
    let mut corners = NativeBuffer(ptr::null_mut());
    let mut n = 0;
    let mut c = 0;
    let endpoints = [0, points.len() as c_uint - 1];
    let (endpoint_ptr, endpoint_count) = if cyclic {
        (ptr::null(), 0)
    } else {
        (endpoints.as_ptr(), 2)
    };
    // SAFETY: array elements are three consecutive floats, fitting is synchronous and
    // all output pointers are initialized. Ownership passes to the three guards.
    let status = unsafe {
        curve_fit_cubic_to_points_refit_fl(
            points.as_ptr().cast(),
            points.len() as c_uint,
            3,
            threshold,
            1 | (c_uint::from(cyclic) << 1),
            endpoint_ptr,
            endpoint_count,
            f32::MAX,
            &mut output.0,
            &mut n,
            &mut indices.0,
            &mut corners.0,
            &mut c,
        )
    };
    let n = n as usize;
    if status != 0
        || n == 0
        || n > points.len()
        || output.0.is_null()
        || indices.0.is_null()
        || c as usize > n
    {
        return Err(ShimError::invalid(
            "could not fit a Grease Pencil Bézier curve",
        ));
    }
    // SAFETY: non-null output buffers contain at least the numbers returned by the C API.
    let control = unsafe { std::slice::from_raw_parts(output.0.cast::<[[f32; 3]; 3]>(), n) };
    let index = unsafe { std::slice::from_raw_parts(indices.0, n) };
    let corner = if c == 0 {
        &[][..]
    } else if corners.0.is_null() {
        return Err(ShimError::invalid("missing curve corners"));
    } else {
        unsafe { std::slice::from_raw_parts(corners.0, c as usize) }
    };
    control
        .iter()
        .zip(index)
        .enumerate()
        .map(|(i, (&controls, &source))| {
            if source as usize >= points.len() || !controls.iter().flatten().all(|v| v.is_finite())
            {
                return Err(ShimError::invalid("invalid curve fitting output"));
            }
            Ok(FitPoint {
                controls,
                source: source as usize,
                corner: corner.contains(&(i as u32)),
            })
        })
        .collect()
}
