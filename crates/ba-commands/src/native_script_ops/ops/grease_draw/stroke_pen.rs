use super::*;
use super::primitive::Placement;
use super::stroke::{encode,material,samples};
use ba_blend::grease_pencil::{self as gp,AttrType};
use glam::{Vec2, Vec3};

pub(super) fn poll(_: &NativeEngine,_:&Targets,_:&str)->bool{true}

pub(super) fn pen(e:&mut NativeEngine,k:&Kw,t:&Targets,reports:&mut Reports)->Rna<&'static str>{
    if !t.invoked(){return Ok("PASS_THROUGH");}
    let path=samples(k,t)?;
    let Some(first)=path.first() else{return Ok(CANCELLED);};
    let last=path.last().unwrap().mouse;
    let Ok((object,data))=active(e,t) else{return Ok(CANCELLED);};
    let active_layer=active_layer(e,t).ok();
    let flag=|name|operator_bool(k,name,false);
    let extrude=flag("extrude_point")?;let insert=flag("insert_point")?;let delete=flag("delete_point")?;
    let select=flag("select_point")?;let mv=flag("move_point")?;let move_seg=flag("move_segment")?;
    let event = t.member_value("event");
    let double_click = matches!(event.and_then(|e|e.get("value")).and_then(Value::as_str), Some("DOUBLE_CLICK"|"DBL_CLICK"));
    let cycle=double_click && flag("cycle_handle_type")?;
    let pixel_size=event.and_then(|e|e.get("pixel_size")).and_then(Value::as_f64)
        .filter(|v|v.is_finite()&&*v>0.).unwrap_or(1.) as f32;
    let point_limit=(22.5*pixel_size).powi(2);
    let edge_limit=(15.*pixel_size).powi(2);
    let handle_display=t.area_space(e).and_then(|(_,h)|e.value(h).ok())
        .map_or(0,|space|space.int("overlay.handle_display"));
    let extrude_only=extrude && !select && !move_seg && !mv;
    let kind=match choice(k,"extrude_handle","VECTOR",&["FREE","AUTO","VECTOR","ALIGN"])? {"FREE"=>0,"AUTO"=>1,"ALIGN"=>3,_=>2};
    let radius=k.get("size").and_then(Value::as_f64).unwrap_or(0.01).max(0.) as f32*0.5;
    let scene=t.scene(e)?;
    if settings(e, t)?.int("gpencil_selectmode_edit") != 0 {
        reports.push("Selection Mode must be Points".into());
        return Ok(CANCELLED);
    }
    let view=gesture::view(e,t)?;
    let current=frame(e,t)?;
    for layer in e.gp_nodes(data, None, gp::LAYER)? {
        if e.gp_layer_editable(layer)? {
            e.gp_auto_key_draw_at(data, layer, scene, current, true, false)?;
        }
    }
    let drawings=e.gp_edit_drawings(data,scene,"EDIT")?;
    let mut closest=None::<(f32,usize,usize,usize,[Vec3;3],Vec3,[u8;2],bool,Handle,Handle,usize)>;
    let mut segment=None::<(f32,usize,usize,usize,f32,[Vec3;4],Handle,Handle)>;
    let mut extrusions = Vec::with_capacity(drawings.len());
    let mut total = Vec2::ZERO;
    let mut count = 0;
    let slots=e.material_slots(object)?;
    let flags=slots.into_iter().map(|m|m.and_then(|m|e.value(m).ok()?.follow("gp_style")).map_or(0,|m|m.int("flag"))).collect::<Vec<_>>();
    for &(layer,d) in &drawings {
        let world=e.gp_layer_world(object,layer)?;
        let v=e.value(d)?;
        let offsets=e.gp_offsets(d)?;
        let previous_points=*offsets.last().unwrap_or(&0);
        let drawing_handle=d;
        let attr=|name|gp::attr(v,gp::GEOMETRY,name);
        let pos=attr("position");let left=attr("handle_left");let right=attr("handle_right");let cycle=attr("cyclic");
        let sel=attr(".selection");let types=attr("curve_type");let mat=attr("material_index");
        let htypes=[attr("handle_type_left"),attr("handle_type_right")];
        let hsel=[attr(".selection_handle_left"),attr(".selection_handle_right")];
        let resolution=attr("resolution");
        let mut ends = Vec::new();
        let mut projected = Vec::new();
        let ignore_materials = e.value(layer)?.int("base.flag") & (1 << 9) != 0;
        let points=|i|Vec3::from_array(pos.and_then(|a|a.float(i)).unwrap_or([0.;3]));
        let controls=|i| {
            let p=points(i);
            [Vec3::from_array(left.and_then(|a|a.float(i)).unwrap_or(p.to_array())),p,
            Vec3::from_array(right.and_then(|a|a.float(i)).unwrap_or(p.to_array()))]
        };
        for (c,w) in offsets.windows(2).enumerate(){
            let slot=mat.and_then(|a|a.int(c)).unwrap_or(0);
            if !ignore_materials && flags.get(slot as usize).is_some_and(|&f|f&6!=0){continue;}
            let bezier = types.and_then(|a|a.int(c)) == Some(2);
            let closed=cycle.and_then(|a|a.int(c)).is_some_and(|x|x!=0);
            let n=w[1]-w[0];
            if n == 0 { continue; }
            let is_selected = |a: Option<gp::Attribute<'_>>, i| a.and_then(|a| a.int(if a.domain == 4 { c } else { i })).unwrap_or(1) != 0;
            if extrude && (!closed || n == 1) {
                let endpoints = [w[0], w[1]-1];
                let chosen = endpoints.map(|i| is_selected(sel, i) || bezier && hsel.iter().any(|&a| is_selected(a, i)));
                let selected = [n > 1 && chosen[0], chosen[1]];
                if selected.into_iter().any(|x| x) {
                    ends.push((c, selected[0], selected[1]));
                    for (i, selected) in endpoints.into_iter().zip(selected) {
                        if !selected { continue; }
                        let p = view.project(world.transform_point3(points(i))).unwrap_or(Vec2::ZERO);
                        projected.push(p);
                        total += p;
                        count += 1;
                    }
                }
            }
            for i in w[0]..w[1] {
                let control=controls(i);
                let selected=is_selected(sel,i);
                for h in [1,0,2] {
                    let p=control[h];
                    if h!=1 && (!bezier || handle_display==2 || left.is_none()
                        || handle_display==0 && !(selected || hsel.iter().any(|&a|is_selected(a,i)))) {continue;}
                    if let Some(xy)=view.project_depth(world.transform_point3(p)){
                        let dist=xy.truncate().distance_squared(first.mouse);
                        if dist<=point_limit && closest.is_none_or(|(d,..)|dist<d) {
                            let kinds=htypes.map(|a|a.and_then(|a|a.int(i)).unwrap_or(2) as u8);
                            closest=Some((dist,c,i,h,control,xy,kinds,selected,d,layer,previous_points));
                        }
                    }
                }
                if (insert || move_seg) && (i+1<w[1] || closed){
                    let next=if i+1==w[1]{w[0]}else{i+1};
                    let next_control=controls(next);
                    let spline=if bezier { [control[1],control[2],next_control[0],next_control[1]] } else {
                        [control[1],control[1].lerp(next_control[1],1./3.),control[1].lerp(next_control[1],2./3.),next_control[1]]
                    };
                    let vector=htypes[1].and_then(|a|a.int(i))==Some(2) && htypes[0].and_then(|a|a.int(next))==Some(2);
                    let steps=if bezier && !vector {resolution.and_then(|a|a.int(c)).unwrap_or(12).max(1) as usize} else {1};
                    let mut prev=view.project(world.transform_point3(spline[0]));
                    for step in 1..=steps {
                        let at=step as f32/steps as f32;
                        let (_,v,_)=split(spline,at);
                        let xy=view.project(world.transform_point3(v));
                        if let (Some(x),Some(y))=(prev,xy){
                            let z=y-x;let len=z.length_squared();
                            if len>0. {
                                let f=((first.mouse-x).dot(z)/len).clamp(0.,1.);
                                let d=(x+z*f).distance_squared(first.mouse);
                                if d<=edge_limit && segment.is_none_or(|(best,..)|d<best){segment=Some((d,c,i,next,(step as f32-1.+f)/steps as f32,spline,drawing_handle,layer));}
                            }
                        }
                        prev=xy;
                    }
                }
            }
        }
        extrusions.push((layer,d,ends,projected));
    }
    if extrude_only {closest=None;segment=None;}
    if let (Some(point),Some(edge)) = (&closest,&segment) {
        if point.0 >= edge_limit * 0.49 && edge.0 < point.0 * 0.1 { closest = None; }
        else { segment = None; }
    }
    let extend=flag("extend")?;let deselect=flag("deselect")?;let toggle=flag("toggle")?;
    let update_selection=|e:&mut NativeEngine,d:Handle,point:usize,n:usize,selected:bool|->Rna<()> {
        if flag("select_passthrough")? && selected{return Ok(());}
        e.gp_set_drawing_selection_domain(d,false)?;
        let value=if toggle{!selected}else{!deselect};
        let mut changes=if extend||toggle||deselect{Vec::new()}else{(0..n).filter(|&i|i!=point).map(|i|(i,[0])).collect()};
        changes.push((point,[u8::from(value)]));
        for name in [".selection",".selection_handle_left",".selection_handle_right"]{
            e.gp_patch_sample_bytes(d,name,AttrType(0),1,&changes)?;
        }
        Ok(())
    };
    if let Some((_,c,i,h,control,xy,kinds,selected,d,layer,previous_points))=closest {
        if delete{e.gp_pen_topology(d,c,i,None)?;e.gp_pen_update_handles(d,c)?;return Ok(FINISHED);}
        if cycle && gp::attr(e.value(d)?, gp::GEOMETRY, "curve_type").and_then(|a| a.int(c)) == Some(2) {
            let kind=(kinds[1]+1)%4;
            e.gp_patch_sample_bytes(d,"handle_type_left",AttrType(1),2,&[(i,[kind])])?;
            e.gp_patch_sample_bytes(d,"handle_type_right",AttrType(1),2,&[(i,[kind])])?;
            e.gp_pen_update_handles(d,c)?;
        }
        if !double_click {
            for &(_,drawing) in &drawings {
                e.gp_pen_selection(drawing,if drawing==d && select {
                    Some((i,std::array::from_fn(|side|side==[1,0,2][h])))
                } else {None})?;
            }
        } else if select {
            update_selection(e,d,i,previous_points,selected)?;
        }
        if mv && (double_click || select) && last!=first.mouse {
            let inv=e.gp_layer_world(object,layer)?.inverse();
            let delta=inv.transform_vector3(view.unproject(last,xy.z)-view.unproject(first.mouse,xy.z));
            for (j,name) in ["handle_left","position","handle_right"].into_iter().enumerate(){
                if h==1 || h==j {e.gp_patch_samples::<3,12>(d,name,AttrType(7),false,[0.;3],&[(i,(control[j]+delta).to_array())])?;}
            }
            if h!=1{
                let side=h/2;
                let name=["handle_type_left","handle_type_right"][side];
                if kinds[side]==1 || kinds[side]==2 {e.gp_patch_sample_bytes(d,name,AttrType(1),2,&[(i,[0])])?;}
                let other=1-side;
                if kinds[other]==3{
                    let p=control[1];
                    let direction=(control[h]+delta-p).normalize_or_zero();
                    let opposite=p-direction*control[other*2].distance(p);
                    let name=["handle_left","handle_right"][other];
                    e.gp_patch_samples::<3,12>(d,name,AttrType(7),false,[0.;3],&[(i,opposite.to_array())])?;
                }
            }
            e.gp_pen_update_handles(d,c)?;
        }
        return Ok(FINISHED);
    }
    if let Some((_,c,i,j,f,spline,d,layer))=segment {
        if insert && !move_seg {
            let bezier = gp::attr(e.value(d)?, gp::GEOMETRY, "curve_type").and_then(|a| a.int(c)) == Some(2);
            let ([left_a,left_b],p,[right_a,right_b])=split(spline,f);
            let at=i+1;
            e.gp_pen_topology(d,c,at,Some(i))?;
            let p = if bezier { p } else { spline[0].lerp(spline[3],f) };
            e.gp_patch_samples::<3,12>(d,"position",AttrType(7),false,[0.;3],&[(at,p.to_array())])?;
            if bezier {
                let next=if j>i {j+1}else{j};
                e.gp_patch_samples::<3,12>(d,"handle_left",AttrType(7),false,[0.;3],&[(at,left_b.to_array()),(next,right_b.to_array())])?;
                e.gp_patch_samples::<3,12>(d,"handle_right",AttrType(7),false,[0.;3],&[(i,left_a.to_array()),(at,right_a.to_array())])?;
                e.gp_patch_sample_bytes(d,"handle_type_left",AttrType(1),2,&[(at,[3]),(next,[0])])?;
                e.gp_patch_sample_bytes(d,"handle_type_right",AttrType(1),2,&[(i,[0]),(at,[3])])?;
                e.gp_pen_update_handles(d,c)?;
            }
            e.gp_pen_selection(d,Some((at,[true;3])))?;
            return Ok(FINISHED);
        }
        if move_seg {
            let world=e.gp_layer_world(object,layer)?;
            let Some(z)=view.project_depth(world.transform_point3(spline[0])).map(|v|v.z) else{return Ok(CANCELLED);};
            let p=world.inverse().transform_point3(view.unproject(last,z));
            let u: f32=1.-f;
            let denom=3.*u*f;
            if denom==0.{return Ok(CANCELLED);}
            let axis=spline[1]-spline[2];
            let right=(p-spline[0]*u.powi(3)-spline[3]*f.powi(3))/denom+axis*f;
            let left=right-axis;
            e.gp_patch_samples::<3,12>(d,"handle_left",AttrType(7),false,[0.;3],&[(j,left.to_array())])?;
            e.gp_patch_samples::<3,12>(d,"handle_right",AttrType(7),false,[0.;3],&[(i,right.to_array())])?;
            let value=e.value(d)?;
            let aligned=|name,point|gp::attr(value,gp::GEOMETRY,name).and_then(|a|a.int(point))==Some(3);
            let lt=aligned("handle_type_left",i);
            let rt=aligned("handle_type_right",j);
            for (name,primary,other,reset) in [("handle_type_left",j,i,lt),("handle_type_right",i,j,rt)]{
                let patches=[(primary,[0]),(other,[0])];
                e.gp_patch_sample_bytes(d,name,AttrType(1),2,&patches[..1+usize::from(reset)])?;
            }
            e.gp_pen_update_handles(d,c)?;
            return Ok(FINISHED);
        }
    }
    if extrude {
        if count > 0 {
            let center = total / count as f32;
            for (layer,d,ends,projected) in extrusions {
                if ends.is_empty() {
                    e.gp_pen_selection(d, None)?;
                    continue;
                }
                let world=e.gp_layer_world(object,layer)?;
                let place=Placement::new(view,world,e.value(scene)?,settings(e,t)?,false)?;
                let points=e.gp_pen_extrude_topology(d,&ends)?;
                let mut positions = Vec::with_capacity(points.len());
                let mut left = Vec::new();
                let mut right = Vec::new();
                let mut left_kind = Vec::new();
                let mut right_kind = Vec::new();
                for ((_,start,i),old) in points.into_iter().zip(projected) {
                    let screen = old - center + first.mouse;
                    let pos = place.at(screen)?;
                    positions.push((i,pos.to_array()));
                    let dragging = last != first.mouse;
                    let target = if dragging { place.at(screen + last - first.mouse)? } else { pos };
                    let handle_kind = if dragging {3} else {kind};
                    let opposite = if dragging { 2. * pos - target } else { pos };
                    let (l,r) = if start {(target,opposite)} else {(opposite,target)};
                    left.push((i,l.to_array()));
                    right.push((i,r.to_array()));
                    left_kind.push((i,[handle_kind]));
                    right_kind.push((i,[handle_kind]));
                }
                let radius_rows: Vec<_> = positions.iter().map(|&(i,_)| (i,[radius])).collect();
                for (name,rows) in [("position",&positions),("handle_left",&left),("handle_right",&right)] {
                    if !rows.is_empty() { e.gp_patch_samples::<3,12>(d,name,AttrType(7),false,[0.;3],rows)?; }
                }
                e.gp_patch_samples::<1,4>(d,"radius",AttrType(5),false,[0.01],&radius_rows)?;
                for (name,rows) in [("handle_type_left",&left_kind),("handle_type_right",&right_kind)] {
                    if !rows.is_empty() { e.gp_patch_sample_bytes(d,name,AttrType(1),0,rows)?; }
                }
                for (c,..) in ends { e.gp_pen_update_handles(d,c)?; }
            }
            return Ok(FINISHED);
        }
        for &(_,d) in &drawings { e.gp_pen_selection(d, None)?; }
        let Some(layer)=active_layer else{return Ok(CANCELLED);};
        if !e.gp_layer_editable(layer)?{return Ok(CANCELLED);}
        let world=e.gp_layer_world(object,layer)?;
        let place=Placement::new(view,world,e.value(scene)?,settings(e,t)?,false)?;
        let diameter_point=place.at_depth(e,None,first.mouse)?;
        let target=place.at_depth(e,None,last)?;
        let delta=target-diameter_point;
        let left=diameter_point-delta;let right=diameter_point+delta;
        {
            let Some(d)=e.gp_auto_key_draw_at(data,layer,scene,current,false,false)? else{return Ok(CANCELLED);};
            let previous_points=*e.gp_offsets(d)?.last().unwrap_or(&0);
            let Some((material,_))=material(e,object,None,reports)? else{return Ok(CANCELLED);};
            let p=|name,ty,bytes|(name,AttrType(ty),0,1,bytes);
            let c=|name,ty,bytes|(name,AttrType(ty),4,1,bytes);
            e.gp_insert_stroke_columns(d,1,false,&[p("position",7,encode(diameter_point.to_array())),p("radius",5,encode([radius])),
                p("handle_left",7,encode(left.to_array())),p("handle_right",7,encode(right.to_array())),p("handle_type_left",1,vec![kind]),
                p("handle_type_right",1,vec![kind]),c("curve_type",1,vec![2]),c("material_index",3,material.to_le_bytes().to_vec()),
                p("opacity",5,encode([1.])),c("fill_opacity",5,encode([1.])),c("u_scale",5,encode([1.]))])?;
            update_selection(e,d,previous_points,previous_points+1,false)?;
        }
        return Ok(FINISHED);
    }
    if flag("deselect_all")? && select {
        for (_,d) in drawings {
            let size=*e.gp_offsets(d)?.last().unwrap_or(&0);
            if size==0{continue;}
            e.gp_set_drawing_selection_domain(d,false)?;
            let points=(0..size).map(|i|(i,[0])).collect::<Vec<_>>();
            for name in [".selection",".selection_handle_left",".selection_handle_right"]{e.gp_patch_sample_bytes(d,name,AttrType(0),1,&points)?;}
        }
        return Ok(FINISHED);
    }
    Ok(CANCELLED)
}

fn split([a,b,c,d]:[Vec3;4],t:f32)->([Vec3;2],Vec3,[Vec3;2]) {
    let a0=a.lerp(b,t);let b0=b.lerp(c,t);let c0=c.lerp(d,t);
    let a1=a0.lerp(b0,t);let b1=b0.lerp(c0,t);
    ([a0,a1],a1.lerp(b1,t),[b1,c0])
}
