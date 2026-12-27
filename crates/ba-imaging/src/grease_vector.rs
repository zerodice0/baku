use glam::{DVec2, Vec2};
use std::fmt::Write;

pub struct Contour {
    pub points: Vec<Vec2>,
    pub handles: Option<Vec<[Vec2;2]>>,
    pub closed: bool,
}
pub struct Stroke {
    pub width: f32,
    pub round_cap: bool,
    pub miter_angle: f32,
}
pub struct Shape {
    pub contours: Vec<Contour>,
    pub color: [f32;4],
    pub opacity: f32,
    pub stroke: Option<Stroke>,
    pub outline: bool,
}
pub struct Layer { pub name: String, pub shapes: Vec<Shape> }
pub struct Object { pub name: String, pub layers: Vec<Layer> }
pub struct Page { pub frame: i32, pub size: Vec2, pub objects: Vec<Object> }

fn attr(s: &mut String,value: &str) {
    for c in value.chars() { match c {
        '&' => s.push_str("&amp;"), '<' => s.push_str("&lt;"), '>' => s.push_str("&gt;"),
        '"' => s.push_str("&quot;"), '\u{20}'..=char::MAX => s.push(c), _ => (),
    } }
}
fn color(shape: &Shape) -> [f32;3] {
    std::array::from_fn(|i| crate::blender_linear_to_srgb(shape.color[i]).clamp(0.,1.))
}
fn alpha(shape: &Shape) -> f32 { shape.opacity * shape.color[3] }
fn join(angle: f32) -> (&'static str,Option<f32>) {
    if angle <= 0. { ("round",None) }
    else if angle >= std::f32::consts::PI { ("bevel",None) }
    else { ("miter",Some(1./(angle/2.).sin())) }
}

pub fn svg(pages: &[Page], size: Vec2, duration: Option<f32>, clip: bool) -> String {
    let mut out = String::new();
    let Vec2 { x:w,y:h } = size;
    let _ = writeln!(out,"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- Generator: Blender, SVG Export for Grease Pencil - v2.1 -->\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\">\n<svg version=\"1.1\" x=\"0px\" y=\"0px\" xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.6}px\" height=\"{h:.6}px\" viewBox=\"0 0 {w:.6} {h:.6}\">");
    if duration.is_some() { out.push_str("<g id=\"blender_frames\" display=\"none\">\n"); }
    let mut id = 0;
    for page in pages {
        let f = page.frame;
        if clip {
            let _ = writeln!(out,"<clipPath id=\"clip-path.{f}\"><rect x=\"0\" y=\"0\" width=\"{}\" height=\"{}\" fill=\"none\"/></clipPath>",page.size.x,page.size.y);
        }
        let _ = write!(out,"<g id=\"blender_frame.{f}\"");
        if clip { let _ = write!(out," clip-path=\"url(#clip-path.{f})\""); }
        out.push_str(">\n");
        for object in &page.objects {
            out.push_str("<g id=\"blender_object.");
            attr(&mut out,&object.name);
            let _ = writeln!(out,".{f}.uuid_{id:#x}\">"); id+=1;
            for layer in &object.layers {
                out.push_str("<g id=\"layer."); attr(&mut out,&layer.name);
                let _ = writeln!(out,".uuid_{id:#x}\">"); id+=1;
                for shape in &layer.shapes {
                    let [r,g,b] = color(shape).map(|v| (v*255.).round() as u8);
                    let alpha = alpha(shape);
                    out.push_str("<path d=\"");
                    for contour in &shape.contours {
                        if contour.points.is_empty() {continue;}
                        let p = |p: Vec2| (p.x,page.size.y-p.y);
                        let (x,y) = p(contour.points[0]);
                        let _ = write!(out,"M{x},{y}");
                        let n = contour.points.len();
                        if let Some(handles) = &contour.handles {
                            for j in 0..n-1+usize::from(contour.closed) {
                                let k = (j+1)%n;
                                let ((x,y),(r,s),(t,u)) = (p(handles[j][1]),p(handles[k][0]),p(contour.points[k]));
                                let _ = write!(out," C {x},{y}, {r},{s}, {t},{u}");
                            }
                        } else {
                            for &next in &contour.points[1..] {
                                let (x,y) = p(next); let _ = write!(out,"L{x},{y}");
                            }
                        }
                        if contour.closed { out.push('z'); }
                    }
                    out.push('"');
                    let _=write!(out," fill-rule=\"{}\"",if shape.outline {"nonzero"}else{"evenodd"});
                    if let Some(stroke) = &shape.stroke {
                        let (join, limit) = join(stroke.miter_angle);
                        let _ = write!(out," stroke=\"#{r:02X}{g:02X}{b:02X}\" stroke-opacity=\"{alpha}\" fill=\"none\" stroke-width=\"{}\" stroke-linecap=\"{}\" stroke-linejoin=\"{join}\"",stroke.width,if stroke.round_cap { "round" } else { "square" });
                        if let Some(limit) = limit { let _ = write!(out," stroke-miterlimit=\"{limit}\""); }
                    } else {
                        let _ = write!(out," fill=\"#{r:02X}{g:02X}{b:02X}\" stroke=\"none\" fill-opacity=\"{alpha}\"");
                    }
                    out.push_str("/>\n");
                }
                out.push_str("</g>\n");
            }
            out.push_str("</g>\n");
        }
        out.push_str("</g>\n");
    }
    if let Some(duration) = duration {
        let _ = write!(out,"</g>\n<use id=\"blender_animation\" href=\"#blender_frame.{}\"><animate id=\"frame-by-frame_animation\" attributeName=\"href\" dur=\"{duration:.6}s\" repeatCount=\"indefinite\" values=\"",pages[0].frame);
        for page in pages { let _ = write!(out,"#blender_frame.{};",page.frame); }
        out.push_str("\"/></use>\n");
    }
    out.push_str("</svg>\n");
    out
}

/// libharu 2.4's `HPDF_FToA`: five fraction digits, taken one at a time in single precision and
/// truncated; below one the leading zeros come before them.
fn haru(value: f32) -> String {
    let v = value.abs();
    if v < 1e-20 {
        return "0".into();
    }
    let int = v as i64;
    let mut fraction = v - int as f32;
    let mut out = format!("{}{int}", if value < 0. { "-" } else { "" });
    if fraction != 0. {
        out.push('.');
        while int == 0 && fraction * 10. < 1. {
            fraction *= 10.;
            out.push('0');
        }
        for _ in 0..5 {
            fraction *= 10.;
            let digit = fraction as u8;
            fraction -= f32::from(digit);
            out.push(char::from(b'0' + digit));
        }
        out.truncate(out.trim_end_matches('0').trim_end_matches('.').len());
    }
    out
}

/// Expected strings are what libharu 2.4.6 writes.
#[cfg(test)]
#[test]
fn numbers_are_written_as_libharu_writes_them() {
    for (value, text) in [
        (0.461_399_73, "0.46139"),
        (-0.461_399_73, "-0.46139"),
        (1.999_999, "1.99999"),
        (100.000_006, "100"),
        (12345.678, "12345.67773"),
        (0.000_006, "0.000006"),
        (0.000_001, "0.00000099999"),
        (0., "0"),
    ] {
        assert_eq!(haru(value), text, "{value}");
    }
}

/// The operators `PDFExporter` emits through libharu, in its order.
pub fn pdf(pages: &[Page], scale: DVec2) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut xref = vec![0;2 + pages.len()*2 + 1];
    let mut kids = String::new();
    for (idx,page) in pages.iter().enumerate() {
        let id = 3+2*idx;
        let _ = write!(kids,"{id} 0 R ");
        let mut stream = format!("{} 0 0 {} 0 0 cm\n",haru(scale.x as f32),haru(scale.y as f32));
        // One graphics state per translucent shape, as HPDF_CreateExtGState makes them.
        let mut states = Vec::new();
        for shape in page.objects.iter().flat_map(|o| &o.layers).flat_map(|l| &l.shapes) {
            if let Some(stroke) = &shape.stroke {
                let (join,limit) = join(stroke.miter_angle);
                let _ = writeln!(stream,"{} j",match join { "round"=>1,"bevel"=>2,_=>0 });
                if let Some(n) = limit { let _ = writeln!(stream,"{} M",haru(n)); }
                let _ = writeln!(stream,"{} w",haru(stroke.width.max(1.)));
            }
            stream.push_str("q\n");
            let [r,g,b] = color(shape).map(haru);
            let _ = writeln!(stream,"{r} {g} {b} rg");
            if shape.stroke.is_some() {
                let _ = writeln!(stream,"{r} {g} {b} RG");
            }
            let a = alpha(shape).clamp(0.,1.);
            if a < 1. {
                states.push((a, shape.stroke.is_some()));
                let _ = writeln!(stream,"/E{} gs",states.len());
            }
            for c in &shape.contours {
                for (i,p) in c.points.iter().enumerate() {
                    let _ = writeln!(stream,"{} {} {}",haru(p.x),haru(p.y),if i==0 { "m" } else { "l" });
                }
                if c.closed { stream.push_str("h\n"); }
            }
            stream.push_str(if shape.stroke.is_some() { "S\nQ\n" } else { "f\nQ\n" });
        }
        let mut graphics = String::new();
        for (n,(a,stroke)) in states.iter().enumerate() {
            let a = haru(*a);
            let ca = if *stroke { format!("/CA {a} ") } else { String::new() };
            let _ = write!(graphics,"/E{} << /Type /ExtGState {ca}/ca {a} >> ",n+1);
        }
        // HPDF_Page_SetWidth refuses a side under 3 points and keeps the A4 default.
        let size = page.size.as_dvec2()*scale;
        let w=if size.x<3. {595.276}else{size.x as f32};
        let h=if size.y<3. {841.89}else{size.y as f32};
        let page_obj = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /ExtGState << {graphics}>> >> /Contents {} 0 R >>",haru(w),haru(h),id+1);
        pdf_object(&mut out,&mut xref,id,page_obj.as_bytes());
        let content = format!("<< /Length {} >>\nstream\n{stream}endstream",stream.len());
        pdf_object(&mut out,&mut xref,id+1,content.as_bytes());
    }
    pdf_object(&mut out,&mut xref,1,b"<< /Type /Catalog /Pages 2 0 R >>");
    pdf_object(&mut out,&mut xref,2,format!("<< /Type /Pages /Count {} /Kids [{kids}] >>",pages.len()).as_bytes());
    let start = out.len();
    use std::io::Write as _;
    let _ = write!(out,"xref\n0 {}\n0000000000 65535 f \n",xref.len());
    for offset in &xref[1..] { let _ = writeln!(out,"{offset:010} 00000 n "); }
    let _ = write!(out,"trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",xref.len());
    out
}
fn pdf_object(out: &mut Vec<u8>,xref: &mut [usize],id: usize,data: &[u8]) {
    use std::io::Write as _;
    xref[id]=out.len();
    let _ = writeln!(out,"{id} 0 obj");
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendobj\n");
}
