use super::*;
use ba_blend::grease_pencil as gp;
use ba_core::dom::GpVectorGeometry;
use glam::{Vec2,Vec3};
use std::collections::HashSet;

#[derive(Clone,Copy)]
struct ScreenPoint {xy:Vec2,z:f32,r:f32}
struct StrokeNode {min:Vec2,max:Vec2,kind:StrokeNodeKind}
enum StrokeNodeKind {
    Leaf(std::ops::Range<usize>),
    Inner {left:usize,right:usize},
}
fn stroke_tree(nodes:&mut Vec<StrokeNode>,strokes:&mut [[ScreenPoint;2]],start:usize)->usize {
    let (mut min,mut max)=(Vec2::splat(f32::INFINITY),Vec2::splat(f32::NEG_INFINITY));
    for &[a,b] in strokes.iter() {
        let r=Vec2::splat(a.r.abs().max(b.r.abs()));
        min=min.min(a.xy.min(b.xy)-r);
        max=max.max(a.xy.max(b.xy)+r);
    }
    let kind=if strokes.len()<=8 {
        StrokeNodeKind::Leaf(start..start+strokes.len())
    }else{
        let extent=max-min;
        let axis=usize::from(extent.y>extent.x);
        let median=strokes.len()/2;
        strokes.select_nth_unstable_by(median,|a,b| {
            (a[0].xy[axis]+a[1].xy[axis]).total_cmp(&(b[0].xy[axis]+b[1].xy[axis]))
        });
        let (left,right)=strokes.split_at_mut(median);
        StrokeNodeKind::Inner {
            left:stroke_tree(nodes,left,start),
            right:stroke_tree(nodes,right,start+median),
        }
    };
    let i=nodes.len();
    nodes.push(StrokeNode{min,max,kind});
    i
}
pub(in crate::native_script_ops::ops::grease_draw) struct Depth {
    view:View,layer:Handle,selected:Option<HashSet<Handle>>,surfaces:bool,
    strokes:Vec<[ScreenPoint;2]>,
    nodes:Vec<StrokeNode>,
}
impl Depth {
    pub fn new(e:&NativeEngine,t:&Targets,view:View,surfaces:bool,strokes:bool,selected:bool)->Rna<Self> {
        let layer=t.member("view_layer").map_or_else(||e.view_layer(),Ok)?;
        let selected=if selected {Some(t.selected(e)?.into_iter().collect())} else {None};
        let mut pick=Self{view,layer,selected,surfaces,strokes:Vec::new(),nodes:Vec::new()};
        if !strokes {return Ok(pick);}
        let frame=e.value(t.scene(e)?)?.int("r.cfra") as i32;
        let mut warnings=Vec::new();
        for base in e.value(layer)?.list("object_bases") {
            if base.int("flag")&(1<<4)==0 {continue;}
            let Some(o)=base.follow("object").filter(|o|o.int("type")==30) else {continue;};
            let object=e.find(Kind::Object,o.id_name())?;
            if pick.selected.as_ref().is_some_and(|s|!s.contains(&object)) {continue;}
            let Some(data)=e.ptr(object,"data")? else {continue;};
            let slots=e.material_slots(object)?;
            let flags=|slots:&[Option<Handle>]|slots.iter().map(|h|h.and_then(|h|e.evaluated_value(h).ok()?.follow("gp_style")).map_or(0,|m|m.int("flag"))).collect::<Vec<_>>();
            let base_flags=flags(&slots);
            let mut add=|layer:Option<Handle>,model:Option<(glam::Mat4,&[i64])>,d:GpVectorGeometry<'_>|->Rna<()> {
                let mut node=layer.map(|l|e.evaluated_value(l)).transpose()?;
                for _ in 0..gp::MAX_RECORDS {
                    let Some(n)=node else {break;};
                    if n.int("base.flag")&1!=0 {return Ok(());}
                    node=n.follow("base.parent");
                }
                let (world,flags)=if let Some(model)=model {model}else{
                    (e.gp_layer_world(object,layer.ok_or_else(||ShimError::missing("Grease Pencil layer"))?)?,base_flags.as_slice())
                };
                let offsets=d.offsets()?;
                let pos=d.attr("position"); let radius=d.attr("radius");
                let mat=d.attr("material_index"); let cyclic=d.attr("cyclic"); let hide=d.attr("hide_stroke");
                for (i,span) in offsets.windows(2).enumerate() {
                    let get=|a:Option<ba_core::dom::GpVectorAttribute<'_>>|a.and_then(|a|a.int(i)).unwrap_or(0);
                    if get(hide)!=0 || flags.get(get(mat) as usize).is_some_and(|f|f&2!=0) {continue;}
                    let a=span[0];
                    let r=|j|radius.and_then(|r|r.float::<1>(j)).map_or(0.01,|v|v[0]);
                    let mut previous=None;
                    let mut first=None;
                    let start=pick.strokes.len();
                    let mut emit=|p:Vec3,r:f32| {
                        let p=world.transform_point3(p);
                        if let Some(q)=view.project_depth(p) {
                            let point=ScreenPoint{xy:q.truncate(),z:q.z,r:r/view.pixel(p).max(f32::EPSILON)};
                            if let Some(prev)=previous {pick.strokes.push([prev,point]);}
                            if first.is_none() {first=Some(point);}
                            previous=Some(point);
                            return;
                        }
                        previous=None;
                    };
                    if !d.sample(i,&offsets,|p,w|emit(p,w.iter().map(|&(j,w)|w*r(a+j)).sum())) {
                        for j in a..span[1] {emit(Vec3::from_array(pos.and_then(|p|p.float(j)).unwrap_or([0.;3])),r(j));}
                    }
                    if let (Some(p),Some(q))=(previous,first) && (get(cyclic)!=0 || pick.strokes.len()==start) {pick.strokes.push([p,q]);}
                }
                Ok(())
            };
            if e.gp_needs_evaluated_geometry(object,data)? {
                for d in e.gp_capture_evaluated(object,data,true,&mut warnings)? {
                    if let Some(node)=&d.node_layer {
                        if node.has_drawing {add(d.layer,Some((node.world,&flags(&node.slots))),GpVectorGeometry::Evaluated(&d))?;}
                    }else{add(d.layer,None,GpVectorGeometry::Evaluated(&d))?;}
                }
            } else {
                for layer in e.gp_nodes(data,None,gp::LAYER)? {
                    if let Some(key)=e.gp_frame_at(layer,frame)? && let Some(d)=e.gp_frame_drawing(layer,key)? {
                        add(Some(layer),None,GpVectorGeometry::Authored(e.evaluated_value(d)?))?;
                    }
                }
            }
        }
        if !pick.strokes.is_empty() {stroke_tree(&mut pick.nodes,&mut pick.strokes,0);}
        Ok(pick)
    }
    fn stroke_depth(&self,i:usize,p:Vec2,margin:f32,nearest:&mut f32) {
        let node=&self.nodes[i];
        let margin2=Vec2::splat(margin);
        if !p.cmpge(node.min-margin2).all() || !p.cmple(node.max+margin2).all() {return;}
        match &node.kind {
            StrokeNodeKind::Leaf(span)=>for &[a,b] in &self.strokes[span.clone()] {
                let delta=b.xy-a.xy;
                let length=delta.length_squared();
                let t=if length>0. {((p-a.xy).dot(delta)/length).clamp(0.,1.)}else{0.};
                if p.distance_squared(a.xy+t*delta)<=(a.r+(b.r-a.r)*t+margin).powi(2) {
                    *nearest=nearest.min(a.z+(b.z-a.z)*t);
                }
            },
            StrokeNodeKind::Inner{left,right}=>{
                self.stroke_depth(*left,p,margin,nearest);
                self.stroke_depth(*right,p,margin,nearest);
            },
        }
    }
    pub fn unproject(&self,p:Vec2,depth:f32)->Vec3 {
        self.view.unproject(p,depth)
    }
    pub fn sample(&self,e:&NativeEngine,p:Vec2,margin:i32)->Rna<Option<f32>> {
        let [x,y]=p.to_array().map(|v|v as i32);
        if x<0 || y<0 || x>=self.view.size.x as i32 || y>=self.view.size.y as i32 {return Ok(None);}
        let mut nearest=1.;
        if !self.nodes.is_empty() {self.stroke_depth(self.nodes.len()-1,p,margin as f32,&mut nearest);}
        if self.surfaces {
            for j in (y-margin).max(0)..=(y+margin).min(self.view.size.y as i32-1) {
                for i in (x-margin).max(0)..=(x+margin).min(self.view.size.x as i32-1) {
                    let q=Vec2::new(i as f32,j as f32);
                    let start=self.unproject(q,-1.);
                    let ray=self.unproject(q,1.)-start;
                    let hit=if let Some(selected)=&self.selected {
                        e.scene_ray_cast_layer_filtered(self.layer,start.to_array(),ray.to_array(),ray.length(),|o|selected.contains(&o))?
                    }else{
                        e.scene_ray_cast_layer_view(self.layer,self.view.view_visibility(),start.to_array(),ray.to_array(),ray.length())?
                    };
                    if let Some(hit)=hit {
                        let z=self.view.clip(Vec3::from_array(hit.position));
                        nearest=f32::min(nearest,z.z/z.w);
                    }
                }
            }
        }
        Ok((nearest<1.).then_some(nearest))
    }
}

pub(in crate::native_script_ops::ops::grease_draw) fn project_segment_depth(e:&NativeEngine,picker:&Depth,screen:&[Vec2],margin:i32,endpoints:bool)->Rna<Vec<f32>> {
    let mut depths=Vec::with_capacity(screen.len());
    for (i,&p) in screen.iter().enumerate() {
        let mut d=picker.sample(e,p,margin)?;
        if d.is_none() && i>0 {
            let q=screen[i-1];
            let n=q.distance(p).ceil() as usize;
            for j in 0..=n {
                if let Some(z)=picker.sample(e,p.lerp(q,j as f32/n.max(1) as f32),margin+1)? {
                    d=Some(d.map_or(z,|old|z.min(old)));
                }
            }
        }
        depths.push(d);
    }
    let Some(first)=depths.iter().position(Option::is_some) else {return Ok(vec![0.9998;screen.len()]);};
    let last=depths.iter().rposition(Option::is_some).unwrap();
    let mut out=vec![depths[first].unwrap();screen.len()];
    let mut prev=first;
    for i in first+1..=last {
        if let Some(z)=depths[i] && (!endpoints || i==last) {
            let a=out[prev];
            for (j,p) in out[prev+1..=i].iter_mut().enumerate() { *p=a+(z-a)*((j+1) as f32/(i-prev) as f32); }
            prev=i;
        }
    }
    out[last..].fill(depths[last].unwrap());
    Ok(out)
}
