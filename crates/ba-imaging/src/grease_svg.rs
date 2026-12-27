use std::ffi::c_char;
use std::ptr::NonNull;

#[repr(C)]
struct Stop { color: u32, _offset: f32 }
#[repr(C)]
struct Gradient { _xform: [f32; 6], _spread: c_char, _fx: f32, _fy: f32, count: i32, stops: [Stop; 1] }
#[repr(C)]
union PaintData { color: u32, gradient: *const Gradient }
#[repr(C)]
struct Paint { kind: i8, data: PaintData }
#[repr(C)]
struct Path { points: *const [f32; 2], count: i32, closed: c_char, bounds: [f32; 4], next: *const Path }
#[repr(C)]
struct Shape {
    _id: [c_char; 64], parent: [u8; 64], fill: Paint, stroke: Paint, _opacity: f32, stroke_width: f32,
    _dash_offset: f32, _dashes: [f32; 8], _dash_count: c_char, _join: c_char, _cap: c_char,
    _miter: f32, _rule: c_char, _flags: u8, _bounds: [f32; 4], _fill_gradient: [c_char; 64],
    _stroke_gradient: [c_char; 64], _xform: [f32; 6], paths: *const Path, next: *const Shape,
}
#[repr(C)]
struct Image { _width: f32, _height: f32, shapes: *const Shape }
unsafe extern "C" {
    fn nsvgParse(data: *mut c_char, units: *const c_char, dpi: f32) -> *mut Image;
    fn nsvgDelete(image: *mut Image);
}
struct OwnedImage(NonNull<Image>);
impl Drop for OwnedImage { fn drop(&mut self) { unsafe { nsvgDelete(self.0.as_ptr()); } } }

pub struct SvgContour {
    pub points: Vec<[[f32; 2]; 3]>,
    pub closed: bool,
    pub bounds: [f32; 4],
}
pub struct SvgShape {
    pub group: String,
    pub contours: Vec<SvgContour>,
    pub fill: Option<[f32; 4]>,
    pub stroke: Option<[f32; 4]>,
    pub stroke_width: f32,
}
pub struct ParsedSvg {
    pub shapes: Vec<SvgShape>,
    pub has_fill_gradient: bool,
}

pub fn linear_to_srgb(x: f32) -> f32 {
    if x < 0.0031308 { x.max(0.) * 12.92 } else { 1.055 * x.powf(1. / 2.4) - 0.055 }
}
fn unpack(color: u32) -> [f32; 4] {
    let [r, g, b, a] = color.to_le_bytes().map(|n| f32::from(n) / 255.);
    let linear = |n: f32| if n < 0.04045 { n / 12.92 } else { ((n + 0.055) / 1.055).powf(2.4) };
    [linear(r),linear(g),linear(b),a]
}
fn color(p: &Paint) -> Option<[f32; 4]> {
    match p.kind {
        -1 => Some([1.,0.,1.,1.]),
        0 => None,
        1 => Some(unpack(unsafe { p.data.color })),
        2 | 3 => {
            let g = unsafe { p.data.gradient.as_ref()? };
            let count = usize::try_from(g.count).ok()?;
            if count == 0 { return Some([0.;4]); }
            let stops = unsafe { std::slice::from_raw_parts(g.stops.as_ptr(),count) };
            let mut rgba = [0.;4];
            for s in stops {
                for (x,y) in rgba.iter_mut().zip(unpack(s.color)) { *x += y; }
            }
            Some(rgba.map(|x| x/count as f32))
        }
        _ => None,
    }
}
fn near(a: [f32; 2], b: [f32; 2]) -> bool {
    a.into_iter().zip(b).all(|(a,b)| (a-b).abs() <= 1e-6 * a.abs().max(b.abs()))
}

pub fn parse_svg(mut input: Vec<u8>) -> anyhow::Result<ParsedSvg> {
    input.push(0);
    let image = OwnedImage(NonNull::new(unsafe { nsvgParse(input.as_mut_ptr().cast(),c"mm".as_ptr(),96.) })
        .ok_or_else(|| anyhow::anyhow!("could not parse SVG"))?);
    let mut shapes = Vec::new();
    let mut has_fill_gradient = false;
    let mut shape = unsafe { image.0.as_ref().shapes };
    while let Some(s) = unsafe { shape.as_ref() } {
        shape = s.next;
        let mut contours = Vec::new();
        let mut path = s.paths;
        while let Some(p) = unsafe { path.as_ref() } {
            path = p.next;
            if p.count < 4 || p.count % 3 != 1 || p.points.is_null() { continue; }
            let raw = unsafe { std::slice::from_raw_parts(p.points,p.count as usize) };
            anyhow::ensure!(raw.iter().flatten().all(|n| n.is_finite()),"non-finite SVG coordinates");
            let mut count = (p.count as usize + 2)/3;
            while count > 1 && near(raw[0],raw[(count-1)*3]) { count -= 1; }
            let closed = p.closed != 0 || count * 3 - 2 != p.count as usize;
            let mut points = Vec::with_capacity(count);
            for i in 0..count {
                let center = raw[i*3];
                let l = if i > 0 { raw[i*3-1] } else if closed { raw.get(count*3-1).copied().unwrap_or(center) } else { center };
                let r = if i+1 < count || closed { raw.get(i*3+1).copied().unwrap_or(center) } else { center };
                points.push([center,l,r]);
            }
            contours.push(SvgContour { points, closed, bounds: p.bounds });
        }
        let parent = &s.parent[..s.parent.iter().position(|&c| c == 0).unwrap_or(s.parent.len())];
        has_fill_gradient |= matches!(s.fill.kind,2|3);
        shapes.push(SvgShape { group: String::from_utf8_lossy(parent).into_owned(), contours, fill: color(&s.fill), stroke: color(&s.stroke), stroke_width: s.stroke_width });
    }
    Ok(ParsedSvg { shapes,has_fill_gradient })
}
