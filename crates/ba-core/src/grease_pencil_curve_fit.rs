use crate::dom::{Result, ShimError};
use std::{
    ffi::{c_int, c_uint, c_void},
    ptr,
};

unsafe extern "C" {
    fn curve_fit_cubic_to_points_single_fl(
        points: *const f32,
        points_len: c_uint,
        lengths: *const f32,
        dims: c_uint,
        threshold: f32,
        tangent_l: *const f32,
        tangent_r: *const f32,
        handle_l: *mut f32,
        handle_r: *mut f32,
        error: *mut f32,
        error_index: *mut c_uint,
    ) -> c_int;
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
    fn curve_fit_cubic_to_points_fl(
        points: *const f32, points_len: c_uint, dims: c_uint, threshold: f32, flags: c_uint,
        corners: *const c_uint, corners_len: c_uint, output: *mut *mut f32, length: *mut c_uint,
        indices: *mut *mut c_uint, output_corners: *mut *mut c_uint, output_corners_len: *mut c_uint,
    ) -> c_int;
    fn curve_fit_corners_detect_fl(
        points: *const f32, points_len: c_uint, dims: c_uint, radius_min: f32, radius_max: f32,
        samples_max: c_uint, angle: f32, corners: *mut *mut c_uint, corners_len: *mut c_uint,
    ) -> c_int;
    fn free(address: *mut c_void);
}

pub(crate) fn fit_between(points: &[[f32;3]], tangents: [[f32;3];2]) -> Option<([[f32;3];2],f32)> {
    let mut l=[0.;3];
    let mut r=[0.;3];
    let mut error=f32::MAX;
    let mut index=0;
    // The input and output coordinates each have three contiguous floats.
    let status=unsafe { curve_fit_cubic_to_points_single_fl(
        points.as_ptr().cast(),points.len().try_into().ok()?,ptr::null(),3,0.,
        tangents[0].as_ptr(),tangents[1].as_ptr(),l.as_mut_ptr(),r.as_mut_ptr(),&mut error,&mut index,
    ) };
    (status==0 && error.is_finite() && l.iter().chain(&r).all(|x|x.is_finite())).then_some(([l,r],error))
}

pub(crate) fn fit_screen_stroke(original:&[[f32;2]],points:&[[f32;2]],error:f32)->Result<Vec<[[f32;2];3]>> {
    if points.len()<3 || points.len()>65_536 || original.len()!=points.len() || !original.iter().chain(points).flatten().all(|p|p.is_finite()){
        return Err(ShimError::range("screen stroke fitting budget or coordinates"));
    }
    if points.windows(2).map(|p|(p[1][0]-p[0][0]).hypot(p[1][1]-p[0][1])).sum::<f32>()<1e-8 {
        return Ok(vec![[points[0];3]]);
    }
    let mut corners=NativeBuffer(ptr::null_mut());
    let mut corners_len=0;
    let mut output=NativeBuffer(ptr::null_mut());
    let mut length=0;
    // The C routine borrows initialized 2D samples and gives us owned buffers.
    let status=unsafe {
        let rc=curve_fit_corners_detect_fl(original[1..].as_ptr().cast(),(points.len()-2) as c_uint,2,
            5.,30.,64,0.6,&mut corners.0,&mut corners_len);
        if rc!=0 {corners_len=0;}
        curve_fit_cubic_to_points_fl(points.as_ptr().cast(),points.len() as c_uint,2,error,1,
            if corners_len==0{ptr::null()}else{corners.0},corners_len,
            &mut output.0,&mut length,ptr::null_mut(),ptr::null_mut(),ptr::null_mut())
    };
    if status!=0 || length==0 || output.0.is_null(){return Err(ShimError::value("could not fit screen stroke"));}
    // Output is length triples of 2D samples on success.
    let output=unsafe {std::slice::from_raw_parts(output.0.cast::<[[f32;2];3]>(),length as usize)};
    if output.iter().flatten().flatten().any(|v|!v.is_finite()){return Err(ShimError::value("non-finite screen stroke fit"));}
    Ok(output.to_vec())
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

/// Fit an explicit coordinate stroke with optional pressure as the fourth coordinate.
pub(super) fn fit_stroke<const N: usize>(
    points: &[[f32; N]], threshold: f32, corner_angle: f32, refit: bool, cyclic: bool,
) -> Result<Vec<([[f32; N]; 3], bool)>> {
    if points.is_empty() || points.len() > 65_536 || !points.iter().flatten().all(|v| v.is_finite()) {
        return Err(ShimError::range("curve stroke fitting budget or non-finite coordinate"));
    }
    if points.len() == 1 { return Ok(vec![([points[0]; 3], false)]); }
    let n = points.len() as c_uint;
    let input = points.as_ptr().cast();
    let cyclic = cyclic && n > 2;
    let flags = 1 | (c_uint::from(cyclic) << 1);
    let mut output = NativeBuffer(ptr::null_mut());
    let mut corner_map = NativeBuffer(ptr::null_mut());
    let (mut len, mut mapped_len) = (0, 0);
    let status = if refit {
        // SAFETY: the input has exactly n*N floats; all output buffers are owned by guards.
        unsafe { curve_fit_cubic_to_points_refit_fl(
            input, n, N as c_uint, threshold, flags, ptr::null(), 0, corner_angle,
            &mut output.0, &mut len, ptr::null_mut(), &mut corner_map.0, &mut mapped_len,
        ) }
    } else {
        let mut corners = NativeBuffer(ptr::null_mut());
        let mut count = 0;
        if corner_angle < std::f32::consts::PI {
            // SAFETY: n*N initialized floats and valid output pointers.
            let status = unsafe { curve_fit_corners_detect_fl(
                input, n, N as c_uint, threshold / 8., threshold * 2., 16, corner_angle,
                &mut corners.0, &mut count,
            ) };
            if status != 0 { return Err(ShimError::value("could not detect stroke corners")); }
        }
        // SAFETY: n*N initialized floats, with a corner buffer returned by the same library.
        unsafe { curve_fit_cubic_to_points_fl(
            input, n, N as c_uint, threshold, flags, corners.0, count,
            &mut output.0, &mut len, ptr::null_mut(), &mut corner_map.0, &mut mapped_len,
        ) }
    };
    if status != 0 || len == 0 || output.0.is_null() {
        return Err(ShimError::value("could not fit the curve stroke"));
    }
    // SAFETY: on success the C API returns len triples of N floats and mapped_len indices.
    let points = unsafe { std::slice::from_raw_parts(output.0.cast::<[[f32; N]; 3]>(), len as usize) };
    let corners = if mapped_len == 0 || corner_map.0.is_null() {
        &[][..]
    } else {
        let list = unsafe { std::slice::from_raw_parts(corner_map.0, mapped_len as usize) };
        if !cyclic && list.len() >= 2 { &list[1..list.len()-1] } else { list }
    };
    if !points.iter().flatten().flatten().all(|x| x.is_finite()) {
        return Err(ShimError::value("non-finite fitted stroke"));
    }
    let mut result: Vec<_> = points.iter().map(|&p| (p, false)).collect();
    for &corner in corners {
        if let Some(p) = result.get_mut(corner as usize) { p.1 = true; }
    }
    Ok(result)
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
