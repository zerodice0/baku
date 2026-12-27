use super::pixels::Data;

pub(super) fn apply<'a>(input: Data<'a>, luma: [f32; 3], threshold: f32, contrast: f32, corners: f32) -> Data<'a> {
    let input = input.realized();
    let Some((size, pixels)) = input.plane() else { return input; };
    match ba_imaging::smaa::resolve([size.w, size.h], pixels, luma, threshold, contrast, corners) {
        Some(pixels) => Data::owned(size, pixels),
        None => input,
    }
}
