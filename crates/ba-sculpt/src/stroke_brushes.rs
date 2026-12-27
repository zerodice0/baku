use super::stroke::{BrushKind, BrushSettings};
use glam::Vec3;

pub(super) fn project_plane(vector: Vec3, normal: Vec3) -> Vec3 {
    vector - normal * vector.dot(normal)
}

impl BrushKind {
    pub(super) fn strength(self, alpha: f32, pressure: f32, flip: f32) -> f32 {
        let signed = alpha * alpha * pressure * flip;
        let positive = alpha * alpha * pressure;
        match self {
            Self::Inflate => signed * if flip > 0. { 0.25 } else { 0.125 },
            Self::Clay => 0.25 * alpha * alpha * flip * pressure.powi(4),
            Self::ClayStrips{..} => 0.3 * alpha * alpha * flip * pressure.powf(1.5),
            Self::ClayThumb => 1.3 * alpha * alpha * flip * pressure * pressure,
            Self::Slide{..} => positive*2.,
            Self::Paint(_) => pressure*pressure,
            Self::Smear(_) | Self::Blur | Self::EraseDisplacement | Self::SmearDisplacement(_) => positive,
            Self::Pinch => signed * if flip > 0. { 1. } else { 0.25 },
            Self::Cloth(b) => match b.mode {2=>alpha,7=>alpha*pressure,6=>0.1*signed,_=>10.*signed},
            Self::Grab | Self::Elastic{..} | Self::SnakeHook{..} | Self::Pose(_) | Self::Boundary(_) => alpha,
            Self::Thumb | Self::Nudge | Self::Rotate | Self::MaskSmooth | Self::Plane | Self::FaceSet(_) => positive,
            _ => signed,
        }
    }

    pub(super) fn samples_original(self,accumulate:bool,anchored:bool)->bool {
        match self {
            Self::DrawSharp=>accumulate,
            Self::Draw|Self::Slide{..}|Self::Crease|Self::Blob|Self::Inflate|Self::Clay|Self::ClayStrips{..}|
            Self::ClayThumb|Self::Rotate|Self::Plane|Self::SceneProject{..}=>!accumulate,
            _=>anchored,
        }
    }

    pub(super) fn needs_original_bounds(self)->bool {
        matches!(self,Self::Grab|Self::Thumb|Self::Rotate|Self::Layer(_)|Self::DrawSharp|Self::Elastic{..}|
            Self::Smooth|Self::SurfaceSmooth{..}|Self::Boundary(_)|Self::Pose(_))
    }

    pub(super) fn restores_positions(self) -> bool {
        matches!(self, Self::Grab | Self::Thumb | Self::Rotate | Self::Elastic{..} | Self::Pose(_))
            || matches!(self,Self::Boundary(b) if b.mode!=5)
    }

    pub(super) fn uses_stroke_start(self) -> bool {
        matches!(self, Self::Grab | Self::Thumb | Self::Rotate | Self::Elastic{..} | Self::Pose(_) | Self::Boundary(_))
            || matches!(self,Self::Cloth(b) if b.mode==2)
    }

    pub(super) fn needs_area_normal(self) -> bool {
        !matches!(self, Self::Inflate | Self::Smooth | Self::SurfaceSmooth{..} | Self::Mask | Self::MaskSmooth | Self::FaceSet(_) | Self::Layer(_) | Self::Slide{..} | Self::Paint(_) | Self::Smear(_) | Self::Blur | Self::SceneProject{brush_normal:false,..})
    }
}

pub(super) struct Dab<'a> {
    pub settings: &'a BrushSettings,
    pub radius: f32,
    pub initial_radius: f32,
    pub strength: f32,
    pub pressure: f32,
    pub center: Vec3,
    pub view: Vec3,
    pub normal: Vec3,
    pub drag: Vec3,
    pub rotation_angle:f32,
    pub elastic_direction:f32,
    pub rake_axis:Vec3,
    pub rake_angle:f32,
}

#[derive(Clone, Copy)]
pub(super) enum NormalPush {
    Area(Vec3),
    Vertex(Vec3),
}

impl NormalPush {
    pub(super) fn offset(self, normal: Vec3) -> Vec3 {
        match self {
            Self::Area(offset) => offset,
            Self::Vertex(factor) => normal * factor,
        }
    }
}

impl Dab<'_> {
    pub(super) fn normal_push(&self) -> Option<NormalPush> {
        let scale = Vec3::from(self.settings.scale);
        match self.settings.kind {
            BrushKind::Draw | BrushKind::DrawSharp =>
                Some(NormalPush::Area(self.normal * self.radius * scale * self.strength)),
            BrushKind::Inflate => Some(NormalPush::Vertex(scale * self.radius * self.strength)),
            _ => None,
        }
    }

    pub fn translation(&self, p: Vec3, normal: Vec3, factor: f32) -> Vec3 {
        let s = self.settings;
        let scale = Vec3::from(s.scale);
        let push = self.radius * self.strength;
        let inward = self.center - p;
        let delta = match s.kind {
            BrushKind::Draw | BrushKind::DrawSharp | BrushKind::Inflate => self.normal_push().unwrap().offset(normal),
            BrushKind::Clay => {
                let offset = s.plane_offset * if s.offset_pressure { self.pressure } else { 1. };
                let distance = (self.initial_radius * offset).abs().copysign(self.strength);
                let plane = self.center + self.normal * scale * distance;
                self.normal * (plane - p).dot(self.normal) * self.strength.abs()
            }
            BrushKind::Pinch => {
                let across = self.normal.cross(self.drag).normalize_or_zero();
                if across == Vec3::ZERO { return Vec3::ZERO; }
                (across * across.dot(inward) + self.normal * self.normal.dot(inward)) * self.strength
            }
            BrushKind::Crease | BrushKind::Blob => {
                let inward = if s.tube { project_plane(inward, self.view) } else { inward };
                let gain = s.crease_pinch * s.crease_pinch;
                let alpha = s.strength * s.strength;
                let pinch = self.strength.abs() * if alpha > 0. { gain / alpha } else { gain };
                let pinch = if matches!(s.kind, BrushKind::Blob) { -pinch } else { pinch };
                project_plane(inward, self.normal) * pinch + self.normal * scale * push
            }
            BrushKind::Grab => {
                let mut grab=self.aligned_drag();
                if s.grab_silhouette {
                    let sign = self.normal.dot(self.drag);
                    let sign = if sign > 0. { 1. } else if sign < 0. { -1. } else { 0. };
                    grab *= normal.dot(grab.normalize_or_zero() * sign).max(0.);
                }
                grab * self.strength
            }
            BrushKind::Thumb | BrushKind::Nudge => {
                self.normal.cross(self.drag).cross(self.normal) * self.strength
            }
            BrushKind::Elastic{mode,volume}=>{
                let drag=self.aligned_drag();
                let a=(4.*std::f32::consts::PI).recip();
                let b=a/(4.*(1.-volume));
                let c=2.*(3.*a-2.*b);
                if mode<3 {
                    drag*(20.*self.strength*kelvinlet_grab(-inward,self.radius,a,b,c,mode))
                }else{
                    let force=drag.length()*self.strength*self.elastic_direction;
                    let center=self.center;
                    let radius_sq=self.radius*self.radius;
                    let field=|p:Vec3|{
                        let q=p-center;
                        let r=(q.length_squared()+radius_sq).sqrt();
                        let main=if mode==3{2.*b-a}else{-a};
                        let u=main/r.powi(3)+(3.*radius_sq)/(2.*r.powi(5));
                        let direction=if mode==3 {q}else{self.normal.cross(q)};
                        direction*((u*c)*force)
                    };
                    let k0=field(p);
                    let k1=field(p+k0*0.5);
                    let k2=field(p+k1*0.5);
                    let k3=field(p+k2-center);
                    (k0+k1*2.+k2*2.+k3)*(1./6.)
                }
            }
            BrushKind::SnakeHook{elastic}=>{
                let drag=self.aligned_drag();
                let strength=if elastic{1.}else{factor*self.strength};
                let mut delta=drag*strength;
                let pinch=2.*(0.5-s.crease_pinch)*drag.length()/self.radius;
                if pinch!=0. {
                    let r=-inward;
                    let r=if s.tube {project_plane(r,self.view)}else{r};
                    let mut q=r+drag;
                    if drag.length_squared()>f32::EPSILON {
                        q-=drag*(q.dot(drag)/drag.length_squared());
                    }
                    let reduction=if pinch>0.{(q.length()/self.radius).min(1.).powi(2)}else{1.};
                    delta-=q*(pinch*strength*reduction);
                }
                if self.rake_axis!=Vec3::ZERO && self.rake_angle!=0. {
                    delta+=glam::Quat::from_axis_angle(self.rake_axis,self.rake_angle*strength)*(-inward)+inward;
                }
                if elastic {
                    let a=(4.*std::f32::consts::PI).recip();
                    let b=a/(4.*(1.-0.4));
                    let c=2.*(3.*a-2.*b);
                    delta*=kelvinlet_grab(-inward,self.radius,a,b,c,2)*(factor*self.strength*20.);
                }
                return delta;
            }
            BrushKind::Rotate => {
                if self.normal==Vec3::ZERO || self.rotation_angle==0. {return Vec3::ZERO;}
                return glam::Quat::from_axis_angle(self.normal,self.rotation_angle*factor)*(-inward)+inward;
            }
            BrushKind::Pose(_) | BrushKind::Boundary(_) | BrushKind::Cloth(_) | BrushKind::Smooth | BrushKind::SurfaceSmooth{..} | BrushKind::Mask | BrushKind::MaskSmooth | BrushKind::Plane | BrushKind::FaceSet(_) | BrushKind::Layer(_) | BrushKind::ClayStrips{..} | BrushKind::ClayThumb | BrushKind::Slide{..} | BrushKind::Scrape{..} | BrushKind::Paint(_) | BrushKind::Smear(_) | BrushKind::Blur | BrushKind::Simplify | BrushKind::EraseDisplacement | BrushKind::SmearDisplacement(_) | BrushKind::SceneProject{..} => unreachable!(),
        };
        delta * factor
    }

    fn aligned_drag(&self)->Vec3 {
        let amount=self.settings.normal_weight;
        if amount<=0. {return self.drag;}
        let align=project_plane(self.normal,self.view).dot(self.normal).abs();
        let align=if align>f32::EPSILON{align.recip()}else{1.};
        self.drag*(1.-amount)+self.normal*(self.normal.dot(self.drag)*amount*align)
    }
}

fn kelvinlet_grab(delta:Vec3,radius:f32,a:f32,b:f32,c:f32,mode:i64)->f32 {
    let d2=delta.length_squared();
    let at=|r:f32|{
        let r2=r*r;
        let e=(d2+r2).sqrt();
        let e3=e*e*e;
        (a-b)/e+(b*d2)/e3+(a*r2)/(2.*e3)
    };
    let v=at(radius);
    if mode==0{return v*c;}
    let r1=radius*2.;
    let r2=radius*4.;
    let u=at(r1);
    if mode==1{return (v-u)*c/(radius.recip()-r1.recip());}
    let e0=radius*radius;
    let e1=r1*r1;
    let e2=r2*r2;
    let w1=-(e2-e0)/(e2-e1);
    let w2=(e1-e0)/(e2-e1);
    (v+w1*u+w2*at(r2))*c/(radius.recip()+w1/r1+w2/r2)
}
