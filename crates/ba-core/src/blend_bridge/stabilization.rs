use ba_blend::{Value, rig::{Action, FCurve}};
use glam::Vec2;

const IDENTITY: [f32; 4] = [0., 0., 1., 0.];
const TRANSLATION: i64 = 1 << 8;
const ROTATION: i64 = 1 << 12;
const WEIGHT_EPS: f32 = 0.005;
const SCALE_BIAS: f32 = 0.01;

#[derive(Clone, Copy)]
struct Sample { frame: i32, pos: Vec2, weight: f32 }
#[derive(Clone, Copy, Default)]
struct Offset { shift: Vec2, pivot: Vec2, angle: f32, zoom: f32 }

struct Track {
    flags: i64,
    samples: Vec<Sample>,
    start: i32,
    end: i32,
    base: Option<Offset>,
}

impl Track {
    fn sample(&self, frame:i32) -> Option<Sample> {
        self.samples.binary_search_by_key(&frame,|m|m.frame).ok().map(|i|self.samples[i])
    }

    fn adjacent(&self, frame: i32) -> [Option<Sample>;2] {
        let i=self.samples.partition_point(|m|m.frame<frame);
        [self.samples[..i].iter().rev().find(|m|m.weight>=WEIGHT_EPS).copied(),
         self.samples[i..].iter().find(|m|m.weight>=WEIGHT_EPS).copied()]
    }
}

fn curve<'a>(action: Option<&'a Action>, slot: i32, path: &str, component: i32) -> Option<&'a FCurve> {
    let action=action?;
    action.fcurves.iter().chain(action.slot_fcurves(slot)).find(|f|f.path()==path && f.array_index==component)
}

fn value(f: Option<&FCurve>, frame:i32, default:f32) -> f32 {
    f.and_then(|f|ba_anim::fcurve::evaluate(f,frame as f32).ok()).unwrap_or(default)
}

fn path_name(name: &str) -> String {
    name.replace('\\',"\\\\").replace('"',"\\\"")
}

fn average(tracks: &[Track], frame: i32, aspect: f32, rotation: bool, scaling: bool) -> Option<Offset> {
    let mut out=Offset::default();
    let mut weight=0.;
    let mut good=false;
    for t in tracks.iter().filter(|t|t.flags&TRANSLATION!=0) {
        if let (Some(base),Some(p))=(t.base,t.sample(frame)) {
            weight+=p.weight;
            good|=weight>WEIGHT_EPS;
            out.shift+=(base.shift+p.pos)*p.weight;
            out.pivot+=p.pos*p.weight;
        }
    }
    if !good {return None;}
    out.shift/=weight;
    out.pivot/=weight;
    if !rotation {return Some(out);}
    weight=0.;
    for t in tracks.iter().filter(|t|t.flags&ROTATION!=0) {
        if let (Some(base),Some(p))=(t.base,t.sample(frame)) {
            let d=(p.pos-out.pivot)*Vec2::new(aspect,1.);
            let rotated=Vec2::from_angle(base.angle).rotate(d);
            let squared=d.length_squared();
            let w=p.weight*(-(-squared).exp_m1());
            weight+=w;
            out.angle+=w*rotated.y.atan2(rotated.x);
            if scaling {out.zoom+=w*((squared.sqrt()+SCALE_BIAS)*base.zoom).ln();}
        }
    }
    if weight>0. {out.angle/=weight;out.zoom/=weight;}
    Some(out)
}

fn adjacent(tracks:&[Track], frame:i32, initialized:bool) -> [Option<i32>;2] {
    let mut left=None;
    let mut right=None;
    for t in tracks.iter().filter(|t|t.flags&TRANSLATION!=0 && (!initialized||t.base.is_some())) {
        let [a,b]=t.adjacent(frame);
        left=left.max(a.map(|p|p.frame));
        if let Some(x)=b.map(|p|p.frame) {right=Some(right.map_or(x,|y:i32|y.min(x)));}
    }
    [left,right]
}

fn initial_pivot(tracks:&[Track], frame:i32) -> Vec2 {
    let at=|f|{
        let (pos,w)=tracks.iter().filter(|t|t.flags&TRANSLATION!=0).filter_map(|t|t.sample(f))
            .fold((Vec2::ZERO,0.),|(pos,w),p|(pos+p.pos*p.weight,w+p.weight));
        (w>WEIGHT_EPS).then(||pos/w)
    };
    at(frame).or_else(||{
        let [a,b]=adjacent(tracks,frame,false);
        a.or(b).and_then(at)
    }).unwrap_or(Vec2::ZERO)
}

fn measurements(tracks:&[Track], frame:i32, aspect:f32, rotation:bool, scaling:bool) -> (Option<Offset>,bool) {
    let at=|f|average(tracks,f,aspect,rotation,scaling);
    if let Some(v)=at(frame) {return (Some(v),true);}
    let [a,b]=adjacent(tracks,frame,true);
    let result=match (a,b) {
        (Some(a),Some(b))=>at(a).zip(at(b)).map(|(x,y)|{
            let k=(frame as f32-a as f32)/(b as f32-a as f32);
            Offset{shift:x.shift.lerp(y.shift,k),pivot:x.pivot.lerp(y.pivot,k),angle:x.angle+(y.angle-x.angle)*k,zoom:x.zoom+(y.zoom-x.zoom)*k}
        }),
        (Some(f),None)|(None,Some(f))=>at(f),
        _=>None,
    };
    (result,false)
}

fn scale_for_border(data:Offset,pixel_aspect:f32,size:Vec2) -> f32 {
    let extent=Vec2::new(size.x.trunc(),size.y);
    let aspect=Vec2::new(pixel_aspect,1.);
    let corners=[Vec2::ZERO,Vec2::new(0.,extent.y),extent,Vec2::new(extent.x,0.)];
    let rotated=Vec2::from_angle(data.angle);
    let stable=corners.map(|p|(data.shift+data.pivot+rotated.rotate(p*aspect-data.pivot)*data.zoom)/aspect);
    let center=data.pivot+data.shift;
    let mut scale=1_f32;
    for i in 0..4 {
        let edge=stable[(i+1)%4]-stable[i];
        let distance=edge.perp_dot(center-stable[i]).abs();
        for p in corners {
            if edge.perp_dot(p-stable[i])>=0. {
                let required=edge.perp_dot(center-p).abs()/distance;
                if !required.is_nan() {scale=scale.max(required);}
            }
        }
    }
    scale
}

pub(super) fn evaluate(clip:Value<'_>, frame:i32, [width,height]:[f32;2]) -> [f32;4] {
    let Some(stab)=clip.field("tracking.stabilization")else{return IDENTITY;};
    let flags=stab.int("flag");
    if flags&1==0 || width<=0. || height<=0. {return IDENTITY;}
    let Some(camera)=clip.list("tracking.objects").find(|o|o.int("flag")&1!=0)else{return IDENTITY;};
    let pixel_aspect=clip.float("tracking.camera.pixel_aspect").max(f32::EPSILON);
    let size=Vec2::new(width*pixel_aspect,height);
    let aspect=size.x/size.y;
    let (rotation,scaling)=(flags&4!=0,flags&8!=0);
    let anchor=stab.int("anchor_frame") as i32;
    let start=clip.int("start_frame") as i32-1;
    let scene_frame=|f:i32|f.saturating_add(start);
    let adt=clip.follow("adt");
    let slot=adt.map_or(0,|v|v.field("slot_handle").or_else(||v.field("action_slot_handle")).map_or(0,|h|h.int("") as i32));
    let action=adt.and_then(|v|v.follow("action")).and_then(ba_blend::rig::action);
    let channel=|path:&str,component|curve(action.as_ref(),slot,path,component);
    let object=path_name(camera.string("name"));
    let mut tracks=camera.list("tracks").filter(|t|t.int("flag")&(TRANSLATION|ROTATION)!=0).filter_map(|t|{
        let default=t.float("weight_stab");
        let name=path_name(t.string("name"));
        let path=format!("tracking.objects[\"{object}\"].tracks[\"{name}\"].weight_stab");
        let weight=channel(&path,0);
        let mut start=i32::MAX;
        let mut end=i32::MIN;
        let samples=t.array("markers").filter_map(|m|{
            let f=m.int("framenr") as i32;
            start=start.min(f);end=end.max(f);
            (m.int("flag")&1==0).then(||Sample{frame:f,pos:Vec2::from_array(m.floats("pos")),weight:value(weight,scene_frame(f),default)})
        }).collect::<Vec<_>>();
        (start<=end).then_some(Track{flags:t.int("flag"),samples,start,end,base:None})
    }).collect::<Vec<_>>();
    let mut order=tracks.iter().enumerate().filter_map(|(i,t)|{
        let [a,b]=t.adjacent(anchor);
        [a,b].into_iter().flatten().min_by_key(|p|p.frame.abs_diff(anchor)).map(|m|(i,m))
    }).collect::<Vec<_>>();
    order.sort_by_key(|(_,m)|m.frame.abs_diff(anchor));
    let mut previous=anchor;
    let mut raw=Offset{pivot:initial_pivot(&tracks,anchor),..Default::default()};
    for (i,m) in order {
        if previous!=m.frame {
            previous=m.frame;
            raw=average(&tracks,m.frame,aspect,rotation,scaling).unwrap_or(Offset{pivot:raw.pivot,..Default::default()});
        }
        let d=(m.pos-raw.pivot)*Vec2::new(aspect,1.);
        tracks[i].base=Some(Offset{shift:raw.shift-m.pos,angle:raw.angle-d.y.atan2(d.x),zoom:raw.zoom.exp()/(d.length()+SCALE_BIAS),..Default::default()});
    }
    let specs=[("tracking.stabilization.influence_location",0,"locinf"),
        ("tracking.stabilization.influence_rotation",0,"rotinf"),("tracking.stabilization.influence_scale",0,"scaleinf"),
        ("tracking.stabilization.target_pos",0,"target_pos"),("tracking.stabilization.target_pos",1,"target_pos"),
        ("tracking.stabilization.target_rot",0,"target_rot"),("tracking.stabilization.target_zoom",0,"scale")];
    let fields=specs.map(|(path,i,field)|{
        let default=if field=="target_pos"{stab.floats::<2>(field)[i as usize]}else{stab.float(field)};
        (channel(path,i), default)
    });
    let data=|raw:Offset, f:i32, base_scale:f32, autoscale:bool, animated:bool|{
        let time=scene_frame(if animated{f}else{frame});
        let [location,rotation,scale,x,y,target_rot,target_scale]=std::array::from_fn(|i|{
            let (curve,default)=fields[i];
            let fallback=if i==6{base_scale}else{default};
            if i==6 && !autoscale && flags&2!=0{base_scale}else{value(curve,time,fallback)}
        });
        let mut zoom=if scaling{(raw.zoom*scale).exp()}else{1.};
        if target_scale!=0.{zoom/=target_scale;}
        Offset{shift:(Vec2::new(x,y)-raw.shift*location)*size,pivot:raw.pivot*size,
               angle:target_rot-raw.angle*rotation,zoom:if zoom!=0.{zoom.recip()}else{0.}}
    };
    let (Some(raw),_)=measurements(&tracks,frame,aspect,rotation,scaling)else{return IDENTITY;};
    let scale=if flags&2==0{stab.float("scale")}else{
        let (low,high)=tracks.iter().filter(|t|t.flags&TRANSLATION!=0||rotation&&t.flags&ROTATION!=0)
            .fold((i32::MAX,i32::MIN),|(a,b),t|(a.min(t.start),b.max(t.end)));
        let mut animated=true;
        let mut scale=1_f32;
        for f in low..=high {
            let (r,exact)=measurements(&tracks,f,aspect,rotation,scaling);
            animated&=exact;
            if let Some(r)=r{scale=scale.max(scale_for_border(data(r,f,1.,true,animated),pixel_aspect,size));}
        }
        let max=stab.float("maxscale");
        if max>0.{scale.min(max)}else{scale}
    };
    let out=data(raw,frame,scale,false,false);
    let center=size*0.5;
    let offset=out.shift+out.pivot-center-Vec2::from_angle(out.angle).rotate(out.pivot-center)*out.zoom;
    [offset.x,offset.y,out.zoom,out.angle]
}
