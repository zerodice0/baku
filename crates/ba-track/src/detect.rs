use crate::GrayImage;
use rayon::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detector { Fast, Moravec, Harris }

#[derive(Clone, Copy, Debug)]
pub struct DetectOptions {
    pub detector: Detector,
    pub margin: usize,
    pub min_distance: usize,
    pub fast_min_trackness: u8,
    pub moravec_max_count: usize,
    pub moravec_pattern: Option<[u8;256]>,
    pub harris_threshold: f64,
}
impl Default for DetectOptions {
    fn default() -> Self { Self { detector: Detector::Harris, margin: 0, min_distance: 120,
        fast_min_trackness: 128, moravec_max_count: 0, moravec_pattern: None, harris_threshold: 1e-5 } }
}

#[derive(Clone, Copy, Debug)]
pub struct Feature { pub x: usize, pub y: usize, pub score: f32, pub size: f32 }

pub fn detect(image: GrayImage<'_>, options: &DetectOptions) -> Vec<Feature> {
    let (w,h) = (image.width, image.height);
    if !image.valid() || options.margin >= w.div_ceil(2).min(h.div_ceil(2)) { return Vec::new(); }
    let mut candidates = match options.detector {
        Detector::Fast => fast(image, options),
        Detector::Moravec => return moravec(image, options),
        Detector::Harris => harris(image, options),
    };
    candidates.sort_unstable_by(|a,b| b.score.total_cmp(&a.score).then(a.y.cmp(&b.y)).then(a.x.cmp(&b.x)));
    let d = options.min_distance;
    if d <= 1 { return candidates; }
    let cols = w.div_ceil(d);
    let rows = h.div_ceil(d);
    let mut bins = vec![usize::MAX; cols * rows];
    let mut links = Vec::new();
    let mut result: Vec<Feature> = Vec::new();
    for a in candidates {
        let (x,y) = (a.x/d, a.y/d);
        let near = (y.saturating_sub(1)..=(y+1).min(rows-1)).any(|yy| {
            (x.saturating_sub(1)..=(x+1).min(cols-1)).any(|xx| {
                let mut index = bins[yy*cols+xx];
                while let Some(b) = result.get(index) {
                    if (a.x.abs_diff(b.x) as f64).hypot(a.y.abs_diff(b.y) as f64) < d as f64 { return true; }
                    index = links[index];
                }
                false
            })
        });
        if !near {
            let bin = &mut bins[y*cols+x];
            links.push(*bin); *bin = result.len(); result.push(a);
        }
    }
    result
}

fn bytes(im: GrayImage<'_>) -> Vec<u8> { im.pixels.iter().map(|x| (x*255.) as u8).collect() }

fn fast(im: GrayImage<'_>, o: &DetectOptions) -> Vec<Feature> {
    let (w,h) = (im.width as isize,im.height as isize);
    let m = o.margin as isize + 3;
    if w <= 2*m || h <= 2*m { return Vec::new(); }
    let pixels = bytes(im);
    let circle = [3,3+w,2+2*w,1+3*w,3*w,3*w-1,2*w-2,w-3,-3,-3-w,-2-2*w,-1-3*w,-3*w,1-3*w,2-2*w,3-w];
    let mut score = vec![0u8; pixels.len()];
    let threshold = i16::from(o.fast_min_trackness);
    for y in m..h-m { for x in m..w-m {
        let p = y*w+x;
        let c = i16::from(pixels[p as usize]);
        let diff = circle.map(|offset| i16::from(pixels[(p+offset) as usize])-c);
        if (0..8).all(|i| diff[i].abs() <= threshold && diff[i+8].abs() <= threshold) { continue; }
        let mut best = threshold;
        for i in 0..16 {
            let sign = diff[i].signum();
            if diff[i].abs() <= best { continue; }
            let mut strength = diff[i].abs();
            for k in 1..9 {
                strength = strength.min(sign * diff[(i+k)&15]);
                if strength <= best { break; }
            }
            best = best.max(strength);
        }
        if best > threshold { score[p as usize] = best as u8 - 1; }
    }}
    let mut out = Vec::new();
    for y in m..h-m { for x in m..w-m {
        let p = y*w+x;
        let s = score[p as usize];
        if s != 0 && [-w-1,-w,-w+1,-1,1,w-1,w,w+1].iter().all(|d| score[(p+d) as usize] < s) {
            out.push(Feature { x:x as usize, y:y as usize, score:f32::from(s), size:9. });
        }
    }}
    out
}

fn moravec(im: GrayImage<'_>, o: &DetectOptions) -> Vec<Feature> {
    let (w,h,m) = (im.width,im.height,o.margin);
    let d = o.min_distance;
    let m = m.max(16).max(d);
    if m >= w.div_ceil(2).min(h.div_ceil(2)) || o.moravec_max_count == 0 { return Vec::new(); }
    let bytes = bytes(im);
    let mut columns = vec![0u32; w];
    let mut score = vec![0u8; w*h];
    let mut histogram = [0usize;256];
    let measure = |x:usize,y:usize| -> u32 {
        let i = y*w+x;
        [i-w-1,i-w,i-w+1,i-1,i+1,i+w-1,i+w,i+w+1].iter()
            .map(|&j| u32::from(bytes[i].abs_diff(bytes[j]))).sum()
    };
    for y in m..m+16 { for (x,v) in columns.iter_mut().enumerate().take(w-1).skip(m) { *v += measure(x,y); } }
    for y in m..h-m {
        let mut sad: u32 = columns[m..m+16].iter().sum();
        'patch: for x in m..w-m {
            let mut s = (sad/256) as i32;
            if x+16 < w-1 { sad = sad + columns[x+16] - columns[x]; }
            if let Some(p) = &o.moravec_pattern {
                s -= (0..16).flat_map(|j| (0..16).map(move |i|(i,j)))
                    .map(|(i,j)| i32::from(bytes[(y+j)*w+x+i].abs_diff(p[j*16+i]))).sum::<i32>();
            }
            let s = (s-16).clamp(0,255) as u8;
            if s == 0 { continue; }
            for yy in y-d..=y {
                let end = if yy == y { x } else { x+d };
                for xx in x-d..end {
                    let prev = &mut score[yy*w+xx];
                    if *prev == 0 { continue; }
                    if *prev >= s { continue 'patch; }
                    histogram[*prev as usize] -= 1;
                    *prev = 0;
                }
            }
            score[y*w+x] = s; histogram[s as usize] += 1;
        }
        if y+16 < h-1 {
            for (x,v) in columns.iter_mut().enumerate().take(w-1).skip(m) { *v = *v + measure(x,y+16) - measure(x,y); }
        }
    }
    let mut cutoff = 255;
    let mut total = 0;
    while cutoff > 0 && total + histogram[cutoff] <= o.moravec_max_count {
        total += histogram[cutoff]; cutoff -= 1;
    }
    score.into_iter().enumerate().filter(|(_,s)| usize::from(*s)>cutoff)
        .map(|(i,s)| Feature { x:i%w+8,y:i/w+8,score:f32::from(s),size:16. }).collect()
}

pub(crate) fn kernels(sigma: f64) -> (Vec<f64>,Vec<f64>) {
    let radius = (2. * sigma * (-2. * (0.004 * sigma * (2.*std::f64::consts::PI).sqrt()).ln()).max(0.).sqrt()).round() as isize / 2;
    let mut g: Vec<_> = (-radius..=radius).map(|x| (-0.5*(x as f64/sigma).powi(2)).exp()).collect();
    let mut d: Vec<_> = g.iter().zip(-radius..=radius).map(|(g,x)| g*x as f64).collect();
    let sum = g.iter().sum::<f64>();
    let norm = d.iter().zip(-radius..=radius).map(|(v,x)| v*x as f64).sum::<f64>();
    for v in &mut g { *v /= sum; }
    if norm == 0. { d = vec![-0.5,0.,0.5]; } else { for v in &mut d { *v /= norm; } }
    (g,d)
}

pub(crate) fn convolve(src: &[f32], w: usize, dst: &mut [f32], kernel: &[f64], stride: usize) {
    let extent = if stride == 1 { w } else { src.len()/w };
    let center = kernel.len()/2;
    let row=|(y,dst):(usize,&mut [f32])|{
        let offset=y*w;
        let scalar=|x:usize|{
            let p=if stride==1{x}else{y};
            let first=center.saturating_sub(p);
            let last=kernel.len().min(extent-p+center);
            (first..last).map(|k|f64::from(src[offset+x+k*stride-center*stride])*kernel[k]).sum::<f64>() as f32
        };
        let (start,end,first,last)=if stride==1{
            let l=center.min(w);
            (l,w.saturating_sub(kernel.len()-center-1).max(l),0,kernel.len())
        }else{(0,w,center.saturating_sub(y),kernel.len().min(extent-y+center))};
        let group=dst.get_mut(start..end).unwrap().as_chunks_mut::<2>().0;
        for (j,out) in group.iter_mut().enumerate(){
            let i=offset+start+j*2+first*stride-center*stride;
            *out=convolve_pair(&src[i..],&kernel[first..last],stride);
        }
        let tail=start+(end-start)/2*2;
        for (x,out) in dst[..start].iter_mut().enumerate(){*out=scalar(x);}
        for (x,out) in dst[tail..].iter_mut().enumerate(){*out=scalar(tail+x);}
    };
    if dst.len()>=256*1024{
        dst.par_chunks_mut(w).with_min_len(8).enumerate().for_each(row);
    }else{
        dst.chunks_exact_mut(w).enumerate().for_each(row);
    }
}

#[cfg(target_arch="x86_64")]
#[inline]
fn convolve_pair(src:&[f32],kernel:&[f64],stride:usize)->[f32;2] {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is baseline on x86-64. Each two-pixel span was selected inside a complete row.
    unsafe {
        let mut sum=_mm_setzero_pd();
        for (k,&weight) in kernel.iter().enumerate(){
            let px=_mm_loadl_epi64(src.as_ptr().add(k*stride).cast());
            let px=_mm_cvtps_pd(_mm_castsi128_ps(px));
            sum=_mm_add_pd(sum,_mm_mul_pd(px,_mm_set1_pd(weight)));
        }
        let mut result=[0.;2];
        _mm_storel_epi64(result.as_mut_ptr().cast(),_mm_castps_si128(_mm_cvtpd_ps(sum)));
        result
    }
}

#[cfg(not(target_arch="x86_64"))]
#[inline]
fn convolve_pair(src:&[f32],kernel:&[f64],stride:usize)->[f32;2] {
    let mut sum=[0.;2];
    for (k,&weight) in kernel.iter().enumerate(){
        let pos=k*stride;
        sum[0]+=f64::from(src[pos])*weight;
        sum[1]+=f64::from(src[pos+1])*weight;
    }
    sum.map(|v|v as f32)
}

fn harris(im: GrayImage<'_>, o: &DetectOptions) -> Vec<Feature> {
    let (w,h,m) = (im.width,im.height,o.margin);
    let (g,d) = kernels(0.9);
    let mut tmp = vec![0.; w*h];
    let mut x = vec![0.; w*h];
    let mut y = vec![0.; w*h];
    let mut z = vec![0.; w*h];
    convolve(im.pixels,w,&mut tmp,&g,w); convolve(&tmp,w,&mut x,&d,1);
    convolve(im.pixels,w,&mut tmp,&g,1); convolve(&tmp,w,&mut y,&d,w);
    for i in 0..x.len() { z[i]=x[i]*y[i]; x[i]*=x[i]; y[i]*=y[i]; }
    for a in [&mut x,&mut y,&mut z] { convolve(a,w,&mut tmp,&g,w); convolve(&tmp,w,a,&g,1); }
    let mut out = Vec::new();
    for iy in m..h-m { for ix in m..w-m {
        let i = iy*w+ix;
        let a = f64::from(x[i]); let b = f64::from(y[i]); let c = f64::from(z[i]);
        let score = a*b-c*c-0.06*(a+b).powi(2);
        if score > o.harris_threshold { out.push(Feature { x:ix,y:iy,score:score as f32,size:5. }); }
    }}
    out
}
