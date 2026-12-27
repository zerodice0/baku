use super::{BrushKind,SculptSurface,distance,project_plane};
use crate::mesh::Groups;
use glam::{Vec3,Vec4};
use std::collections::BTreeMap;

#[derive(Clone,Copy)]
pub struct ColorPaint {
    pub primary:[f32;3],
    pub secondary:[f32;3],
    pub flow:f32,
    pub wet_mix:f32,
    pub wet_persistence:f32,
    pub wet_radius:f32,
    pub density:f32,
    pub pressure_flags:i64,
    pub blend:i64,
    pub tip:[f32;2],
}

impl ColorPaint {
    pub(super) fn cube_tip(self)->bool{self.tip[0]<1. || self.tip[1]!=1.}
}

pub type PaintTint=Box<dyn Fn([f32;3],f32,f32)->[f32;4]+Send+Sync>;

#[derive(Default)]
pub(super) struct ColorState {
    current:BTreeMap<usize,Vec4>,
    previous:BTreeMap<usize,Vec4>,
    pigment:BTreeMap<usize,Vec4>,
    pending:Vec<(usize,Vec4)>,
    wet_previous:Option<Vec4>,
    wet_candidates:Vec<usize>,
    density_seed:Option<f32>,
    changes:Option<BTreeMap<usize,Vec4>>,
}

pub(super) struct ColorStroke<'a> {
    original:&'a [[f32;4]],
    state:ColorState,
}

pub(super) struct ColorDab<'a> {
    pub kind:BrushKind,
    pub center:Vec3,
    pub view:Vec3,
    pub tube:Option<Vec3>,
    pub radius:f32,
    pub strength:f32,
    pub hardness:f32,
    pub front_only:bool,
    pub invert:bool,
    pub pressure:f32,
    pub alpha:f32,
    pub drag:Vec3,
    pub tip_frame:Option<(Vec3,Vec3,Vec3)>,
    pub tint:Option<Vec4>,
    pub color_texture:Option<&'a super::TextureDab<'a>>,
}

fn lerp(a:Vec4,b:Vec4,t:f32)->Vec4 {a*(1.-t)+b*t}
fn over(base:Vec4,src:Vec4)->Vec4 {base*(1.-src.w)+src}

fn paint_hash(number:u32)->f32 {
    super::filter_mesh::hash_2d(number,0) as f32*(1./u32::MAX as f32)
}

impl<'a> ColorStroke<'a> {
    pub fn new(original:&'a [[f32;4]],mut state:ColorState,preview:bool)->Self {
        state.changes=preview.then(BTreeMap::new);
        Self{original,state}
    }

    fn original(&self,v:usize)->Vec4 {self.original.get(v).copied().map_or(Vec4::ONE,Vec4::from)}
    fn read(&self,v:usize)->Vec4 {self.state.current.get(&v).copied().unwrap_or_else(||self.original(v))}
    fn prior(&self,v:usize)->Vec4 {self.state.previous.get(&v).copied().unwrap_or_else(||self.original(v))}

    pub fn restore(&mut self){
        if let Some(changes)=&mut self.state.changes {
            for (&v,&c) in &self.state.current { changes.entry(v).or_insert(c); }
        }
        self.state.current.clear();
    }

    pub fn preview(mut self,output:&mut Vec<(u32,[f32;4])>)->ColorState {
        for (v,before) in self.state.changes.take().unwrap_or_default() {
            let after=self.read(v);
            if after!=before {output.push((v as u32,after.to_array()));}
        }
        self.state
    }

    pub fn rows(self,output:&mut Vec<(usize,[f32;4])>){
        output.extend(self.state.current.into_iter().filter_map(|(v,c)|{
            let c=c.to_array();
            (c!=self.original.get(v).copied().unwrap_or([1.;4])).then_some((v,c))
        }));
    }

    pub fn apply(&mut self,surface:&SculptSurface,neighbors:Option<&Groups>,d:&ColorDab<'_>,falloff:&impl Fn(f32)->f32,clipped:&impl Fn([f32;3])->bool,automask:&impl Fn(&SculptSurface,usize)->f32){
        let mask=|v:usize|{
            let mut factor=if surface.hidden[v]==0{1.-surface.mask.get(v).copied().unwrap_or(0.)}else{0.};
            if factor>0. && d.front_only{factor*=d.view.dot(surface.normal(v,false)).max(0.);}
            factor*automask(surface,v)
        };
        let mut dry=Vec4::ZERO;
        let mut wet=Vec4::ZERO;
        let mut mix=0.;
        let mut flow=0.;
        let mut density=1.;
        let mut seed=0.;
        if let BrushKind::Paint(paint)=d.kind {
            let pressure=|bit:i64|if paint.pressure_flags&(1<<bit)==0{1.}else if paint.pressure_flags&(2<<bit)!=0{1.-d.pressure}else{d.pressure};
            flow=paint.flow*pressure(2);
            mix=paint.wet_mix;
            if paint.pressure_flags&(1<<4)!=0 {mix=1.-(1.-mix*pressure(4)).powi(2);}
            density=if paint.pressure_flags&(1<<8)!=0{pressure(8)}else{paint.density};
            seed=*self.state.density_seed.get_or_insert_with(||paint_hash((d.center.x*1000.) as i64 as u32));
            dry=d.tint.unwrap_or_else(||Vec3::from(if d.invert {paint.secondary}else{paint.primary}).extend(1.));
            if mix>0. {
                let range=d.radius*paint.wet_radius;
                self.state.wet_candidates.clear();
                surface.index.query(0,d.center,range,d.tube,&mut self.state.wet_candidates);
                let mut count=0;
                for &v in &self.state.wet_candidates {
                    let factor=mask(v);
                    if factor>0. && distance(surface.position(v,false)-d.center,d.tube)<range {
                        wet+=self.read(v)*factor;
                        count+=1;
                    }
                }
                if count!=0 && wet.is_finite() {
                    wet=(wet/(count as f32)).clamp(Vec4::ZERO,Vec4::ONE);
                    wet=lerp(wet,self.state.wet_previous.unwrap_or(wet),paint.wet_persistence*pressure(6));
                    self.state.wet_previous=Some(wet.clamp(Vec4::ZERO,Vec4::ONE));
                }
            }
        }
        if matches!(d.kind,BrushKind::Smear(_)) {
            if d.strength==0. {return;}
            for &v in &surface.candidates {
                let color=self.read(v);
                self.state.previous.insert(v,color);
            }
        }
        self.state.pending.clear();
        for &v in &surface.candidates {
            let factor=mask(v);
            if factor==0. || clipped(surface.positions[v]){continue;}
            let p=surface.position(v,false);
            let unit=if let (Some((x,y,z)),BrushKind::Paint(paint))=(d.tip_frame,d.kind) {
                let q=d.tube.map_or(p-d.center,|view|project_plane(p-d.center,view));
                let local=Vec3::new(q.dot(x),q.dot(y)/paint.tip[1],q.dot(z)).abs()/d.radius;
                if local.max_element()>1.{continue;}
                let excess=(local-Vec3::splat(1.-paint.tip[0])).max(Vec3::ZERO);
                if paint.tip[0]==0.{0.}else{excess.length()/paint.tip[0]}
            }else{distance(p-d.center,d.tube)/d.radius};
            if unit>=1.{continue;}
            let unit=if d.hardness==1. || unit<d.hardness{0.}else{(unit-d.hardness)/(1.-d.hardness)};
            let mut weight=factor*falloff(unit)*d.strength;
            if density<1. {
                let noise=paint_hash((seed*1000.*v as f32) as u32);
                if noise>density {weight*=density*noise;}
            }
            if weight==0.{continue;}
            let old=self.read(v);
            let color=match d.kind {
                BrushKind::Paint(mode)=>{
                    let dry=d.color_texture.map_or(dry,|texture|dry*texture.rgba(p).truncate().extend(1.));
                    let src=lerp(dry*(weight*flow),wet*(weight*flow),mix);
                    let buffer=self.state.pigment.entry(v).or_default();
                    *buffer=over(*buffer,src);
                    let buffer=*buffer;
                    crate::filter_color::brush_blend(self.original(v),buffer*d.alpha*automask(surface,v),mode.blend)
                        .clamp(Vec4::ZERO,Vec4::ONE)
                }
                BrushKind::Blur=>{
                    let ns=neighbors.unwrap().get(v);
                    let sum=ns.iter().map(|&w|self.read(w)).sum::<Vec4>();
                    let average=if ns.is_empty(){Vec4::ZERO}else{sum/ns.len() as f32};
                    lerp(old,average,weight)
                }
                BrushKind::Smear(mode)=>{
                    let ns=neighbors.unwrap();
                    let direction=match mode {1=>d.center-p,2=>p-d.center,_=>d.drag};
                    let no=surface.normal(v,false);
                    let direction=project_plane(direction,no).normalize_or_zero();
                    let (mut total,mut sum)=(0.,Vec4::ZERO);
                    for &w in ns.get(v) {
                        let edge=surface.position(w,false);
                        for &x in ns.get(w) {
                            if x==v{continue;}
                            let q=surface.position(x,false);
                            let diff=q-p;
                            let side=direction.dot(project_plane(diff,no).normalize_or_zero());
                            if side>=0.{continue;}
                            let edge=q.distance(edge);
                            let w=(1.+(diff.length()/d.strength-1.).abs())*if edge>0.{d.strength/edge}else{1.};
                            let w=w*side*side;
                            total+=w;
                            sum+=self.prior(x)*w;
                        }
                    }
                    let sampled=if total!=0.{sum/total}else{sum};
                    lerp(self.prior(v),sampled,weight)
                }
                _=>unreachable!(),
            };
            if color!=old {
                if let Some(changes)=&mut self.state.changes {changes.entry(v).or_insert(old);}
                self.state.pending.push((v,color));
            }
        }
        for &(v,color) in &self.state.pending {self.state.current.insert(v,color);}
    }
}
