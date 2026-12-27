use super::*;
use super::{modal::{event,phase,vector},navigation};
use super::super::viewport::Viewport;
use ba_core::dom::screen_session::{ScreenModal,ScreenModalData as Data,ScreenSampleBinding as Binding};
use glam::Vec3;

fn target(e:&NativeEngine,k:&Map<String,Value>,t:&Targets,depth:bool)->Rna<Option<(Handle,String)>> {
    if let Some(path)=k.get("prop_data_path").and_then(Value::as_str).filter(|p|!p.is_empty()) {
        let mut key=Map::new();
        key.insert("data_path".into(),Value::String(path.to_owned()));
        return Ok(super::super::wm_context::property(e,t,&key)?.map(|(h,p)|(h,p.to_owned())));
    }
    if let Some((h,path,_))=super::buttons::button(t) {return Ok(Some((h,path.to_owned())));}
    if depth && navigation::camera_poll(e,t,"") && let Some(space)=navigation::space(e,t)
        && let Some(camera)=e.ptr(space,"camera")? && let Some(data)=e.ptr(camera,"data")? {
        return Ok(Some((data,"dof.focus_distance".into())));
    }
    Ok(None)
}
pub(super) fn regular_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {super::ui::window_poll(e,t,mode)}
fn picking(e:&NativeEngine,t:&Targets,id:&str)->bool {
    t.region.is_some_and(|r|e.screen_modal(r).is_some_and(|m|m.operator==id))
}
pub(super) fn binding_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    super::buttons::button(t).is_some_and(|(h,p,_)|e.operator_path_is_pointer(h,p))
        || picking(e,t,"ui.eyedropper_id")
}
pub(super) fn bone_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    picking(e,t,"ui.eyedropper_bone") || regular_poll(e,t,mode)
        && super::buttons::button(t).is_some_and(|(h,prop,_)|bone_search(e,t,h,prop).is_some())
}
pub(super) fn driver_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    picking(e,t,"ui.eyedropper_driver") || regular_poll(e,t,mode)
        && super::buttons::button(t).is_some_and(|(h,p,_)|e.operator_path_get(h,p).is_ok_and(|v|{
            let numeric=|v:&Value|v.is_number()||v.is_boolean();
            numeric(&v)||v.as_array().is_some_and(|a|!a.is_empty()&&a.iter().all(numeric))
        }))
}
fn bone_search(e:&NativeEngine,t:&Targets,h:Handle,path:&str)->Option<Handle> {
    t.member("button_search_pointer").or_else(|| (path=="subtarget").then(||e.ptr(h,"target").ok().flatten()).flatten())
}
pub(super) fn ramp_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    picking(e,t,"ui.eyedropper_colorramp") || picking(e,t,"ui.eyedropper_colorramp_point")
        || ramp_node(t).is_some_and(|n|e.read_color_ramp(n).is_ok())
}
fn ramp_node(t:&Targets)->Option<Handle> {
    t.member("color_ramp_node").or_else(||t.member("active_node"))
}

pub(super) fn sample<const KIND:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let id=["ui.eyedropper_color","ui.eyedropper_depth","ui.eyedropper_id","ui.eyedropper_bone","ui.eyedropper_driver"][KIND as usize];
    let fail=if KIND==0||KIND==1&&t.invoked() {"PASS_THROUGH"}else{CANCELLED};
    let empty=Value::Null;
    let event=event(t).unwrap_or(&empty);
    if !t.invoked() && event.is_null() {
        let Some((h,path))=target(e,k,t,KIND==1)? else {return Ok(fail);};
        let valid=match KIND {
            0=>e.operator_path_get(h,&path).is_ok_and(|v|v.as_array().is_some_and(|a|(3..=4).contains(&a.len()))),
            1=>e.operator_path_get(h,&path).is_ok_and(|v|v.is_number()),
            2=>e.operator_path_is_pointer(h,&path),
            3=>bone_search(e,t,h,&path).is_some(),
            _=>driver_poll(e,t,""),
        };
        return Ok(if valid {FINISHED}else{fail});
    }
    let pixel=event_point(t,false).unwrap_or_default().to_array();
    let Some(region)=t.region else {return Ok(CANCELLED);};
    let continuing=e.screen_modal(region).filter(|s|s.operator==id).cloned();
    let mut state=if let Some(state)=continuing {state}else{
        if e.screen_modal(region).is_some() {return Ok(fail);}
        let Some((handle,path))=target(e,k,t,KIND==1)? else {return Ok(fail);};
        let original=if KIND<=1 {e.operator_path_get(handle,&path)?}else{Value::Null};
        if KIND==0 && !original.as_array().is_some_and(|a|(3..=4).contains(&a.len())) {return Ok(fail);}
        if KIND==1 && !original.is_number() {return Ok(fail);}
        let binding=match KIND {
            3=>{
                let Some(search)=bone_search(e,t,handle,&path) else {return Ok(fail);};
                Binding::Bone {search,target_type:t.member_value("button_search_type").and_then(Value::as_str).map(str::to_owned)}
            }
            4=>{
                let mapping=choice(k,"mapping_type","SINGLE_MANY",&["SINGLE_MANY","DIRECT","MATCH","NONE_ALL","NONE_SINGLE"])?;
                Binding::Driver {component:super::buttons::button(t).map_or(-1,|(_,_,i)|i),mapping:mapping.to_owned()}
            }
            _=>Binding::Property,
        };
        if t.invoked() {e.editor_undo_ensure_baseline()?;}
        ScreenModal {operator:id,initial_pixel:pixel,pixel,data:Data::Sample {target:handle,path,original,binding,sum:[0.;4],count:0}}
    };
    let Data::Sample {target:handle,path,original,binding,sum,count}=&mut state.data else {return Ok(CANCELLED);};
    if phase(t)=="CANCEL" {
        if KIND<=1&&*count>0 {e.operator_path_set(*handle,path,original.clone())?;}
        e.screen_set_modal(region,None);
        return Ok(CANCELLED);
    }
    let confirm=phase(t)=="CONFIRM"||!t.invoked();
    if KIND<=1 {
        let sample=if KIND==0 {vector::<4>(event,"color").map(|p|p.map(f64::from))}else{
            let mut distance=event.get("depth").and_then(Value::as_f64).filter(|d|*d>=0.);
            if distance.is_none() && event_point(t,false).is_some() && let Ok(view)=Viewport::from_context(e,t)
                && let Some(hit)=super::selection::ray(e,t,&view,Vec2::from_array(pixel))? {
                distance=Some(f64::from(-view.view.transform_point3(Vec3::from_array(hit.position)).z));
            }
            distance.map(|d|[d,0.,0.,0.])
        };
        if let Some(sample)=sample {
            if event.get("reset").and_then(Value::as_bool)==Some(true) {*sum=[0.;4];*count=0;}
            for (dst,n) in sum.iter_mut().zip(sample) {*dst+=n;}
            *count+=1;
            let average=sum.map(|v|v/(*count as f64));
            let next=if KIND==0 {
                let mut values=original.as_array().expect("color array was checked").clone();
                for (dst,src) in values.iter_mut().take(3).zip(average) {*dst=json!(src);}
                Value::Array(values)
            }else{json!(average[0])};
            e.operator_path_set(*handle,path,next)?;
        }
        if confirm {
            let result=if *count>0 {FINISHED}else{CANCELLED};
            e.screen_set_modal(region,None);
            if t.invoked()&&result==FINISHED {e.editor_undo_push()?;}
            return Ok(result);
        }
    }else if confirm {
        let result=match KIND {
            2=>{
                if let Some(sampled)=t.member("sampled_id") {
                    e.operator_path_set_pointer(*handle,path,sampled)?;
                    FINISHED
                }else{CANCELLED}
            }
            3=>{
                use super::super::rig_library::{eyedropper::apply_bone,pick_bone};
                let Binding::Bone {search,target_type}=binding else {return Ok(CANCELLED);};
                let pose=t.active(e).and_then(|h|e.value(h).ok()).is_some_and(|v|v.int("mode")&64!=0);
                let sample=t.member("sampled_bone").map_or_else(||pick_bone(e,t,pose,false),|h|Ok(Some(h)))?;
                if let Some(sample)=sample {apply_bone(e,*handle,path,*search,target_type.as_deref(),sample,reports)?}else{CANCELLED}
            }
            _=>{
                let Binding::Driver {component,mapping}=binding else {return Ok(CANCELLED);};
                let read=|ptr:&str,prop:&str,index:&str|t.member(ptr).zip(t.member_value(prop)
                    .and_then(|v|v.as_str().or_else(||v.get("identifier").and_then(Value::as_str))))
                    .map(|(source,path)|(source,path,t.member_value(index).and_then(Value::as_i64)
                        .and_then(|i|i.try_into().ok()).unwrap_or(-1)));
                let sampled=read("sampled_pointer","sampled_prop","sampled_array_index")
                    .or_else(||read("target_button_pointer","target_button_prop","target_button_prop_array_index"));
                super::super::rig_library::eyedropper::apply_driver(e,*handle,path,*component,mapping,sampled)?
            }
        };
        e.screen_set_modal(region,None);
        if t.invoked()&&result==FINISHED {e.editor_undo_push()?;}
        return Ok(result);
    }
    state.pixel=pixel;
    e.screen_set_modal(region,Some(state));
    Ok("RUNNING_MODAL")
}

const GREASE_SAMPLE:&str="ui.eyedropper_grease_pencil_color";
pub(super) fn grease_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    picking(e,t,GREASE_SAMPLE) || regular_poll(e,t,mode)
        && t.active(e).and_then(|h|e.value(h).ok()).is_some_and(|v|v.int("type")==30)
}

fn grease_material(e:&mut NativeEngine,object:Handle,material:u8,color:[f32;3])->Rna<()> {
    let data=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("Grease Pencil data"))?;
    for (i,slot) in e.material_slots(object)?.into_iter().enumerate() {
        let Some(slot)=slot else {continue;};
        let r=e.value(slot)?;
        let Some(style)=r.follow("gp_style") else {continue;};
        let matched=|prop|style.floats::<3>(prop).into_iter().zip(color).all(|(a,b)|(a-b).abs()<0.01);
        if (material==1||matched("stroke_rgba"))&&(material==0||matched("fill_rgba")) {
            return e.gp_object_material_slot(object,i);
        }
    }
    let m=e.create(Kind::Material,"Material")?;
    e.gp_material_init(m)?;
    let style=e.gp_ptr_get(m,"grease_pencil")?.ok_or_else(||ShimError::missing("Grease Pencil material style"))?;
    let [r,g,b]=color;
    let rgba=[r,g,b,1.];
    let zero=[0.;4];
    e.gp_set(style,"color",&json!(if material==1 {zero}else{rgba}))?;
    e.gp_set(style,"fill_color",&json!(if material==0 {zero}else{rgba}))?;
    e.gp_append_object_materials(object,data,&[m],true)
}

pub(super) fn grease(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let empty=Value::Null;
    let event=event(t).unwrap_or(&empty);
    if event.is_null()&&!t.invoked() {return Ok(FINISHED);}
    let Some(region)=t.region else {return Ok("PASS_THROUGH");};
    let pixel=event_point(t,false).unwrap_or_default().to_array();
    let mut state=if let Some(state)=e.screen_modal(region).filter(|s|s.operator==GREASE_SAMPLE).cloned() {state}else{
        if e.screen_modal(region).is_some() {return Ok(CANCELLED);}
        let Some(object)=t.active(e) else {return Ok(CANCELLED);};
        let mode=match choice(k,"mode","MATERIAL",&["MATERIAL","PALETTE","BRUSH"])? {"BRUSH"=>2,"PALETTE"=>1,_=>0};
        let material=match choice(k,"material_mode","STROKE",&["STROKE","FILL","BOTH"])? {"BOTH"=>2,"FILL"=>1,_=>0};
        ScreenModal {operator:GREASE_SAMPLE,initial_pixel:pixel,pixel,data:Data::GreaseSample {object,mode,material,sum:[0.;3],count:0}}
    };
    let Data::GreaseSample {object,mode,material,sum,count}=&mut state.data else {return Ok(CANCELLED);};
    if phase(t)=="CANCEL" {e.screen_set_modal(region,None);return Ok(CANCELLED);}
    if let Some(color)=vector::<4>(event,"color") {
        if event.get("reset").and_then(Value::as_bool)==Some(true) {*sum=[0.;3];*count=0;}
        for (dst,src) in sum.iter_mut().zip(color) {*dst+=f64::from(src);}
        *count+=1;
    }
    if phase(t)=="CONFIRM" || !t.invoked() {
        if *count==0 {e.screen_set_modal(region,None);return Ok(CANCELLED);}
        let color=sum.map(|x|(x/(*count as f64)) as f32);
        let modifier=|key|event.get(key).and_then(Value::as_bool)==Some(true);
        let material=match (modifier("ctrl"),modifier("shift")) {(true,true)=>2,(false,true)=>1,(true,false)=>0,_=>*material};
        let scene=t.scene(e)?;
        match *mode {
            0=>grease_material(e,*object,material,color)?,
            1=>e.grease_sample_palette(scene,color)?,
            _=>if let Some(brush)=t.member("brush").or(e.paint_context_brush(scene,"gp_paint")?) {
                e.grease_sample_brush_color(scene,brush,color)?;
            },
        }
        e.screen_set_modal(region,None);
        return Ok(FINISHED);
    }
    state.pixel=pixel;
    e.screen_set_modal(region,Some(state));
    Ok("RUNNING_MODAL")
}

fn ramp_stops(colors:&[[f32;4]])->Vec<(f32,[f32;4])> {
    use std::collections::BinaryHeap;
    let n=colors.len();
    if n==0 {return vec![(0.,[0.,0.,0.,1.])];}
    if n==1 {return vec![(0.,colors[0])];}
    let step=(n as f32-1.).recip();
    let pos=|i|i as f32*step;
    #[derive(PartialEq)]
    struct Removal {cost:f32,index:usize,left:usize,right:usize}
    impl Eq for Removal {}
    impl PartialOrd for Removal {fn partial_cmp(&self,other:&Self)->Option<std::cmp::Ordering>{Some(self.cmp(other))}}
    impl Ord for Removal {
        fn cmp(&self,other:&Self)->std::cmp::Ordering{
            other.cost.total_cmp(&self.cost).then_with(||other.index.cmp(&self.index))
                .then_with(||self.left.cmp(&other.left)).then_with(||self.right.cmp(&other.right))
        }
    }
    let removal=|left:usize,index:usize,right:usize|{
        let xpc=pos(left)-pos(index);
        let xnc=pos(right)-pos(index);
        let cost=(0..4).map(|i|((colors[index][i]-colors[right][i])*xpc
            +(colors[left][i]-colors[index][i])*xnc).abs()).sum();
        Removal {cost,index,left,right}
    };
    let mut neighbors:Vec<_>=(0..n).map(|i|[i.saturating_sub(1),i+1]).collect();
    let mut queue=BinaryHeap::from((1..n-1).map(|i|removal(i-1,i,i+1)).collect::<Vec<_>>());
    let mut count=n;
    while let Some(Removal {cost,index,left,right})=queue.pop() {
        if count<32&&cost>(1./255.+1e-6) {break;}
        if neighbors[index]!=[left,right] {continue;}
        neighbors[index]=[n,n];
        neighbors[left][1]=right;
        neighbors[right][0]=left;
        if left!=0 {queue.push(removal(neighbors[left][0],left,right));}
        if right!=n-1 {queue.push(removal(left,right,neighbors[right][1]));}
        count-=1;
    }
    let mut stops=Vec::with_capacity(count);
    let mut i=0;
    while i<n {
        let [left,right]=neighbors[i];
        let mut rgba=colors[i];
        let mut total=1.;
        let mut add=|other:usize,steps:usize|{
            let x=1.-i.abs_diff(other) as f32/steps as f32;
            let weight=(-4.5*x*x).exp()/(std::f32::consts::TAU.sqrt()*1.6);
            for (dst,src) in rgba.iter_mut().zip(colors[other]) {*dst+=src*weight;}
            total+=weight;
        };
        if i!=0 {for j in (left+1..i).rev() {add(j,i-left);}}
        if right<n {for j in i+1..right {add(j,right-i);}}
        stops.push((pos(i),rgba.map(|x|x/total)));
        i=right;
    }
    stops
}

pub(super) fn ramp<const POINT:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let id=if POINT {"ui.eyedropper_colorramp_point"}else{"ui.eyedropper_colorramp"};
    let empty=Value::Null;
    let event=event(t).unwrap_or(&empty);
    if !t.invoked()&&event.is_null() {return Ok(FINISHED);}
    let Some(region)=t.region else {return Ok(CANCELLED);};
    let pixel=event_point(t,false).unwrap_or_default().to_array();
    let mut state=if let Some(state)=e.screen_modal(region).filter(|s|s.operator==id).cloned() {state}else{
        if e.screen_modal(region).is_some() {return Ok(CANCELLED);}
        let Some(node)=ramp_node(t) else {return Ok(CANCELLED);};
        let (_,_,_,original)=e.read_color_ramp(node)?;
        if t.invoked() {e.editor_undo_ensure_baseline()?;}
        ScreenModal {operator:id,initial_pixel:pixel,pixel,data:Data::RampSample {node,original,samples:Vec::new(),applied:false}}
    };
    let Data::RampSample {node,original,samples,applied}=&mut state.data else {return Ok(CANCELLED);};
    let (interp,mode,hue,_)=e.read_color_ramp(*node)?;
    let pressed=|key|event.get(key).and_then(Value::as_bool)==Some(true);
    if phase(t)=="CANCEL" || POINT&&pressed("reset") {
        if *applied {e.set_color_ramp_full(*node,&interp,&mode,&hue,original)?;*applied=false;}
        if phase(t)=="CANCEL" {e.screen_set_modal(region,None);return Ok(CANCELLED);}
        samples.clear();
        e.screen_set_modal(region,Some(state));
        return Ok("RUNNING_MODAL");
    }
    let mut edited=false;
    if POINT&&pressed("remove_last") {edited=samples.pop().is_some();}
    if !POINT {
        if let Some(rows)=event.get("colors").and_then(Value::as_array) {
            samples.reserve(rows.len());
            for row in rows {
                let rgba:[f32;4]=serde::Deserialize::deserialize(row).map_err(|_|ShimError::value("invalid color-ramp sample"))?;
                if !rgba.iter().all(|v|v.is_finite()) {return Err(ShimError::value("invalid color-ramp sample"));}
                samples.push([rgba[0],rgba[1],rgba[2],1.]);
            }
            edited|=!rows.is_empty();
        }
    }
    if let Some([r,g,b,_])=vector::<4>(event,"color") {
        if !t.invoked()&&POINT {
            let pos=event.get("position").and_then(Value::as_f64).unwrap_or(0.5).clamp(0.,1.) as f32;
            if original.len()>=32 {return Ok(CANCELLED);}
            original.push((pos,[r,g,b,1.]));
            original.sort_by(|a,b|a.0.total_cmp(&b.0));
            e.set_color_ramp_full(*node,&interp,&mode,&hue,original)?;
            return Ok(FINISHED);
        }
        samples.push([r,g,b,1.]);
        edited=true;
    }
    let done=phase(t)=="CONFIRM"||!t.invoked()||POINT&&samples.len()>=32;
    if edited {
        if samples.is_empty() {
            e.set_color_ramp_full(*node,&interp,&mode,&hue,original)?;
            *applied=false;
        }else{
            let stops=ramp_stops(samples);
            e.set_color_ramp_full(*node,&interp,&mode,&hue,&stops)?;
            *applied=true;
        }
    }
    if done && !*applied {e.screen_set_modal(region,None);return Ok(CANCELLED);}
    state.pixel=pixel;
    e.screen_set_modal(region,(!done).then_some(state));
    if done&&t.invoked() {e.editor_undo_push()?;}
    Ok(if done {FINISHED}else{"RUNNING_MODAL"})
}
