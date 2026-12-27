use crate::{detect::kernels, numeric::solve_linear};
use glam::DVec2 as V;
use std::sync::OnceLock;

#[derive(Clone,Copy,Debug)]
pub struct GrayImage<'a> { pub width: usize, pub height: usize, pub pixels: &'a [f32] }
impl GrayImage<'_> {
    pub(crate) fn valid(self) -> bool {
        self.width>0 && self.height>0 && self.width.checked_mul(self.height)==Some(self.pixels.len())
    }
    fn sample(self, p: V) -> Option<(f64,V)> {
        if !(p.x >= 0. && p.y >= 0. && p.x < (self.width-1) as f64 && p.y < (self.height-1) as f64) { return None; }
        let x = p.x as usize; let y = p.y as usize;
        let i = y*self.width+x;
        let a = f64::from(self.pixels[i]); let b = f64::from(self.pixels[i+1]);
        let c = f64::from(self.pixels[i+self.width]); let d = f64::from(self.pixels[i+self.width+1]);
        let u = p.x-x as f64; let v = p.y-y as f64;
        let top = a+(b-a)*u; let bottom = c+(d-c)*u;
        Some((top+(bottom-top)*v, V::new((b-a)*(1.-v)+(d-c)*v,bottom-top)))
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum MotionModel { Translation, TranslationRotation, TranslationScale, Similarity, Affine, Homography }
impl MotionModel {
    fn dim(self) -> usize { match self { Self::Translation=>2, Self::TranslationRotation|Self::TranslationScale=>3,
        Self::Similarity=>4, Self::Affine=>6, Self::Homography=>8 } }
}

#[derive(Clone,Copy,Debug)]
pub struct Region { pub center: [f64;2], pub corners: [[f64;2];4] }

#[derive(Clone,Copy,Debug)]
pub struct TrackerOptions<'a> {
    pub model: MotionModel,
    pub min_correlation: f64,
    pub max_iterations: usize,
    pub esm: bool,
    pub brute: bool,
    pub normalize: bool,
    pub sigma: f64,
    pub tolerance: f64,
    pub regularization: f64,
    pub mask: Option<GrayImage<'a>>,
    pub search: Option<[[f64;2];2]>,
    pub source_search: Option<[[f64;2];2]>,
}
impl Default for TrackerOptions<'_> {
    fn default() -> Self { Self { model:MotionModel::Translation,min_correlation:0.75,max_iterations:50,
        esm:true,brute:true,normalize:false,sigma:0.9,tolerance:1e-5,regularization:0.,mask:None,search:None,source_search:None} }
}

const TILE: usize = 24;

struct Level {
    tiles: Vec<OnceLock<Box<[f32]>>>,
    size: [usize; 2],
    columns: usize,
}
impl Level {
    fn new(size: [usize; 2]) -> Option<Self> {
        let columns = size[0].div_ceil(TILE);
        let count = columns.checked_mul(size[1].div_ceil(TILE))?;
        Some(Self { tiles: (0..count).map(|_| OnceLock::new()).collect(), size, columns })
    }
}

/// Lazily smooth tiles, sharing the same frame and channel weights across all tracks.
pub struct TrackPyramid<'a> {
    pixels: Box<dyn Fn(usize, usize) -> f32 + Send + Sync + 'a>,
    kernel: Vec<f64>,
    derivative: Vec<f64>,
    gradients: OnceLock<Vec<OnceLock<Box<[[f32;2]]>>>>,
    levels: Vec<Level>,
}
impl<'a> TrackPyramid<'a> {
    pub fn new(image: GrayImage<'a>, sigma: f64) -> Option<Self> {
        if !image.valid() { return None; }
        Self::from_pixels([image.width, image.height], sigma, move |x, y| image.pixels[y * image.width + x])
    }

    pub fn from_pixels(
        mut size: [usize; 2], sigma: f64,
        pixels: impl Fn(usize, usize) -> f32 + Send + Sync + 'a,
    ) -> Option<Self> {
        if size.into_iter().min()? < 2 { return None; }
        let mut levels = Vec::new();
        loop {
            levels.push(Level::new(size)?);
            if size.into_iter().min()? < 12 { break; }
            size = size.map(|n| n / 2);
        }
        let (kernel,derivative)=kernels(sigma.max(0.1));
        Some(Self { pixels: Box::new(pixels), kernel, derivative, gradients:OnceLock::new(), levels })
    }

    #[inline]
    fn tile_at(&self, level: usize, col: usize, row: usize) -> (&[f32],usize) {
        let l = &self.levels[level];
        let w = TILE.min(l.size[0] - col * TILE);
        let tile = l.tiles[row * l.columns + col].get_or_init(||self.tile(level,col*TILE,row*TILE,w));
        (tile,w)
    }

    #[inline]
    fn pixel(&self, level: usize, x: usize, y: usize) -> f32 {
        let (tile,w)=self.tile_at(level,x/TILE,y/TILE);
        tile[(y % TILE) * w + x % TILE]
    }

    fn tile(&self, level: usize, x: usize, y: usize, w: usize) -> Box<[f32]> {
        let [width, height] = self.levels[level].size;
        let h = TILE.min(height - y);
        let mut out = Vec::with_capacity(w * h);
        if level > 0 {
            for r in y..y+h {
                for c in x..x+w {
                    let (c, r) = (2 * c, 2 * r);
                    let p = |dx, dy| self.pixel(level - 1, c + dx, r + dy);
                    out.push((p(0, 0) + p(1, 0) + p(0, 1) + p(1, 1)) * 0.25);
                }
            }
        } else {
            // Convolve only the tile and its halo. Convert the source channels
            // once into a contiguous patch instead of once per filter tap.
            let radius = self.kernel.len() / 2;
            let left = x.saturating_sub(radius);
            let top = y.saturating_sub(radius);
            let right = (x + w + radius).min(width);
            let bottom = (y + h + radius).min(height);
            let stride = right - left;
            let mut raw = Vec::with_capacity(stride * (bottom - top));
            for r in top..bottom {
                raw.extend((left..right).map(|c| (self.pixels)(c, r)));
            }
            let mut horizontal = Vec::with_capacity(w * (bottom - top));
            for line in raw.chunks_exact(stride) {
                for c in x..x+w {
                    let start = radius.saturating_sub(c);
                    let end = self.kernel.len().min(width - c + radius);
                    let at = c + start - radius - left;
                    horizontal.push(line[at..][..end-start].iter().zip(&self.kernel[start..end])
                        .map(|(&p, &k)| f64::from(p) * k).sum::<f64>() as f32);
                }
            }
            for r in y..y+h {
                let start = radius.saturating_sub(r);
                let end = self.kernel.len().min(height - r + radius);
                let at = (r + start - radius - top) * w;
                for c in 0..w {
                    out.push(horizontal[at+c..].iter().step_by(w).zip(&self.kernel[start..end])
                        .map(|(&p, &k)| f64::from(p) * k).sum::<f64>() as f32);
                }
            }
        }
        out.into_boxed_slice()
    }

    #[inline]
    fn gradient_tile(&self,x:usize,y:usize)->(&[[f32;2]],usize){
        let level=&self.levels[0];
        let [width,height]=level.size;
        let cols=self.gradients.get_or_init(||(0..level.tiles.len()).map(|_|OnceLock::new()).collect());
        let (c,r)=(x/TILE,y/TILE);
        let (left,top)=(c*TILE,r*TILE);
        let (w,h)=(TILE.min(width-left),TILE.min(height-top));
        let data=cols[r*level.columns+c].get_or_init(||{
            let kr=self.kernel.len()/2;
            let dr=self.derivative.len()/2;
            let radius=kr.max(dr);
            let start=top.saturating_sub(radius);
            let end=(top+h+radius).min(height);
            let xmin=left.saturating_sub(radius);
            let xmax=(left+w+radius).min(width);
            let mut raw=vec![0.;xmax-xmin];
            let mut rows=Vec::with_capacity(w*(end-start));
            for y in start..end{
                for (x,p) in (xmin..xmax).zip(&mut raw){*p=(self.pixels)(x,y);}
                for x in left..left+w{
                    let sum=|k:&[f64],r:usize|{
                        let lo=r.saturating_sub(x);
                        let hi=k.len().min(width-x+r);
                        let src=x+lo-r-xmin;
                        raw[src..][..hi-lo].iter().zip(&k[lo..hi]).map(|(&p,&k)|f64::from(p)*k).sum::<f64>() as f32
                    };
                    rows.push([sum(&self.derivative,dr),sum(&self.kernel,kr)]);
                }
            }
            let mut out=Vec::with_capacity(w*h);
            for y in top..top+h{for x in 0..w{
                let sum=|k:&[f64],r:usize,axis:usize|{
                    let lo=r.saturating_sub(y);
                    let hi=k.len().min(height-y+r);
                    let offset=(y+lo-r-start)*w+x;
                    rows[offset..].iter().step_by(w).zip(&k[lo..hi]).map(|(p,&k)|f64::from(p[axis])*k).sum::<f64>() as f32
                };
                out.push([sum(&self.kernel,kr,0),sum(&self.derivative,dr,1)]);
            }}
            out.into_boxed_slice()
        });
        (data,w)
    }

    #[inline]
    fn gradient_pixel(&self,x:usize,y:usize)->[f32;2]{
        let (tile,w)=self.gradient_tile(x,y);
        tile[(y%TILE)*w+x%TILE]
    }

    fn view(&self, level: usize) -> LevelView<'_, 'a> { LevelView { pyramid: self, level, crop:None } }
}

struct Crop<'p> {
    low: V,
    high: V,
    source: &'p TrackPyramid<'p>,
    window: OnceLock<Option<TrackPyramid<'p>>>,
}
impl<'p> Crop<'p> {
    fn new([low,high]:[[f64;2];2],source:&'p TrackPyramid<'p>)->Self {
        Self{low:V::from_array(low).ceil(),high:V::from_array(high).ceil(),source,window:OnceLock::new()}
    }

    fn blurred(&self)->Option<LevelView<'_,'p>> {
        let source=self.source;
        let [x,y]=self.low.to_array().map(|v|v as i64);
        let size=(self.high-self.low).to_array().map(|v|v as usize);
        self.window.get_or_init(||{
            let [w,h]=source.levels[0].size;
            let pixels=Box::new(move |u:usize,v:usize|{
                let (u,v)=((x+u as i64) as usize,(y+v as i64) as usize);
                if u<w&&v<h{(source.pixels)(u,v)}else{0.}
            });
            Some(TrackPyramid{pixels,kernel:source.kernel.clone(),derivative:source.derivative.clone(),
                levels:vec![Level::new(size)?],gradients:OnceLock::new()})
        }).as_ref().map(|p|p.view(0))
    }
}

#[derive(Clone, Copy)]
struct LevelView<'p, 'a> { pyramid: &'p TrackPyramid<'a>, level: usize, crop:Option<&'p Crop<'a>> }
impl<'p,'a:'p> LevelView<'p,'a> {
    fn size(self) -> [usize; 2] { self.pyramid.levels[self.level].size }

    #[inline]
    fn address(self,p:V)->Option<(Self,V)> {
        let plain=LevelView{pyramid:self.pyramid,level:self.level,crop:None};
        let Some(crop)=self.crop else{return Some((plain,p));};
        if !p.is_finite(){return None;}
        let radius=(self.pyramid.kernel.len().max(self.pyramid.derivative.len())/2+1) as f64;
        let extent=V::from_array(self.size().map(|v|v as f64));
        let local=V::from_array((p-crop.low).to_array().map(|v|f64::from(v as f32)));
        // Reuse the shared tile when the Gaussian and bilinear taps stay inside the crop.
        if p.cmpge(crop.low.max(V::ZERO)+radius).all()&&p.cmplt(crop.high.min(extent)-radius).all(){
            Some((plain,crop.low+local))
        }else{
            let local=V::from_array(local.to_array().map(|x|if x<=-1.{0.}else{x}));
            Some((crop.blurred()?,local.min(crop.high-crop.low-V::ONE)))
        }
    }

    #[inline]
    fn gaussian_gradient(self,p:V)->V{
        let (x,y)=(p.x as usize,p.y as usize);
        let (u,v)=(p.x-x as f64,p.y-y as f64);
        let [width,height]=self.size();
        let [a,b,c,d]=if x+1<width&&y+1<height&&x%TILE!=TILE-1&&y%TILE!=TILE-1{
            let (tile,w)=self.pyramid.gradient_tile(x,y);
            let i=(y%TILE)*w+x%TILE;
            [tile[i],tile[i+1],tile[i+w],tile[i+w+1]]
        }else{
            let pixel=|dx:usize,dy:usize|self.pyramid.gradient_pixel((x+dx).min(width-1),(y+dy).min(height-1));
            [pixel(0,0),pixel(1,0),pixel(0,1),pixel(1,1)]
        }.map(|p|V::from_array(p.map(f64::from)));
        a.lerp(b,u).lerp(c.lerp(d,u),v)
    }

    #[inline]
    fn sample(self,p:V)->Option<(f64,V)> {
        self.sample_gradient(p,false)
    }

    fn raw_integer_value(self,x:i64,y:i64)->f32{
        let (x,y)=(x as usize,y as usize);
        let [w,h]=self.size();
        if x<w&&y<h{(self.pyramid.pixels)(x,y)}else{0.}
    }

    #[inline]
    fn sample_gradient(self,p:V,gaussian:bool)->Option<(f64,V)> {
        let (view,p)=self.address(p)?;
        view.filtered(p,gaussian,self.crop.is_some())
    }

    #[inline]
    fn filtered(self,p:V,gaussian:bool,exact_edge:bool)->Option<(f64,V)> {
        let [w,h]=self.size();
        let hi=V::new((w-1) as f64,(h-1) as f64);
        let valid=if exact_edge{p.cmpgt(-V::ONE).all()&&p.cmple(hi).all()}
            else{p.cmpge(V::ZERO).all()&&p.cmplt(hi).all()};
        if !valid{return None;}
        let (x,y)=(p.x as usize,p.y as usize);
        let (a,b,c,d)=if x+1<w&&y+1<h&&x%TILE!=TILE-1&&y%TILE!=TILE-1{
            let (tile,stride)=self.pyramid.tile_at(self.level,x/TILE,y/TILE);
            let i=(y%TILE)*stride+x%TILE;
            (tile[i],tile[i+1],tile[i+stride],tile[i+stride+1])
        }else{
            let p=|x:usize,y:usize|self.pyramid.pixel(self.level,x.min(w-1),y.min(h-1));
            (p(x,y),p(x+1,y),p(x,y+1),p(x+1,y+1))
        };
        let [a,b,c,d]=[a,b,c,d].map(f64::from);
        let (u,v)=(p.x-x as f64,p.y-y as f64);
        let top=a+(b-a)*u;let bottom=c+(d-c)*u;
        let gradient=if gaussian{self.gaussian_gradient(p)}else{V::new((b-a)*(1.-v)+(d-c)*v,bottom-top)};
        Some((top+(bottom-top)*v,gradient))
    }
}

#[derive(Clone,Copy)]
struct Warp { model:MotionModel, p:[f64;8] }
impl Warp {
    fn rotation(self)->(f64,f64){
        match self.model{
            MotionModel::TranslationRotation=>self.p[2].sin_cos(),
            MotionModel::Similarity=>self.p[3].sin_cos(),
            _=>(0.,1.),
        }
    }

    #[inline]
    fn project(self,v:V,(s,cos):(f64,f64))->V{
        let [tx,ty,a,b,c,d,e,f]=self.p;
        let (x,y)=(v.x,v.y);
        let q=match self.model{
            MotionModel::Translation=>v,
            MotionModel::TranslationRotation=>V::new(cos*x-s*y,s*x+cos*y),
            MotionModel::TranslationScale=>v*(1.+a),
            MotionModel::Similarity=>V::new(cos*x-s*y,s*x+cos*y)*(1.+a),
            MotionModel::Affine|MotionModel::Homography=>V::new((1.+a)*x+b*y,c*x+(1.+d)*y),
        }+V::new(tx,ty);
        if self.model==MotionModel::Homography {q*(1.+e*x+f*y).recip()}else{q}
    }

    fn translate(&mut self,shift:V) {
        self.p[0]+=shift.x;self.p[1]+=shift.y;
        if self.model==MotionModel::Homography{
            self.p[2]+=shift.x*self.p[6];self.p[3]+=shift.x*self.p[7];
            self.p[4]+=shift.y*self.p[6];self.p[5]+=shift.y*self.p[7];
        }
    }

    fn at(self,v:V) -> (V,[[f64;8];2]) { self.at_rot(v,self.rotation()) }

    #[inline]
    fn at_rot(self,v:V,(s,cos):(f64,f64)) -> (V,[[f64;8];2]) {
        let [tx,ty,a,b,c,d,e,f] = self.p;
        let (x,y)=(v.x,v.y);
        let mut j=[[0.;8];2];
        let q = match self.model {
            MotionModel::Translation => v,
            MotionModel::TranslationRotation => {
                let q=V::new(cos*x-s*y,s*x+cos*y);
                j[0][2]=-q.y; j[1][2]=q.x; q
            }
            MotionModel::TranslationScale => {
                j[0][2]=x; j[1][2]=y; v*(1.+a)
            }
            MotionModel::Similarity => {
                let v=V::new(cos*x-s*y,s*x+cos*y);
                let q=v*(1.+a);
                j[0][2]=v.x;j[1][2]=v.y;j[0][3]=-q.y;j[1][3]=q.x;
                q
            }
            MotionModel::Affine | MotionModel::Homography => {
                j[0][2]=x; j[0][3]=y; j[1][4]=x; j[1][5]=y;
                V::new((1.+a)*x+b*y,c*x+(1.+d)*y)
            }
        };
        j[0][0]=1.; j[1][1]=1.;
        let q=q+V::new(tx,ty);
        if self.model==MotionModel::Homography {
            let inv=(1.+e*x+f*y).recip();
            let q=q*inv;
            j[0][6]=-q.x*x; j[0][7]=-q.x*y;
            j[1][6]=-q.y*x; j[1][7]=-q.y*y;
            for row in &mut j { for a in row { *a *= inv; } }
            (q,j)
        } else { (q,j) }
    }
}

struct Sample { p:V, intensity:f64, gradient:V, weight:f64 }
fn inside(quad:[V;4],p:V)->bool {
    let sign=|i:usize| (quad[(i+1)%4]-quad[i]).perp_dot(p-quad[i]);
    (0..4).all(|i|sign(i)>=0.) || (0..4).all(|i|sign(i)<=0.)
}
fn bounds(quad:[V;4]) -> (V,V) {
    (quad.into_iter().fold(V::splat(f64::INFINITY),V::min),quad.into_iter().fold(V::splat(f64::NEG_INFINITY),V::max))
}
fn pattern(im:LevelView<'_, '_>,center:V,quad:[V;4],mask:Option<GrayImage<'_>>,factor:f64,offset:f64)->Option<Vec<Sample>> {
    let (low,high)=bounds(quad);
    let [width,height]=im.size();
    if low.x<0. || low.y<0. || high.x>=(width-1) as f64 || high.y>=(height-1) as f64 { return None; }
    let mut out=Vec::new();
    for y in low.y.ceil() as usize..=high.y.floor() as usize { for x in low.x.ceil() as usize..=high.x.floor() as usize {
        let p=V::new(x as f64,y as f64);
        if !inside(quad,p) { continue; }
        let (intensity,gradient)=im.sample(p)?;
        let weight=mask.map_or(1.,|m| m.sample(p*factor+V::splat(offset)).map_or(0.,|s|s.0.clamp(0.,1.)));
        if weight>0. { out.push(Sample{p:p-center,intensity,gradient,weight}); }
    }}
    (!out.is_empty()).then_some(out)
}

fn canonical_pattern(im:LevelView<'_, '_>,center:V,[a,b,c,d]:[V;4],mask:Option<GrayImage<'_>>)->Option<Vec<Sample>> {
    let w=b.distance(a).max(c.distance(d)) as usize;
    let h=d.distance(a).max(c.distance(b)) as usize;
    if w==0||h==0{return None;}
    let u=b-c; let v=d-c;
    let correction=a-b+c-d;
    let det=u.perp_dot(v);
    let projective=if correction.length_squared()<1e-20 {V::ZERO} else {
        if det.abs()<1e-12{return None;}
        V::new(correction.perp_dot(v),u.perp_dot(correction))/det
    };
    let sx=b*(1.+projective.x)-a;let sy=d*(1.+projective.y)-a;
    let mut out=Vec::with_capacity(w.checked_mul(h)?);
    for y in 0..h{for x in 0..w{
        let u=x as f64/w as f64;let v=y as f64/h as f64;
        let p=(a+sx*u+sy*v)/(1.+projective.x*u+projective.y*v);
        let (intensity,gradient)=im.sample_gradient(p,true)?;
        let weight=mask.map_or(1.,|m|m.sample(p).map_or(0.,|s|s.0.clamp(0.,1.)));
        if weight>0.{out.push(Sample{p:p-center,intensity,gradient,weight});}
    }}
    (!out.is_empty()).then_some(out)
}

fn inside_crop(quad:[V;4],crop:[[f64;2];2])->bool{
    let [low,high]=crop.map(|p|V::from_array(p).ceil());
    quad.iter().all(|p|p.cmpge(low).all()&&p.cmplt(high).all())
}

fn brute_clip(source:LevelView<'_, '_>,target:LevelView<'_, '_>,src:V,dst:V,
              quad:[V;4],guess:[V;4],inverse:Warp,options:&TrackerOptions<'_>)->Option<V>{
    let rotation=inverse.rotation();
    let (lo,hi)=bounds(guess);
    let origin=lo.floor();
    let pattern_size=(hi.ceil()-origin).as_ivec2();
    let ext=V::from_array(target.size().map(|x|x as f64));
    let [low,high]=target.crop.map_or([V::ZERO,ext],|c|[c.low,c.high]);
    let limit=(high-low).as_ivec2()-pattern_size;
    if pattern_size.min_element()<=0||limit.min_element()<=0{return None;}
    let pitch=(high.x-low.x) as usize;
    let mut samples=Vec::new();
    for y in 0..pattern_size.y as usize{for x in 0..pattern_size.x as usize{
        let p=src+inverse.project(origin+V::new(x as f64,y as f64)-dst,rotation);
        if (0..4).any(|i|(quad[(i+1)%4]-quad[i]).perp_dot(p-quad[i])<=0.){continue;}
        let weight=options.mask.map_or(1.,|m|m.sample(p).map_or(0.,|v|v.0 as f32));
        if weight==0.{continue;}
        samples.push((y*pitch+x,source.sample(p)?.0 as f32,weight));
    }}
    if samples.is_empty(){return None;}
    let weighted_sum=|values:&[(usize,f32,f32)]|values.iter().map(|&(_,v,w)|v*w).sum::<f32>();
    let weight_sum=if options.normalize{
        let weight_sum=samples.iter().map(|s|s.2).sum::<f32>();
        let inv=weight_sum/weighted_sum(&samples);
        for (_,v,_) in &mut samples{*v*=inv;}
        weight_sum
    }else{1.};
    let mut search=Vec::with_capacity(pitch*((high.y-low.y) as usize));
    for y in low.y as i64..high.y as i64{for x in low.x as i64..high.x as i64{
        search.push(target.raw_integer_value(x,y));
    }}
    let (mut best,mut location)=(f32::INFINITY,None);
    for y in 0..limit.y as usize{for x in 0..limit.x as usize{
        let pixels=&search[y*pitch+x..];
        let factor=if options.normalize{
            weight_sum/samples.iter().map(|&(i,_,w)|pixels[i]*w).sum::<f32>()
        }else{1.};
        let mut error=0.;
        for &(i,v,w) in &samples{
            error+=(w*(v-pixels[i]*factor)).abs();
            if error>=best{break;}
        }
        if error<best{
            best=error;location=Some(low+V::new(x as f64,y as f64)-origin);
        }
    }}
    location
}

fn quality(samples:&[Sample], im:LevelView<'_, '_>,warp:Warp,center:V) -> Option<f64> {
    let mut sw=0.;let mut x=0.;let mut y=0.;let mut xx=0.;let mut yy=0.;let mut xy=0.;
    let rot=warp.rotation();
    for s in samples {
        let (v,_)=im.sample(center+warp.project(s.p,rot))?;
        let w=s.weight; let u=s.intensity;
        sw+=w;x+=w*u;y+=w*v;xx+=w*u*u;yy+=w*v*v;xy+=w*u*v;
    }
    let var=(xx-x*x/sw)*(yy-y*y/sw);
    (var>0.).then(||((xy-x*y/sw)/var.sqrt()).clamp(-1.,1.))
}

#[inline]
fn add_normal(a:&mut [f64;64], b:&mut [f64;8], jac:[f64;8], n:usize, weight:f64, residual:f64){
    for i in 0..n{
        let w=weight*jac[i];
        b[i]+=w*residual;
        let j=i*n;
        add_scaled(&mut a[j..j+n],&jac[..n],w);
    }
}

#[cfg(target_arch="x86_64")]
#[inline]
fn add_scaled(out:&mut [f64],input:&[f64],scale:f64){
    use std::arch::x86_64::*;
    let (out,tail)=out.as_chunks_mut::<2>();
    let (input,last)=input.as_chunks::<2>();
    // SAFETY: two complete doubles per chunk, and SSE2 is baseline on x86-64.
    unsafe{
        let scale=_mm_set1_pd(scale);
        for (out,input) in out.iter_mut().zip(input){
            let x=_mm_loadu_pd(out.as_ptr());
            let y=_mm_loadu_pd(input.as_ptr());
            _mm_storeu_pd(out.as_mut_ptr(),_mm_add_pd(x,_mm_mul_pd(y,scale)));
        }
    }
    for (out,&input) in tail.iter_mut().zip(last){*out+=input*scale;}
}

#[cfg(not(target_arch="x86_64"))]
#[inline]
fn add_scaled(out:&mut [f64],input:&[f64],scale:f64){
    for (out,&input) in out.iter_mut().zip(input){*out+=input*scale;}
}

struct Residual { dst:f64, dst_jac:[f64;8],src_jac:[f64;8] }
fn fit(samples:&[Sample], im:LevelView<'_, '_>, center:V, quad:[V;4], initial:Warp, mut warp:Warp, o:&TrackerOptions<'_>, dst:&mut Vec<Residual>) -> Option<Warp> {
    let n=warp.model.dim();
    let gaussian=im.level==0&&o.source_search.is_some();
    let mut damping=if gaussian{1e-4}else{1e-6};
    let mut rejection=2.;
    let mut step=[0.;8];
    let (sw,sv)=if o.normalize{
        samples.iter().fold((0.,0.),|(w,v),s|(w+s.weight,v+s.weight*s.intensity))
    }else{(1.,1.)};
    let sa=sw/sv.abs().max(1e-12);
    let linearize=|w:Warp, dst:&mut Vec<Residual>, esm:bool, deriv:bool| -> Option<(f64,[f64;64],[f64;8])> {
        let rot=w.rotation();
        let mut a=[0.;64];let mut b=[0.;8];let mut err=0.;
        let mut bv=0.;let mut dj=[0.;8];
        dst.clear();
        for s in samples{
            let (v,mut jac,src)=if deriv{
                let (q,j)=w.at_rot(s.p,rot);
                let (v,g)=im.sample_gradient(center+q,gaussian)?;
                let to_jac=|g:V|std::array::from_fn(|i|g.x*j[0][i]+g.y*j[1][i]);
                (v,to_jac(g),if esm{to_jac(s.gradient)}else{[0.;8]})
            }else{
                (im.sample(center+w.project(s.p,rot))?.0,[0.;8],[0.;8])
            };
            let weight=if gaussian{s.weight*s.weight}else{s.weight};
            if o.normalize{
                bv+=s.weight*v;
                if deriv{add_scaled(&mut dj[..n],&jac[..n],s.weight);}
                dst.push(Residual{dst:v,dst_jac:jac,src_jac:src});
            }else{
                let residual=s.intensity-v;
                err+=weight*residual*residual;
                if deriv{
                    if esm{for i in 0..n{jac[i]=(jac[i]+src[i])*0.5;}}
                    add_normal(&mut a,&mut b,jac,n,weight,residual);
                }
            }
        }
        if o.normalize{
            let sb=sw/bv.abs().max(1e-12);
            for (s,&Residual{dst:v,dst_jac:mut jac,src_jac:src}) in samples.iter().zip(dst.iter()){
                let residual=s.intensity*sa-v*sb;
                let weight=if gaussian{s.weight*s.weight}else{s.weight};
                err+=weight*residual*residual;
                if deriv{
                    if esm{for i in 0..n{jac[i]=0.5*(jac[i]+src[i]*sa/sb);}}
                    if bv!=0.{add_scaled(&mut jac[..n],&dj[..n],-v/bv);}
                    for k in &mut jac[..n]{*k*=sb;}
                    add_normal(&mut a,&mut b,jac,n,weight,residual);
                }
            }
        }
        if o.regularization>0. && n>2 {
            let weight=o.regularization;
            let center=quad.into_iter().sum::<V>()/4.;
            let (cent,jcent)=w.at(center);
            let base=initial.at(center).0;
            for corner in quad {
                let (q,j)=w.at(corner);
                let residual=(initial.at(corner).0-base)-(q-cent);
                err+=weight*residual.length_squared();
                if !deriv {continue;}
                for row in 0..2 {
                    for i in 0..n {
                        let v=j[row][i]-jcent[row][i];
                        b[i]+=weight*v*residual[row];
                        for k in 0..n { a[i*n+k]+=weight*v*(j[row][k]-jcent[row][k]); }
                    }
                }
            }
        }
        Some((err,a,b))
    };
    let mut system=None;
    let inside=|w:Warp|im.crop.is_none_or(|c|{
        let rot=w.rotation();
        quad.iter().all(|&p|{
            let p=center+w.project(p,rot);
            p.cmpge(c.low).all()&&p.cmplt(c.high).all()
        })
    });
    if !inside(warp){return None;}
    for _ in 0..o.max_iterations {
        if system.is_none(){system=Some(linearize(warp,dst,o.esm&&(gaussian||damping<=1e-3),true)?);}
        let (old,mut lhs,rhs)=system.unwrap();
        if old==0. {break;}
        step[..n].copy_from_slice(&rhs[..n]);
        let mut diagonal=[0.;8];
        for i in 0..n {
            diagonal[i]=damping*lhs[i*n+i].clamp(1e-6,1e32);
            lhs[i*n+i]+=diagonal[i];
        }
        if !solve_linear(&mut lhs[..n*n],&mut step[..n]) { return None; }
        let mut next=warp;
        for (v,d) in next.p.iter_mut().zip(step).take(n){*v+=d;}
        let (new_rot,rot)=(next.rotation(),warp.rotation());
        let change=quad.iter().map(|&p|next.project(p,new_rot).distance(warp.project(p,rot))).fold(0.,f64::max);
        // The damped equations give the undamped predicted cost reduction
        // without evaluating the Jacobian a second time.
        let predicted=(0..n).map(|i|step[i]*(rhs[i]+diagonal[i]*step[i])).sum::<f64>();
        let trial=linearize(next,dst,false,false).map(|(new,_,_)|new);
        let rho=trial.map_or(0.,|new|if predicted>0.{(old-new)/predicted}else{0.});
        if trial.is_some_and(|new|if gaussian{rho>1e-3}else{new<old}) {
            if !inside(next){return None;}
            warp=next;
            damping=if gaussian{(damping*(1.-(2.*rho-1.).powi(3)).max(1./3.)).max(1e-16)}
                else{(damping*0.3_f64).max(1e-12)};
            rejection=2.;
            system=None;
            if change<o.tolerance || old-trial.unwrap()<1e-20 { break; }
        } else if gaussian {
            damping*=rejection;
            rejection*=2.;
        } else {
            if change<o.tolerance { break; }
            damping*=10.;
            system=None;
        }
    }
    Some(warp)
}

pub fn track_region(source:GrayImage<'_>,target:GrayImage<'_>,region:Region,guess:Region,o:&TrackerOptions<'_>)->Option<(Region,f64)> {
    let source=TrackPyramid::new(source,o.sigma)?;
    let target=TrackPyramid::new(target,o.sigma)?;
    track_prepared(&source,&target,region,guess,o)
}

pub fn track_prepared(source:&TrackPyramid<'_>,target:&TrackPyramid<'_>,region:Region,guess:Region,o:&TrackerOptions<'_>)->Option<(Region,f64)> {
    if o.mask.is_some_and(|m|!m.valid()){return None;}
    let center=V::from_array(region.center);
    let corners=region.corners.map(V::from_array); let dest=guess.corners.map(V::from_array);
    let (src,dst)=if let Some(rect)=o.source_search {
        if o.model==MotionModel::Homography{
            let a=V::from_array(rect[0]).ceil();
            (a,o.search.map_or(a,|b|V::from_array(b[0]).ceil()))
        }else{
            let centroid=|q:[V;4]|q.into_iter().sum::<V>()*0.25;
            (centroid(corners),centroid(dest))
        }
    }else{(center,V::from_array(guess.center))};
    let (lo,hi)=bounds(corners);
    let max_levels=source.levels.len().min(target.levels.len());
    let clip_brute=o.brute&&o.source_search.is_some();
    let mut total_levels=1;
    let mut factor=1.;
    while o.source_search.is_none()&&total_levels<max_levels&&(hi-lo).min_element()/factor>=16. {
        total_levels+=1;factor*=2.;
    }
    if let Some(crop)=o.source_search{
        if !inside_crop(corners,crop)||o.search.is_some_and(|dest_crop|!inside_crop(dest,dest_crop)){return None;}
    }
    let initial_warp=|from:[V;4],to:[V;4],src:V,dst:V|->Option<Warp>{
        let mut warp=Warp{model:o.model,p:[0.;8]};
        let from=from.map(|p|p-src);
        let to=to.map(|p|p-dst);
        if o.source_search.is_some() {
            if matches!(o.model,MotionModel::TranslationScale|MotionModel::Similarity){
                warp.p[2]=1.-to.iter().map(|p|p.length()).sum::<f64>()
                    /from.iter().map(|p|p.length()).sum::<f64>();
            }
            if matches!(o.model,MotionModel::TranslationRotation|MotionModel::Similarity){
                let (sin,cos)=from.iter().zip(to).fold((0.,0.),|(s,c),(&a,b)|(s+a.perp_dot(b),c+a.dot(b)));
                warp.p[if o.model==MotionModel::Similarity{3}else{2}]=sin.atan2(cos);
            }
            if !matches!(o.model,MotionModel::Affine|MotionModel::Homography){return Some(warp);}
        }
        let n=warp.model.dim();
        for _ in 0..8 {
            let mut lhs=[0.;64];let mut rhs=[0.;8];
            for (p,to) in from.into_iter().zip(to) {
                let (q,j)=warp.at(p);
                let r=to-q;
                for m in 0..n {
                    rhs[m]+=j[0][m]*r.x+j[1][m]*r.y;
                    for k in 0..n { lhs[m*n+k]+=j[0][m]*j[0][k]+j[1][m]*j[1][k]; }
                }
            }
            if !solve_linear(&mut lhs[..n*n],&mut rhs[..n]) { return None; }
            for i in 0..n { warp.p[i]+=rhs[i]; }
            if rhs.iter().map(|v|v.abs()).sum::<f64>()<1e-12 {break;}
        }
        Some(warp)
    };
    let mut warp=initial_warp(corners,dest,src,dst)?;
    let source_crop=o.source_search.map(|r|Crop::new(r,source));
    let target_crop=o.search.filter(|_|source_crop.is_some()).map(|r|Crop::new(r,target));
    let fine_source=LevelView{pyramid:source,level:0,crop:source_crop.as_ref()};
    let fine_target=LevelView{pyramid:target,level:0,crop:target_crop.as_ref()};
    if clip_brute {
        let inverse=initial_warp(dest,corners,dst,src)?;
        warp.translate(brute_clip(fine_source,fine_target,src,dst,corners,dest,inverse,o)?);
    }
    warp.p[0]/=factor; warp.p[1]/=factor; warp.p[6]*=factor; warp.p[7]*=factor;
    let mut correlation=0.;
    let mut searched=clip_brute;
    let mut residuals=Vec::new();
    for (index,level) in (0..total_levels).rev().enumerate() {
        let (a,im)=if level==0{(fine_source,fine_target)}else{
            (LevelView{level,crop:None,..fine_source},LevelView{level,crop:None,..fine_target})
        };
        let offset=(factor-1.)*0.5;
        let scale=|p:V|(p-V::splat(offset))/factor;
        let ca=scale(src);let cb=scale(dst);
        let quad=corners.map(scale);
        let samples=if level==0&&o.source_search.is_some(){canonical_pattern(a,ca,quad,o.mask)}
            else{pattern(a,ca,quad,o.mask,factor,offset)};
        if let Some(samples)=samples {
            let [width,height]=im.size();
            let edge=V::new((width-1) as f64,(height-1) as f64);
            let initial=warp;
            if o.brute && !searched {
                let (l,h)=bounds(quad.map(|p|warp.at(p-ca).0+cb));
                let (low,high)=o.search.map_or((V::ZERO,edge),
                    |[u,v]| (scale(V::from_array(u)).max(V::ZERO),scale(V::from_array(v)).min(edge)));
                let lo=(low-l).ceil();let hi=(high-h).floor();
                let mut best=quality(&samples,im,warp,cb).unwrap_or(-2.);
                let mut best_shift=V::ZERO;
                for y in lo.y as i64..=hi.y as i64 { for x in lo.x as i64..=hi.x as i64 {
                    let mut candidate=initial;
                    candidate.translate(V::new(x as f64,y as f64));
                    let value=quality(&samples,im,candidate,cb).unwrap_or(-2.);
                    if value>best {best=value;best_shift=V::new(x as f64,y as f64);}
                }}
                warp.translate(best_shift);
                searched=true;
            }
            // At full resolution keep samples on the destination grid for translation.
            // Resampling an already resampled destination twice biases fractional offsets.
            let inverse=if level==0 && o.model==MotionModel::Translation && o.mask.is_none() && o.source_search.is_none(){
                let shift=warp.at(V::ZERO).0;
                let moved=quad.map(|p|p-ca+cb+shift);
                pattern(im,cb,moved,None,1.,0.).and_then(|samples|{
                    let mut back=warp;
                    back.p[0]=-back.p[0];back.p[1]=-back.p[1];
                    let mut corrected=fit(&samples,a,ca,moved.map(|p|p-cb),back,back,o,&mut residuals)?;
                    let score=quality(&samples,a,corrected,ca)?;
                    corrected.p[0]=-corrected.p[0];corrected.p[1]=-corrected.p[1];
                    Some((corrected,score))
                })
            }else{None};
            if let Some((corrected,score))=inverse{
                warp=corrected;correlation=score;
            }else{
                let fitted=fit(&samples,im,cb,quad.map(|p|p-ca),initial,warp,o,&mut residuals);
                warp=if o.source_search.is_some(){fitted?}else{fitted.unwrap_or(warp)};
                correlation=quality(&samples,im,warp,cb).unwrap_or(-2.);
            }
        } else if index+1==total_levels { return None; }
        if index+1<total_levels {
            warp.p[0]*=2.;warp.p[1]*=2.;warp.p[6]*=0.5;warp.p[7]*=0.5;factor*=0.5;
        }
    }
    if correlation<o.min_correlation { return None; }
    let result_corners=corners.map(|p|dst+warp.at(p-src).0);
    if o.source_search.is_some()&&o.search.is_some_and(|crop|!inside_crop(result_corners,crop)){return None;}
    let result=Region{center:(dst+warp.project(center-src,warp.rotation())).to_array(),corners:result_corners.map(|p|p.to_array())};
    Some((result,correlation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiled_pyramid_matches_separable_filter_across_edges() {
        let [w,h]=[51,47];
        let pixels=(0..w*h).map(|i|((i*3571%4093) as f32)/4093.).collect::<Vec<_>>();
        let image=GrayImage{width:w,height:h,pixels:&pixels};
        let pyramid=TrackPyramid::new(image,0.9).unwrap();
        let kernel=kernels(0.9).0;
        let mut horizontal=vec![0.;w*h];
        let mut filtered=vec![0.;w*h];
        crate::detect::convolve(&pixels,w,&mut horizontal,&kernel,1);
        crate::detect::convolve(&horizontal,w,&mut filtered,&kernel,w);
        for y in 0..h {
            for x in 0..w {
                assert_eq!(pyramid.pixel(0,x,y),filtered[y*w+x],"level 0 ({x},{y})");
            }
        }
        for y in 0..h/2 {
            for x in 0..w/2 {
                let i=2*(y*w+x);
                let expected=(filtered[i]+filtered[i+1]+filtered[i+w]+filtered[i+w+1])*0.25;
                assert_eq!(pyramid.pixel(1,x,y),expected,"level 1 ({x},{y})");
            }
        }
    }

    #[test]
    fn crop_blurs_only_its_own_pixels_at_the_search_boundary() {
        let pixels=[1.;36*32];
        let source=TrackPyramid::new(GrayImage{width:36,height:32,pixels:&pixels},0.9).unwrap();
        let crop=Crop::new([[8.,7.],[28.,27.]],&source);
        let view=LevelView{pyramid:&source,level:0,crop:Some(&crop)};
        let kernel=kernels(0.9).0;
        let expected=kernel[kernel.len()/2..].iter().sum::<f64>();
        let (left,gradient)=view.sample_gradient(V::new(8.,17.),true).unwrap();
        let (right,_)=view.sample(V::new(27.7,17.)).unwrap();
        assert!((left-expected).abs()<1e-6 && (right-expected).abs()<1e-6);
        assert!(gradient.x>0. && gradient.y.abs()<1e-8);
        assert_eq!(view.sample(V::new(18.,17.)).unwrap().0,1.);
        let outside=view.sample(V::new(7.75,17.)).unwrap().0;
        assert!((outside-(expected-0.25*kernel[kernel.len()/2-1])).abs()<1e-6);
    }

    #[test]
    fn translated_texture() {
        let (w,h)=(96,80);
        let texture=|x:f64,y:f64| (0.4+0.09*(0.43*x+0.13*y).sin()+0.13*(0.21*y-0.06*x).cos()+0.22*(0.37*x-0.53*y).sin()) as f32;
        let a:Vec<_>=(0..w*h).map(|i|texture((i%w) as f64,(i/w) as f64)).collect();
        let source=GrayImage{width:w,height:h,pixels:&a};
        let r=Region{center:[45.,40.],corners:[[33.,28.],[57.,28.],[57.,52.],[33.,52.]]};
        let opts=TrackerOptions{search:Some([[23.,18.],[67.,62.]]),..Default::default()};
        for shift in [V::new(4.,-3.),V::new(3.25,-2.625)] {
            let b:Vec<_>=(0..w*h).map(|i|{
                let p=V::new((i%w) as f64,(i/w) as f64)-shift;
                source.sample(p).map_or(0.,|(v,_)|v as f32)
            }).collect();
            let (m,_)=track_region(source,GrayImage{width:w,height:h,pixels:&b},r,r,&opts).unwrap();
            let expected=V::from_array(r.center)+shift;
            assert!(V::from_array(m.center).distance(expected)<0.01,"expected {expected:?}, got {:?}",m.center);
        }
    }

    #[test]
    fn all_models_follow_translation_despite_exposure_change() {
        let [w,h]=[86,64];
        let signal=|x:f64,y:f64|
            (0.5+0.14*(0.43*x+0.17*y).sin()+0.2*(0.31*y-0.16*x).cos()+0.15*(0.57*x-0.19*y).sin()) as f32;
        let [dx,dy]=[3.,-2.];
        let a=(0..w*h).map(|i|signal((i%w) as f64,(i/w) as f64)).collect::<Vec<_>>();
        let b=(0..w*h).map(|i|0.72*signal((i%w) as f64-dx,(i/w) as f64-dy)).collect::<Vec<_>>();
        let src=TrackPyramid::new(GrayImage{width:w,height:h,pixels:&a},0.9).unwrap();
        let dst=TrackPyramid::new(GrayImage{width:w,height:h,pixels:&b},0.9).unwrap();
        let r=Region{center:[41.,29.],corners:[[30.,19.],[52.,19.],[52.,39.],[30.,39.]]};
        for model in [MotionModel::Translation,MotionModel::TranslationRotation,MotionModel::TranslationScale,
            MotionModel::Similarity,MotionModel::Affine,MotionModel::Homography] {
            let opts=TrackerOptions{model,normalize:true,search:Some([[23.,12.],[59.,46.]]),..Default::default()};
            let (result,correlation)=track_prepared(&src,&dst,r,r,&opts).unwrap();
            assert!(correlation>0.999,"{model:?}: {correlation}");
            for (a,b) in r.corners.into_iter().zip(result.corners).chain([(r.center,result.center)]) {
                assert!((b[0]-a[0]-dx).hypot(b[1]-a[1]-dy)<0.02,"{model:?}: {a:?} -> {b:?}");
            }
        }
    }
}
