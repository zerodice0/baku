use crate::mesh::{Faces, visible_neighbors};
use glam::Vec4;
use rayon::prelude::*;

#[derive(Clone, Copy)]
pub enum ColorFilter {
    Fill([f32; 3]),
    BrushFill{color:[f32;3],mode:i64},
    Hue,
    Saturation,
    Value,
    Brightness,
    Contrast,
    Channel(usize),
    Smooth,
}

pub(crate) fn hsv([r,g,b]:[f32;3])->[f32;3] {
    let (mut r,mut g,mut b)=(r,g,b);
    let mut k=0.;
    if g<b {std::mem::swap(&mut g,&mut b); k=-1.;}
    if r<g {std::mem::swap(&mut r,&mut g); k=-2./6.-k;}
    let chroma=r-g.min(b);
    [(k+(g-b)/(6.*chroma+1e-20)).abs(),chroma/(r+1e-20),r]
}

pub fn jitter_color(color:[f32;3],value:[f32;3],scale:[f32;3])->[f32;4] {
    let [h,s,v]=hsv(color);
    let h=(h+(value[0]-0.5)*scale[0]).rem_euclid(1.);
    let s=s*(1.+(2.*value[1]-1.)*scale[1]);
    let v=v*(1.+(2.*value[2]-1.)*scale[2]);
    let [r,g,b]=rgb([h,s,v]);
    [r,g,b,1.]
}

pub(crate) fn rgb([h,s,v]:[f32;3])->[f32;3] {
    let h=h*6.;
    let w=[(h-3.).abs()-1.,2.-(h-2.).abs(),2.-(h-4.).abs()];
    w.map(|c|((c.clamp(0.,1.)-1.)*s+1.)*v)
}

/// Brush color operations use premultiplied source RGBA. The RGB-only modes
/// leave the destination alpha unchanged.
pub(crate) fn brush_blend(base:Vec4,src:Vec4,mode:i64)->Vec4 {
    let t=src.w;
    if t==0.{return base;}
    let a=base.truncate();
    let b=src.truncate();
    let inv=1.-t;
    let alpha=base.w;
    let rgb=match mode{
        0=>return base*inv+src,
        1=>a+b*alpha,
        2=>(a-b*alpha).max(glam::Vec3::ZERO),
        3=>a*inv+a*b*alpha,
        4=>a*inv+a.max(b*(alpha/t))*t,
        5=>a*inv+a.min(b*(alpha/t))*t,
        6 if alpha>0.=>{
            let next=(alpha-t).max(0.);
            let next=if next<=0.0005{0.}else{next};
            return (a*(next/alpha)).extend(next);
        }
        7 if alpha<1.=>{
            let next=(alpha+t).min(1.);
            let next=if next>=0.9995{1.}else{next};
            return (a*if alpha>0.{next/alpha}else{1.}).extend(next);
        }
        8..=19=>{
            let blend=|x:f32,y:f32| {
                let hard=|v:f32,w:f32|if w>0.5{1.-(1.-2.*(w-0.5))*(1.-v)}else{2.*w*v};
                let mixed=match mode {
                    8=>hard(y,x),9=>hard(x,y),
                    10=>if y==0.{0.}else{(1.-(1.-x)/y).max(0.)},
                    11=>(x+y-1.).max(0.),
                    12=>if y>=1.{1.}else{(x/(1.-y)).min(1.)},
                    13=>(1.-(1.-x)*(1.-y)).max(0.),
                    14=>((1.-x)*y+1.-(1.-x)*(1.-y))*x,
                    15=>if y>0.5{(2.*(y-0.5)).max(x)}else{(2.*y).min(x)},
                    16=>if y==1.{if x==0.{0.5}else{1.}}else if y==0.{if x==1.{0.5}else{0.}}
                        else if y>0.5{(x/(2.*(1.-y))).min(1.)}else{(1.-(1.-x)/(2.*y)).max(0.)},
                    17=>if y>0.5{(x+2.*(y-0.5)).min(1.)}else{(x+2.*y-1.).max(0.)},
                    18=>(x-y).abs(),
                    _=>0.5-2.*(x-0.5)*(y-0.5),
                };
                let mapped=x*inv+mixed*t;
                if mode<=9{mapped.min(1.)}else{mapped}
            };
            glam::Vec3::new(blend(a.x,b.x),blend(a.y,b.y),blend(a.z,b.z))
        }
        20..=23=>{
            let [h,s,v]=hsv(a.to_array());
            let [h2,s2,v2]=hsv(b.to_array());
            let color=match mode{
                20=>[h2,s,v],
                21=>[h,if s>0.0005{s2}else{s},v],
                22=>[h,s,v2],
                _=>[h2,s2,v],
            };
            a*inv+glam::Vec3::from(rgb(color))*t
        }
        _=>return base,
    };
    rgb.extend(alpha)
}

pub fn filter_colors(
    faces: Faces<'_>, original: &[[f32;4]], hidden: &[i32], mask: &[f32],
    mode: ColorFilter, strengths: &[f32],
) -> Vec<[f32;4]> {
    let neighbors = matches!(mode,ColorFilter::Smooth).then(|| visible_neighbors(&faces,original.len(),&[]));
    let mean = |v:usize,colors:&[[f32;4]]| {
        let ns=neighbors.as_ref().unwrap().get(v);
        if ns.is_empty(){return Vec4::ZERO;}
        ns.iter().map(|&n|Vec4::from(colors[n])).sum::<Vec4>()/(ns.len() as f32)
    };
    let presmooth = if neighbors.is_some() && strengths.iter().any(|&s|s<0.) {
        let mut pre=original.to_vec();
        for _ in 0..2 {
            pre=(0..pre.len()).map(|v|Vec4::from(pre[v]).lerp(mean(v,&pre),0.5).to_array()).collect();
        }
        pre
    }else{Vec::new()};
    let mut current=Vec::new();
    let mut next=Vec::new();
    for &strength in strengths {
        let input=if current.is_empty() {original}else{&current};
        let compute=|v:usize| {
            let f=if hidden[v]!=0 {0.}else{strength*(1.-mask.get(v).copied().unwrap_or(0.))};
            let [r,g,b,a]=original[v];
            let color=[r,g,b];
            let clamp=|v:f32|v.clamp(0.,1.);
            let (c,alpha)=match mode {
                ColorFilter::Fill(fill)=>{
                    let t=clamp(f);
                    (std::array::from_fn(|i|color[i]*(1.-t)+fill[i]*t), a*(1.-t)+t)
                }
                ColorFilter::BrushFill{color,mode}=>{
                    let src=glam::Vec3::from(color).extend(1.)*clamp(f);
                    let out=brush_blend(Vec4::from([r,g,b,a]),src,mode);
                    (out.truncate().to_array(),out.w)
                }
                ColorFilter::Hue=>{
                    let [h,s,v]=hsv(color);
                    (rgb([(h+f.abs()-h)%1.,s,v]),a)
                }
                ColorFilter::Saturation=>{
                    let [h,s,v]=hsv(color);
                    (if s>0.001{rgb([h,clamp(s+f*s),v])}else{color},a)
                }
                ColorFilter::Value=>{
                    let [h,s,v]=hsv(color);
                    (rgb([h,s,clamp(v+f)]),a)
                }
                ColorFilter::Brightness=>(color.map(|c|clamp(c+f.clamp(-1.,1.))),a),
                ColorFilter::Contrast=>{
                    let f=f.clamp(-1.,1.);
                    let gain=if f>0.{(1.-f).max(f32::EPSILON).recip()}else{1.-f};
                    let offset=gain*(-f*0.5);
                    (color.map(|c|clamp(gain*c+offset)),a)
                }
                ColorFilter::Channel(i)=>{
                    let mut c=color;
                    c[i]=clamp(c[i]+f);
                    (c,a)
                }
                ColorFilter::Smooth=>{
                    let f=f.clamp(-1.,1.);
                    let c=Vec4::from(input[v]);
                    let mut average=mean(v,input);
                    let result=if f<0. {
                        average=average.lerp(c,0.5);
                        c+(Vec4::from(presmooth[v])-average)*f
                    }else{c*(1.-f)+average*f};
                    let [r,g,b,alpha]=result.clamp(Vec4::ZERO,Vec4::ONE).to_array();
                    ([r,g,b],if c.w==average.w{average.w}else{alpha})
                }
            };
            [c[0],c[1],c[2],alpha]
        };
        if original.len()>=8192 {
            (0..original.len()).into_par_iter().with_min_len(1024).map(compute).collect_into_vec(&mut next);
        }else{
            next.clear();
            next.extend((0..original.len()).map(compute));
        }
        std::mem::swap(&mut current,&mut next);
    }
    current
}
