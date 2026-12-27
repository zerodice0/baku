use super::*;
use super::brush_input::Curve;
use super::primitive::unified;
use super::stroke::samples;
use ba_blend::grease_pencil::{self as gp,AttrType};
use glam::{Vec2,Vec3};
use std::collections::{BTreeMap,BTreeSet};

pub(super) fn sculpt_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    mode=="SCULPT_GREASE_PENCIL" && editable(e,t,mode) && paint(e,t,"gp_sculptpaint").is_some()
}
pub(super) fn sculpt(e:&mut NativeEngine,k:&Kw,t:&Targets,r:&mut Reports)->Rna<&'static str>{effect(e,k,t,r,1,"gp_sculptpaint")}
pub(super) fn vertex_stroke(e:&mut NativeEngine,k:&Kw,t:&Targets,r:&mut Reports)->Rna<&'static str>{effect(e,k,t,r,2,"gp_vertexpaint")}
pub(super) fn weight_stroke(e:&mut NativeEngine,k:&Kw,t:&Targets,r:&mut Reports)->Rna<&'static str>{effect(e,k,t,r,3,"gp_weightpaint")}

pub(super) fn effect(e:&mut NativeEngine,k:&Kw,t:&Targets,reports:&mut Reports,family:u8,paint_name:&str)->Rna<&'static str> {
    if family<=3 && !t.invoked() && !k.contains_key("stroke") {return Ok("PASS_THROUGH");}
    let path=samples(k,t)?;
    if path.is_empty(){return Ok(if t.invoked(){CANCELLED}else{FINISHED});}
    let (object,data)=active(e,t)?;
    let scene=t.scene(e)?;
    let Some(brush_h)=super::super::sculpt_paint::brush_assets::ensure_active(e,t)? else{return Ok(CANCELLED);};
    let Some(p)=paint(e,t,paint_name) else{return Ok(CANCELLED);};
    let mut b=e.value(brush_h)?;
    if family==4 && b.int("gpencil_brush_type")!=2 {
        let name=p.list("tool_brush_bindings.active_brush_per_brush_type").find(|v|v.string("name")=="ERASE")
            .and_then(|v|v.follow("brush_asset_reference")).map_or("Eraser Hard",|v|{
                v.string("relative_asset_identifier").rsplit(['/', '\\']).next().unwrap_or("Eraser Hard")
            });
        if let Ok(handle)=e.find(Kind::Brush,name){b=e.value(handle)?;}
    }
    let mode=choice(k,"mode","NORMAL",&["NORMAL","INVERT"])?;
    let toggle=choice(k,"brush_toggle","None",&["None","SMOOTH","ERASE","MASK"])?;
    let original_size=unified(p,b,1).int("size") as f32*0.5;
    let temporary_smooth=family==1 && toggle=="SMOOTH";
    if temporary_smooth && let Ok(h)=e.find(Kind::Brush,"Smooth"){
        let smooth=e.value(h)?;
        if smooth.int("gpencil_sculpt_brush_type")==0{b=smooth;}
    }
    let size=if temporary_smooth{original_size}else{unified(p,b,1).int("size") as f32*0.5};
    let g=b.follow("gpencil_settings");
    let flags=b.int("flag");
    let kind=match family {
        1 if temporary_smooth=>0,
        1=>b.int("gpencil_sculpt_brush_type"),2=>b.int("gpencil_vertex_brush_type"),3=>b.int("gpencil_weight_brush_type"),
        4=>g.map_or(1,|g|g.int("eraser_mode")),_=>0,
    };
    let invert=if family==5{toggle=="ERASE"}else{(mode=="INVERT")!=(flags&(1<<9)!=0)};
    let blend=b.int("blend");
    let strength=unified(p,b,2).float("alpha");
    let [r,gc,bc]=unified(p,b,8).floats::<3>("color");
    let brush_color=[r,gc,bc,1.];
    let sculpt_mode=g.map_or(1,|g|g.int("sculpt_mode_flag"));
    let vertex_mode=g.map_or(0,|g|g.int("vertex_mode"));
    let preset=b.int("curve_distance_falloff_preset");
    let falloff=Curve::read(b.follow("curve_distance_falloff"));
    let pressure=Curve::read(g.and_then(|g|g.follow("curve_strength")));
    let radius_pressure=Curve::read(g.and_then(|g|g.follow("curve_sensitivity")));
    let occlude=g.is_some_and(|g|g.int("flag")&(1<<15)!=0);
    let keep_caps=g.is_some_and(|g|g.int("flag")&(1<<19)!=0);
    let target=unified(p,b,4).float("weight");
    let ts=settings(e,t)?;
    let sculpt=ts.field("gp_sculpt");
    let mask=sculpt.map_or(0,|s|s.int("flag"));
    let frame_falloff=Curve::read(sculpt.and_then(|s|s.follow("cur_falloff")));
    let active_only=g.is_some_and(|g|g.int("flag")&(1<<20)!=0) || family==1 && mask&(1<<7)!=0;
    let active=active_layer(e,t).ok();
    let active_material=e.value(object)?.int("actcol") as i32-1;
    let selection=match family {1=>ts.int("gpencil_selectmode_sculpt"),2=>ts.int("gpencil_selectmode_vertex"),_=>0};
    let view=gesture::view(e,t)?;
    let material_flags=e.material_slots(object)?.into_iter().map(|h|h.and_then(|h|e.value(h).ok()?.follow("gp_style")).map_or(0,|s|s.int("flag"))).collect::<Vec<_>>();
    let normalized=if family==3 && ts.int("auto_normalize")!=0 {
        let mut bones=BTreeSet::new();
        let mut armatures=e.value(object)?.list("modifiers").filter(|m|m.ty()=="GreasePencilArmatureModifierData")
            .filter_map(|m|m.follow("object")?.follow("data")).peekable();
        if armatures.peek().is_some() {
            for armature in armatures {
                let mut pending=armature.list("bonebase").collect::<Vec<_>>();
                while let Some(bone)=pending.pop() {
                    if bone.int("flag")&(1<<12)==0 {bones.insert(bone.string("name").to_owned());}
                    pending.extend(bone.list("childbase"));
                }
            }
            Some(bones)
        }else{None}
    }else{None};
    let mut locked_names=Vec::new();
    let group=if family==3 {
        let mut ix=e.vertex_group_active_index(object)?;
        if ix<0 {e.vertex_group_new(object,"Group")?;ix=e.vertex_group_active_index(object)?;}
        let groups=e.collection_items(object,"vertex_groups")?;
        let Some(&group)=groups.get(ix as usize) else{return Ok(CANCELLED);};
        let g=e.value(group)?;
        if g.int("flag")&1!=0 {reports.push("Active group is locked, aborting".into());return Ok(CANCELLED);}
        if normalized.is_some() {for handle in groups {let g=e.value(handle)?;if g.int("flag")&1!=0 {locked_names.push(g.string("name").to_owned());}}}
        Some(g.string("name").to_owned())
    }else{None};
    if family!=3 {
        for layer in e.gp_nodes(data,None,gp::LAYER)? {
            if (!active_only || Some(layer)==active) && e.gp_layer_editable(layer)? {
                e.gp_auto_key_draw(data,layer,scene,true,family>=4)?;
            }
        }
    }
    let mut drawings=e.gp_edit_drawings(data,scene,"EDIT")?;
    if active_only {drawings.retain(|&(l,_)|Some(l)==active);}
    if drawings.is_empty(){reports.push("No Grease Pencil frame to draw on".into());return Ok(CANCELLED);}
    if family==1 && kind==8 {
        let Some(layer)=active else{return Ok(FINISHED);};
        let world=e.gp_layer_world(object,layer)?;
        let inverse=world.inverse();
        let drawings=drawings.into_iter().filter_map(|(l,d)|(l==layer).then_some(d)).collect::<Vec<_>>();
        let mouse=path[0].mouse;
        e.gp_clone_stroke_clipboard(object,data,layer,&drawings,|p|{
            let p=view.project_depth(world.transform_point3(p))?;
            Some(inverse.transform_vector3(view.unproject(mouse,p.z)-view.unproject(p.truncate(),p.z)))
        })?;
        return Ok(FINISHED);
    }
    let current=frame(e,t)?;
    let deformed=e.gp_deformed_positions(object,data,scene)?;
    let data_raw=e.value(data)?;
    let keys=drawings.iter().map(|&(layer,drawing)|{
        let layer=e.value(layer).ok()?;
        if gp::frame_at(layer,current).and_then(|f|gp::drawing_at(data_raw,f.index)).is_some_and(|v|v.old()==drawing.old()) {return Some(current);}
        gp::frames(layer).find(|f|gp::drawing_at(data_raw,f.index).is_some_and(|v|v.old()==drawing.old())).map(|f|f.number)
    }).collect::<Vec<_>>();
    let frame_range=keys.iter().flatten().fold((current,current),|(a,b),&x|(a.min(x),b.max(x)));
    let mut weight_drawings=Vec::new();
    let mut vertex_drawings=Vec::new();
    let weight_bounds=if family==3 {
        let (lo,hi)=path.iter().map(|p|p.mouse).fold((path[0].mouse,path[0].mouse),|(a,b),p|(a.min(p),b.max(p)));
        let radius=Vec2::splat(size*1.3*path.iter().map(|p|p.pressure).fold(1.,f32::max));
        Some((lo-radius,hi+radius))
    }else{None};
    let eraser=if family==4 {
        let mut circles=path.iter().filter_map(|sample|{
            let radius=(size*if flags&8!=0 {radius_pressure.value(sample.pressure)}else{1.}).round();
            (radius>0.).then_some((sample.mouse.round(),radius))
        }).collect::<Vec<_>>();
        circles.sort_unstable_by(|a,b|a.0.x.total_cmp(&b.0.x));
        let reach=circles.iter().map(|x|x.1).fold(0.,f32::max);
        let depth=if occlude {
            Some(gesture::depth::Depth::new(e,t,view,true,true,false)?)
        }else{None};
        Some((circles,reach,depth))
    }else{None};
    let soft=if family==4 && kind==0 {
        path.iter().filter_map(|sample|{
            let radius=size*if flags&8!=0{radius_pressure.value(sample.pressure)}else{1.};
            let strength=strength*if flags&4!=0{pressure.value(sample.pressure)}else{1.};
            if radius<=0. || strength<=0.{return None;}
            Some(SoftDab::new(sample.mouse,radius,strength,|t|curve(&falloff,preset,t)))
        }).collect::<Vec<_>>()
    }else{Vec::new()};
    for ((layer,drawing),key) in drawings.into_iter().zip(keys) {
        let world=e.gp_layer_world(object,layer)?;
        let inverse=world.inverse();
        let d=e.value(drawing)?;
        let offsets=e.gp_offsets(drawing)?;
        let get=|n|gp::attr(d,gp::GEOMETRY,n);
        let pos=get("position");let mat=get("material_index");let select=get(".selection");
        let opacity=get("opacity");let radius=get("radius");let colors=get("vertex_color");let fills=get("fill_color");
        let xyz=|i|Vec3::from_array(pos.and_then(|a|a.float(i)).unwrap_or([0.;3]));
        let preview=deformed.get(&drawing.old());
        let world_point=|i|world.transform_point3(preview.and_then(|d|d.get(i).copied()).unwrap_or_else(||xyz(i)));
        let rgba=|i|colors.and_then(|a|a.color(i)).unwrap_or([0.;4]);
        let fill_rgba=|i|fills.and_then(|a|a.color(i)).unwrap_or([0.;4]);
        let number=key.unwrap_or(current);
        let temporal=if mask&1==0 || number==current {1.}else{
            let extent=if number<current {current-frame_range.0}else{frame_range.1-current};
            frame_falloff.value(1.-number.abs_diff(current) as f32/extent.max(1) as f32)
        };
        let unlocked=e.value(layer)?.int("base.flag")&(1<<9)!=0;
        if let Some((lo,hi))=weight_bounds {
            let mut positions=Vec::new();
            for (c,w) in offsets.windows(2).enumerate() {
                let material=mat.and_then(|a|a.int(c)).unwrap_or(0);
                let readonly=material_flags.get(material as usize).is_some_and(|&f|f&2!=0 || !unlocked && f&4!=0);
                if readonly && kind==0{continue;}
                for i in w[0]..w[1] {
                    if let Some(p)=view.project(world_point(i)) && p.is_finite() && p.cmpge(lo).all() && p.cmple(hi).all() {
                        positions.push((i,p,readonly));
                    }
                }
            }
            weight_drawings.push((drawing,number,temporal,positions));
            continue;
        }
        if let Some((circles,reach,depth))=&eraser {
            let cycle=get("cyclic");
            let mut cuts=Vec::new();
            let mut faded=Vec::new();
            for (c,w) in offsets.windows(2).enumerate() {
                let material=mat.and_then(|a|a.int(c)).unwrap_or(0);
                if material_flags.get(material as usize).is_some_and(|&f|f&2!=0 || !unlocked && f&4!=0){continue;}
                let cyclic=cycle.and_then(|a|a.int(c)).is_some_and(|v|v!=0);
                let mut points=Vec::with_capacity(w[1]-w[0]);
                for i in w[0]..w[1] {
                    let mut point=view.project_depth(world_point(i));
                    if let (Some(depth),Some(p))=(depth,point) && depth.sample(e,p.truncate(),0)?.is_some_and(|sample|p.z>sample+1e-4) {
                        point=None;
                    }
                    points.push(point.map(|p|p.truncate().round()));
                }
                if kind==0 {
                    let alpha=(w[0]..w[1]).map(|i|opacity.and_then(|a|a.float::<1>(i)).map_or(1.,|v|v[0]));
                    if let Some(pieces)=soft_erase(&points,alpha,cyclic,&soft,|t|curve(&falloff,preset,t)){faded.push((c,pieces));}
                }else if let Some(pieces)=erase_circles(&points,cyclic,circles,*reach,kind==2) {cuts.push((c,pieces));}
            }
            if kind==0{e.gp_erase_opacity_samples(drawing,&faded,keep_caps)?;}
            else{e.gp_cut_polylines(drawing,&cuts,keep_caps)?;}
            continue;
        }
        let paint_fills=matches!(family,2|5) && vertex_mode!=0 && !(family==2 && matches!(kind,1|4));
        let paint_points=!matches!(family,2|5) || vertex_mode!=1 || family==2 && matches!(kind,1|4);
        let fill_id=if family==2 && paint_fills{get("fill_id")}else{None};
        let mut fill_groups=BTreeMap::<i32,Vec<usize>>::new();
        let mut fill_selection=vec![true;offsets.len()-1];
        let mut fill_points=if paint_fills{vec![None;*offsets.last().unwrap()]}else{Vec::new()};
        let mut points=Vec::new();
        let mut initial_strokes=BTreeSet::new();
        let mut initial_materials=BTreeSet::new();
        for (curve,range) in offsets.windows(2).enumerate() {
            let material=mat.and_then(|a|a.int(curve)).unwrap_or(0);
            let readonly=material_flags.get(material as usize).is_some_and(|&bits|bits&2!=0 || !unlocked && bits&4!=0);
            if let Some(id)=fill_id.and_then(|a|a.int(curve)).filter(|&id|id!=0){
                fill_groups.entry(id).or_default().push(curve);
            }
            if readonly && !(family==2 && paint_fills && selection==0){
                fill_selection[curve]=false;
                continue;
            }
            if family==1 && mask&(1<<8)!=0 && material!=active_material {continue;}
            let point_selected=|i|select.is_none_or(|a|a.int(if a.domain==4{curve}else{i})!=Some(0));
            let curve_selected=selection==0 || (range[0]..range[1]).any(point_selected);
            if paint_fills {fill_selection[curve]=curve_selected;}
            for i in range[0]..range[1] {
                let Some(screen)=view.project_depth(world_point(i)) else{continue;};
                if paint_fills{fill_points[i]=Some(screen.truncate());}
                if readonly || !paint_points
                    || selection!=0 && if family==2 && kind==1 {!curve_selected}else{!point_selected(i)} {continue;}
                if screen.truncate().distance_squared(path[0].mouse)<=size*size {
                    initial_strokes.insert(curve);initial_materials.insert(material);
                }
                points.push((i,curve,material,screen));
            }
        }
        fill_groups.retain(|_,cs|cs.iter().all(|&c|fill_selection[c]));
        if family==1 {
            if mask&(1<<5)!=0 && initial_strokes.is_empty(){continue;}
            points.retain(|&(_,c,m,_)| (mask&(1<<4)==0 || initial_strokes.contains(&c)) && (mask&(1<<6)==0 || initial_materials.contains(&m)));
        }
        points.sort_unstable_by(|a,b|a.3.x.total_cmp(&b.3.x));
        if family==2 && matches!(kind,2|4) {
            let points=points.iter().map(|&(index,_,_,pos)| VertexPoint {
                index, pos:pos.truncate(), color:rgba(index), dirty:false,
                radius:if kind==4 {
                    radius.and_then(|a|a.float::<1>(index)).map_or(0.01,|v|v[0]) / view.pixel(world_point(index))
                }else{0.},
            }).collect();
            let fills=fill_groups.into_values().map(|curves|curves.into_iter().map(|index| VertexFill {
                index, positions:fill_points[offsets[index]..offsets[index+1]].to_vec(),
                color:fill_rgba(index), dirty:false,
            }).collect()).collect();
            vertex_drawings.push(VertexDrawing {drawing, temporal, points, fills});
            continue;
        }
        let mut pc=BTreeMap::<usize,[f32;3]>::new();let mut rc=BTreeMap::<usize,[f32;1]>::new();
        let mut ac=BTreeMap::<usize,[f32;1]>::new();let mut cc=BTreeMap::<usize,[f32;4]>::new();
        let mut fc=BTreeMap::<usize,[f32;4]>::new();
        let mut previous=path[0].mouse;
        let sign=if invert{-1.}else{1.};
        let mut touched_fills=vec![false;offsets.len()-1];
        let mut dab=Vec::new();
        let mut blur=vec![(Vec3::ZERO,0u32);if family==2 && kind==1 {offsets.len()-1}else{0}];
        let mut blurred_curves=Vec::new();
        for sample in &path {
            let mouse=if family==1 && kind==3 {path[0].mouse}else{sample.mouse};
            let delta=sample.mouse-previous;
            let brush_size=size*if flags&8==0{1.}else if matches!(family,2|5){radius_pressure.value(sample.pressure)}else{sample.pressure};
            let dab_strength=strength*if flags&4==0{1.}else if family==5{pressure.value(sample.pressure)}else{sample.pressure};
            if brush_size<=0. {previous=sample.mouse;continue;}
            let begin=points.partition_point(|p|p.3.x<mouse.x-brush_size);
            let end=points.partition_point(|p|p.3.x<=mouse.x+brush_size);
            if paint_fills && family==5{touched_fills.fill(false);}
            for &(ix,c,_,screen) in &points[begin..end] {
                let dist=screen.truncate().distance(mouse)/brush_size;
                if dist>=1. {continue;}
                if family==2 && kind==1 {
                    let [r,g,b,a]=cc.get(&ix).copied().unwrap_or_else(||rgba(ix));
                    if a<=0. {continue;}
                    let (sum,count)= &mut blur[c];
                    if *count==0 {blurred_curves.push(c);}
                    *sum+=Vec3::new(r,g,b);
                    *count+=1;
                }
                let amount=dab_strength*temporal*curve(&falloff,preset,dist);
                if amount>0. {dab.push((ix,c,screen,amount));}
            }
            for (ix,c,screen,amount) in dab.drain(..) {
                let value=|a:Option<gp::Attribute<'_>>,i,default|a.and_then(|a|a.float::<1>(i)).map_or(default,|x|x[0]);
                let prev=ix.saturating_sub(1).max(offsets[c]);let next=(ix+1).min(offsets[c+1]-1);
                match family {
                    2|5=>{
                        if paint_points{
                            let old=cc.entry(ix).or_insert_with(||rgba(ix));
                            if family==5{
                                tint_color(old,brush_color,amount,invert);
                                if paint_fills{touched_fills[c]=true;}
                            }else if kind==0{
                                vertex_color(old,brush_color,amount,invert,blend);
                            }else if kind==1 {
                                let (sum,count)=blur[c];
                                *old=mix(*old,(sum/count as f32).extend(1.).to_array(),amount);
                            }else if kind==5 && old[3]>0. {
                                *old=brush_color;
                            }
                        }
                    },
                    1|6=>match kind {
                        1=>{let r=rc.entry(ix).or_insert_with(||[value(radius,ix,0.01)]);r[0]=(r[0]+sign*0.001*amount).max(0.);},
                        2=>{let a=ac.entry(ix).or_insert_with(||[value(opacity,ix,1.)]);a[0]=(a[0]+sign*0.125*amount).clamp(0.,1.);},
                        0=>{
                            if sculpt_mode&1!=0 {let p=pc.entry(ix).or_insert_with(||xyz(ix).to_array());*p=Vec3::from_array(*p).lerp((xyz(prev)+xyz(next))*0.5,amount).to_array();}
                            if sculpt_mode&2!=0 {let a=ac.entry(ix).or_insert_with(||[value(opacity,ix,1.)]);a[0]+=((value(opacity,prev,1.)+value(opacity,next,1.))*0.5-a[0])*amount;}
                            if sculpt_mode&4!=0 {let r=rc.entry(ix).or_insert_with(||[value(radius,ix,0.01)]);r[0]+=((value(radius,prev,0.01)+value(radius,next,0.01))*0.5-r[0])*amount;}
                        },
                        _=>{
                            let xy=screen.truncate();let ray=xy-mouse;
                            let motion=match kind {
                                3|4=>delta*amount,
                                5=>glam::Mat2::from_angle(sign*amount*0.1)*ray-ray,
                                6=>-ray*sign*amount*0.1,
                                _=>Vec2::new(-delta.y,delta.x)*amount*((ix as f32*17.19+previous.x).sin()),
                            };
                            if motion!=Vec2::ZERO {
                                let base=pc.entry(ix).or_insert_with(||xyz(ix).to_array());
                                let world_delta=view.unproject(xy+motion,screen.z)-view.unproject(xy,screen.z);
                                *base=(Vec3::from_array(*base)+inverse.transform_vector3(world_delta)).to_array();
                            }
                        },
                    },
                    _=>(),
                }
            }
            for c in blurred_curves.drain(..) {blur[c]=(Vec3::ZERO,0);}
            if paint_fills && family==2 && matches!(kind,0|5){
                for cs in fill_groups.values(){
                    let distance=cs.iter().map(|&c|vertex_fill_distance(mouse,&fill_points[offsets[c]..offsets[c+1]]))
                        .fold(f32::INFINITY,f32::min);
                    if distance>=brush_size{continue;}
                    let amount=dab_strength*temporal*curve(&falloff,preset,distance/brush_size);
                    if amount<=0.{continue;}
                    let mut col=fc.get(&cs[0]).copied().unwrap_or_else(||fill_rgba(cs[0]));
                    match kind{
                        0=>vertex_color(&mut col,brush_color,amount,invert,blend),
                        _=>{
                            col[3]=(col[3]-amount).max(0.);
                            if col[3]>0.{col=brush_color;}
                        }
                    }
                    for &c in cs{fc.insert(c,col);}
                }
            }else if paint_fills && family==5{
                for (c,w) in offsets.windows(2).enumerate(){
                    if !fill_selection[c] || !touched_fills[c] && polygon_distance(mouse,&fill_points[w[0]..w[1]])!=0.{continue;}
                    tint_color(fc.entry(c).or_insert_with(||fill_rgba(c)),brush_color,dab_strength/100.,invert);
                }
            }
            previous=sample.mouse;
        }
        e.gp_patch_samples::<3,12>(drawing,"position",AttrType(7),false,[0.;3],&pc.into_iter().collect::<Vec<_>>())?;
        e.gp_patch_samples::<1,4>(drawing,"radius",AttrType(5),false,[0.01],&rc.into_iter().collect::<Vec<_>>())?;
        e.gp_patch_samples::<1,4>(drawing,"opacity",AttrType(5),false,[1.],&ac.into_iter().collect::<Vec<_>>())?;
        e.gp_patch_samples::<4,16>(drawing,"vertex_color",AttrType(10),false,[0.;4],&cc.into_iter().collect::<Vec<_>>())?;
        e.gp_patch_samples::<4,16>(drawing,"fill_color",AttrType(10),true,[0.;4],&fc.into_iter().collect::<Vec<_>>())?;
    }
    if !vertex_drawings.is_empty() {
        let dabs=path.iter().map(|s|(s.mouse,size*if flags&8!=0{radius_pressure.value(s.pressure)}else{1.},
            strength*if flags&4!=0{s.pressure}else{1.}));
        let distance_falloff=|d|curve(&falloff,preset,d);
        if kind==2 { vertex_average(&mut vertex_drawings,dabs,distance_falloff); }
        else { vertex_smear(&mut vertex_drawings,dabs.skip(1),path[0].mouse,
            size*if flags&8!=0{radius_pressure.value(1.)}else{1.},distance_falloff); }
        for v in vertex_drawings {
            let points=v.points.into_iter().filter(|p|p.dirty).map(|p|(p.index,p.color)).collect::<Vec<_>>();
            let fills=v.fills.into_iter().flatten().filter(|p|p.dirty).map(|p|(p.index,p.color)).collect::<Vec<_>>();
            e.gp_patch_samples::<4,16>(v.drawing,"vertex_color",AttrType(10),false,[0.;4],&points)?;
            e.gp_patch_samples::<4,16>(v.drawing,"fill_color",AttrType(10),true,[0.;4],&fills)?;
        }
    }
    if let Some(group)=&group {
        let dabs=path.into_iter().map(|s|(s.mouse,size*if flags&8!=0{s.pressure}else{1.},
            strength*if flags&4!=0{s.pressure}else{1.})).collect::<Vec<_>>();
        e.gp_apply_weight_stroke(weight_drawings,&dabs,group,target,kind,kind==0 && invert,normalized.as_ref(),&locked_names,
            |x|curve(&falloff,preset,x))?;
    }
    Ok(FINISHED)
}

struct SoftDab {
    center:Vec2,
    radius:f32,
    strength:f32,
    rings:Vec<(f32,f32,bool)>,
}
impl SoftDab {
    fn new(center:Vec2,radius:f32,strength:f32,falloff:impl Fn(f32)->f32)->Self{
        let n=(radius/2.).round() as usize;
        let raw=(1..=n).map(|i|{
            let r=2.*i as f32;
            (r,1.-strength*falloff(r/radius))
        }).collect::<Vec<_>>();
        let mut rings=Vec::new();
        for (i,&(r,a)) in raw.iter().enumerate(){
            if let Some(&(next,b))=raw.get(i+1){
                if (a<0.05)!=(b<0.05){rings.push(((r+(next-r)*(0.05-a)/(b-a)).round(),0.05,b>=0.05));}
                else if a>=0.05{rings.push((r,a,false));}
            }else{rings.push((r,a,a<0.05));}
        }
        let shape=rings.iter().map(|&(r,a,_)|(r,a)).collect::<Vec<_>>();
        let subset=simplify_opacity(&shape,0.1,|_|false);
        rings=subset.into_iter().map(|i|rings[i]).collect();
        Self {center,radius,strength,rings}
    }

    fn cuts(&self,p:Vec2)->bool{
        let d=p.distance_squared(self.center);
        self.rings.iter().find(|&&(r,_,_)|d<r*r).is_some_and(|&(_,_,hard)|hard)
    }
}

fn simplify_opacity(samples:&[(f32,f32)],limit:f32,pin:impl Fn(usize)->bool)->Vec<usize>{
    if samples.len()<=2{return (0..samples.len()).collect();}
    let mut keep=vec![false;samples.len()];
    let mut spans=Vec::new();
    let mut begin=0;
    keep[0]=true;
    for i in 1..samples.len(){
        if pin(i) || i+1==samples.len(){
            keep[i]=true;
            if i>begin+1{spans.push((begin,i));}
            begin=i;
        }
    }
    while let Some((a,b))=spans.pop(){
        let (x,y)=samples[a];let (end,hi)=samples[b];
        if end<=x {continue;}
        let mut best=(limit,None);
        for (i,&(q,alpha)) in samples.iter().enumerate().take(b).skip(a+1){
            let err=(alpha-(y+(hi-y)*(q-x)/(end-x))).abs();
            if err>best.0{best=(err,Some(i));}
        }
        if let Some(i)=best.1{
            keep[i]=true;
            if i>a+1{spans.push((a,i));}
            if b>i+1{spans.push((i,b));}
        }
    }
    keep.into_iter().enumerate().filter_map(|(i,k)|k.then_some(i)).collect()
}

fn soft_erase(points:&[Option<Vec2>],alpha:impl Iterator<Item=f32>,cyclic:bool,dabs:&[SoftDab],
    falloff:impl Fn(f32)->f32)->Option<Vec<(bool,Vec<(f32,f32)>)>> {
    let n=points.len();
    if n==0{return None;}
    let mut src=points.iter().copied().zip(alpha).enumerate().map(|(i,(p,a))|(i as f32,p,a)).collect::<Vec<_>>();
    let mut dst=Vec::new();
    let mut changes=false;
    let mut cuts=Vec::new();
    for dab in dabs{
        let end=src.len()-usize::from(!cyclic);
        for i in 0..src.len(){
            let (q,p,a)=src[i];
            let a_new=p.map_or(a,|p|{
                let d=p.distance(dab.center);
                if d<dab.radius{(a-dab.strength*falloff(d/dab.radius)).max(0.)}else{a}
            });
            changes|=a_new!=a;
            dst.push((q,p,a_new));
            if i>=end || n==1{continue;}
            let j=(i+1)%src.len();
            let (q_next,p_next,alpha_next)=src[j];
            let q_next=if j==0{n as f32}else{q_next};
            let (Some(p),Some(to))=(p,p_next)else{continue;};
            let d=to-p;
            let len=d.length_squared();
            if len<=f32::EPSILON{continue;}
            let rel=p-dab.center;
            let mid=-rel.dot(d)/len;
            let dist=(rel+d*mid).length_squared();
            for &(r,a_ring,_) in &dab.rings{
                let h=r*r-dist;
                if h<=0.{continue;}
                let spread=(h/len).sqrt();
                for t in [mid-spread,mid+spread]{
                    if t>1e-6 && t<1.-1e-6{
                        let a=(a+(alpha_next-a)*t).min(a_ring).max(0.);
                        cuts.push((t,a));
                    }
                }
            }
            if cuts.is_empty(){continue;}
            changes=true;
            cuts.sort_unstable_by(|a,b|a.0.total_cmp(&b.0));
            cuts.dedup_by(|a,b|a.0==b.0);
            for (t,a) in cuts.drain(..){dst.push((q+(q_next-q)*t,Some(p+d*t),a));}
        }
        std::mem::swap(&mut src,&mut dst);
        dst.clear();
    }
    let hard=dabs.iter().filter(|d|d.rings.iter().any(|&(_,_,hard)|hard)).collect::<Vec<_>>();
    let inside=|p:Option<Vec2>|p.is_some_and(|p|hard.iter().any(|d|d.cuts(p)));
    if src.len()==1{
        let (q,p,a)=src[0];
        return if inside(p){Some(Vec::new())}else{changes.then(||vec![(cyclic,vec![(q,a)])])};
    }
    let span_removed=|a:usize,b:usize|{
        inside(src[a].1.zip(src[b].1).map(|(a,b)|(a+b)*0.5))
    };
    let mut parts=Vec::<(bool,Vec<(f32,f32)>)>::new();
    let mut run=Vec::new();
    let mut split=false;
    let wrap=cyclic && span_removed(src.len()-1,0);
    let mut before=wrap;
    for (i,&(q,p,a)) in src.iter().enumerate(){
        let after=if i+1<src.len(){span_removed(i,i+1)}else{wrap};
        if !(before && after) && (!inside(p) || before!=after){run.push((q,a));}
        if after{
            split=true;
            if !run.is_empty(){parts.push((false,std::mem::take(&mut run)));}
        }
        before=after;
    }
    if !changes && !split{return None;}
    if !run.is_empty(){parts.push((cyclic&&!split,run));}
    if cyclic && !wrap && parts.len()>1{
        let (_,head)=parts.remove(0);
        parts.last_mut().unwrap().1.extend(head.into_iter().map(|(q,a)|(q+n as f32,a)));
    }
    for (_,p) in &mut parts{
        let indices=simplify_opacity(p,0.01,|i|p[i].0.fract()==0. || p[i].1==0.05);
        let mut i=indices.into_iter().peekable();
        let mut j=0;
        p.retain(|_|{let keep=i.next_if_eq(&j).is_some();j+=1;keep});
    }
    Some(parts)
}

/// Returns the surviving intervals in control-point index space. Adjacent
/// removed intervals are combined before the drawing is rebuilt.
fn erase_circles(points:&[Option<Vec2>],cyclic:bool,circles:&[(Vec2,f32)],reach:f32,whole:bool)->Option<Vec<[f32;2]>> {
    let n=points.len();
    let nearby=|lo:f32,hi:f32|&circles[circles.partition_point(|&(p,_)|p.x<lo-reach)..circles.partition_point(|&(p,_)|p.x<=hi+reach)];
    if n==1 {
        return points[0].filter(|p|nearby(p.x,p.x).iter().any(|&(m,r)|p.distance_squared(m)<r*r)).map(|_|Vec::new());
    }
    let end=n.saturating_sub(usize::from(!cyclic));
    let mut removed:Vec<[f32;2]>=Vec::new();
    let mut within=Vec::new();
    for i in 0..end {
        let (Some(a),Some(b))=(points[i],points[(i+1)%n]) else{continue;};
        let axis=b-a;let length=axis.length_squared();
        within.clear();
        for &(center,radius) in nearby(a.x.min(b.x),a.x.max(b.x)) {
            if center.y<a.y.min(b.y)-radius || center.y>a.y.max(b.y)+radius{continue;}
            let rel=a-center;
            if length==0. {
                if rel.length_squared()<radius*radius{within.push([0.,1.]);break;}
                continue;
            }
            let middle=-rel.dot(axis)/length;
            let h=radius*radius-(rel+axis*middle).length_squared();
            if h<=0.{continue;}
            let half=(h/length).sqrt();
            let start=(middle-half).max(0.);let end=(middle+half).min(1.);
            if start>=end{continue;}
            if whole{return Some(Vec::new());}
            within.push([start,end]);
            if start==0. && end==1.{break;}
        }
        if whole && !within.is_empty(){return Some(Vec::new());}
        within.sort_unstable_by(|a,b|a[0].total_cmp(&b[0]));
        for &[a,b] in &within {
            let a=a+i as f32;let b=b+i as f32;
            if let Some(last)=removed.last_mut() && a<=last[1] {last[1]=last[1].max(b);}
            else{removed.push([a,b]);}
        }
    }
    if removed.is_empty(){return None;}
    let end=end as f32;
    let mut start=0.;let mut pieces=Vec::new();
    for [a,b] in removed {if start<a{pieces.push([start,a]);}start=b;}
    if start<end{pieces.push([start,end]);}
    if cyclic && pieces.len()>1 && pieces[0][0]==0. && pieces.last().is_some_and(|p|p[1]==end) {
        let split=pieces.remove(0)[1];
        pieces.last_mut().unwrap()[1]+=split;
    }
    Some(pieces)
}

fn polygon_distance(p:Vec2,points:&[Option<Vec2>])->f32{
    let Some(mut prev)=points.last().copied().flatten() else{return f32::INFINITY;};
    let mut inside=false;
    let mut nearest=f32::INFINITY;
    for &a in points{
        let Some(a)=a else{return f32::INFINITY;};
        nearest=nearest.min(a.distance_squared(p));
        if (a.y>p.y)!=(prev.y>p.y) && p.x<(prev.x-a.x)*(p.y-a.y)/(prev.y-a.y)+a.x{
            inside=!inside;
        }
        prev=a;
    }
    if inside{0.}else{nearest.sqrt()}
}

fn tint_color(value:&mut [f32;4],target:[f32;4],amount:f32,erase:bool){
    let amount=amount.clamp(0.,1.);
    if erase{value[3]=(value[3]-amount).max(0.);return;}
    let w=value[3]*(1.-amount);
    let a=w+amount;
    if a>0.{
        for i in 0..3{value[i]=(value[i]*w+target[i]*amount)/a;}
    }
    value[3]=a;
}

fn vertex_color(value:&mut [f32;4],target:[f32;4],amount:f32,invert:bool,blend:i64){
    if amount==0. {return;}
    if invert{value[3]=(value[3]-amount).max(0.);return;}
    let mut src=*value;
    if src[3]!=0.{
        let a=src[3];
        for s in &mut src[..3]{*s/=a;}
    }
    let out=match blend{
        0=>{
            let t=amount.min(1.);
            std::array::from_fn(|i|((1.-t)*src[i]*src[i]+t*target[i]*target[i]).sqrt())
        },
        1=>std::array::from_fn(|i|(src[i]+amount*target[i]).min(1.)),
        2=>std::array::from_fn(|i|(src[i]-amount*target[i]).max(0.)),
        3=>std::array::from_fn(|i|src[i]*(1.-amount+amount*target[i])),
        4|5=>{
            let luma=|c:[f32;4]|c[0]*0.2126+c[1]*0.7152+c[2]*0.0722;
            if amount>=1.{target}
            else if (blend==4 && luma(src)>luma(target)) || (blend==5 && luma(src)<luma(target)){src}
            else{mix(src,target,amount)}
        },
        6=>[src[0],src[1],src[2],(src[3]-amount).max(0.)],
        7=>[src[0],src[1],src[2],if src[3]+amount>0.9999 {1.}else{src[3]+amount}],
        8..=19=>std::array::from_fn(|i| {
            let a=src[i];
            let b=target[i];
            if i==3 && matches!(blend,10|11|15|16|17) {return a;}
            let overlay=|x: f32,y: f32|if x>0.5 {1.-2.*(1.-x)*(1.-y)}else{2.*x*y};
            let c=match blend {
                8=>overlay(a,b),
                9=>overlay(b,a),
                10=>if b==0. {0.}else{(1.-(1.-a)/b).max(0.)},
                11=>(a+b-1.).max(0.),
                12=>if b==1. {1.}else{(a*0.885/(1.-b)).min(1.)},
                13=>(1.-(1.-a)*(1.-b)).max(0.),
                14=>if a<0.5 {b*a}else{1.-2.*(1.-b*0.5)*(1.-a)},
                15=>if b>0.5 {(2.*(b-0.5)).max(a).min(1.)}else{(2.*b).min(a).min(1.)},
                16=>if b==1. {if a==0. {0.5}else{1.}}
                    else if b==0. {if a==1. {0.5}else{0.}}
                    else if b>0.5 {(a/(2.*(1.-b))).min(1.)}
                    else {(1.-(1.-a)/(2.*b)).max(0.)},
                17=>if b>0.5 {(a+2.*(b-0.5)).min(1.)}else{(a+2.*b-1.).max(0.)},
                18=>(a-b).abs(),
                _=>0.5-2.*(a-0.5)*(b-0.5),
            };
            let mixed=(1.-amount)*a+amount*c;
            if matches!(blend,8|9) {mixed.min(1.)}else{mixed}
        }),
        20..=23=>{
            let [mut h,mut s,mut v]=vertex_hsv([src[0],src[1],src[2]]);
            let [h2,s2,v2]=vertex_hsv([target[0],target[1],target[2]]);
            match blend {
                20=>h=h2,
                21=>if s>0.0005 {s=s2;},
                22=>v=v2,
                _=>{h=h2;s=s2;},
            }
            let [r,g,b]=[(h*6.-3.).abs()-1.,2.-(h*6.-2.).abs(),2.-(h*6.-4.).abs()]
                .map(|x|((x.clamp(0.,1.)-1.)*s+1.)*v);
            let mut out=mix(src,[r,g,b,target[3]],amount);
            if blend==21 {out[3]=0.;}
            if blend==23 {out[3]=src[3];}
            out
        },
        _=>[0.;4],
    };
    *value=[out[0]*out[3],out[1]*out[3],out[2]*out[3],out[3]];
}

fn vertex_hsv([mut r,mut g,mut b]:[f32;3])->[f32;3]{
    let mut k=0.;
    if g<b {std::mem::swap(&mut g,&mut b);k=-1.;}
    let mut minimum=b;
    if r<g {std::mem::swap(&mut r,&mut g);k=-2./6.-k;minimum=g.min(b);}
    let chroma=r-minimum;
    [(k+(g-b)/(6.*chroma+1e-20)).abs(),chroma/(r+1e-20),r]
}

fn mix(a:[f32;4],b:[f32;4],f:f32)->[f32;4]{std::array::from_fn(|i|a[i]+(b[i]-a[i])*f)}
struct VertexDrawing {
    drawing: Handle,
    temporal: f32,
    points: Vec<VertexPoint>,
    fills: Vec<Vec<VertexFill>>,
}

struct VertexPoint {
    index: usize,
    pos: Vec2,
    color: [f32; 4],
    radius: f32,
    dirty: bool,
}

struct VertexFill {
    index: usize,
    positions: Vec<Option<Vec2>>,
    color: [f32; 4],
    dirty: bool,
}

fn vertex_span(points: &[VertexPoint], center: Vec2, radius: f32) -> std::ops::Range<usize> {
    points.partition_point(|p|p.pos.x<center.x-radius)..points.partition_point(|p|p.pos.x<=center.x+radius)
}

fn vertex_average(drawings: &mut [VertexDrawing], dabs: impl Iterator<Item=(Vec2,f32,f32)>,
                  falloff: impl Fn(f32)->f32) {
    for (center,radius,strength) in dabs {
        if radius<=0. || strength<=0. {continue;}
        let mut sum=Vec3::ZERO;
        let mut count=0;
        let radius2=radius*radius;
        let mut include=|[r,g,b,a]: [f32;4]|if a>0. {sum+=Vec3::new(r,g,b);count+=1;};
        for drawing in &*drawings {
            for p in &drawing.points[vertex_span(&drawing.points,center,radius)] {
                if p.pos.distance_squared(center)<radius2 {include(p.color);}
            }
            for fill in drawing.fills.iter().flatten() {
                if vertex_fill_distance(center,&fill.positions)<radius {include(fill.color);}
            }
        }
        if count==0 {continue;}
        let color=(sum/count as f32).extend(1.).to_array();
        for drawing in &mut *drawings {
            let span=vertex_span(&drawing.points,center,radius);
            let influence=|dist:f32|if dist>=radius{0.}else{strength*drawing.temporal*falloff(dist/radius)};
            for p in &mut drawing.points[span] {
                let t=influence(p.pos.distance(center));
                if t>0. {p.color=mix(p.color,color,t);p.dirty=true;}
            }
            for group in &mut drawing.fills {
                let t=group.iter().map(|f|influence(vertex_fill_distance(center,&f.positions))).fold(0.,f32::max);
                if t>0. {
                    let color=mix(group[0].color,color,t);
                    for fill in group {fill.color=color;fill.dirty=true;}
                }
            }
        }
    }
}

fn vertex_fill_distance(center:Vec2,vertices:&[Option<Vec2>])->f32{
    let mut inside=false;
    let mut distance=f32::INFINITY;
    let Some(&Some(mut previous))=vertices.last() else{return distance;};
    for &vertex in vertices {
        let Some(point)=vertex else{return f32::INFINITY;};
        if (point.y>center.y)!=(previous.y>center.y)
            && center.x<(previous.x-point.x)*(center.y-point.y)/(previous.y-point.y)+point.x
        {inside=!inside;}
        distance=distance.min(point.distance_squared(center));
        previous=point;
    }
    if inside {0.}else{distance.sqrt()}
}

fn vertex_smear(drawings:&mut [VertexDrawing],dabs:impl Iterator<Item=(Vec2,f32,f32)>,
                origin:Vec2,radius:f32,falloff:impl Fn(f32)->f32) {
    let size=(radius*0.2).ceil() as i32;
    if size<=0 {return;}
    let width=size as usize;
    let mut grid=vec![[0.;4];width*width];
    let mut hits=vec![0u32;grid.len()];
    let cell=|pos:Vec2,center:Vec2|((pos-center)/10.).floor().as_ivec2()+glam::IVec2::splat((size+1)/2);
    let index=|p:glam::IVec2|p.cmpge(glam::IVec2::ZERO).all().then_some(p)
        .filter(|p|p.cmplt(glam::IVec2::splat(size)).all()).map(|p|p.y as usize*width+p.x as usize);
    for drawing in &*drawings {
        hits.fill(0);
        for point in &drawing.points {
            let center=cell(point.pos,origin);
            let range=(point.radius/10.).floor() as i32;
            let min=(center-glam::IVec2::splat(range)).max(glam::IVec2::ZERO);
            let max=(center+glam::IVec2::splat(range)).min(glam::IVec2::splat(size-1));
            let radius2=point.radius*point.radius;
            for y in min.y..=max.y {for x in min.x..=max.x {
                let grid_pos=glam::IVec2::new(x,y);
                let sample=(grid_pos-glam::IVec2::splat(size/2)).as_vec2()*10.+Vec2::splat(5.)+origin;
                if sample.distance_squared(point.pos)<=radius2 {
                    let i=y as usize*width+x as usize;
                    let [r,g,b,_]=point.color;
                    for (v,c) in grid[i].iter_mut().zip([r,g,b,1.]) {*v+=c;}
                    hits[i]+=1;
                }
            }}
        }
        for (color,&n) in grid.iter_mut().zip(&hits) {
            if n>0 {for x in color {*x/=n as f32;}}
        }
    }
    for (center,radius,strength) in dabs {
        if radius<=0. || strength<=0. {continue;}
        for drawing in &mut *drawings {
            let span=vertex_span(&drawing.points,center,radius);
            for point in &mut drawing.points[span] {
                let Some(i)=index(cell(point.pos,center)) else{continue;};
                if grid[i][3]==0. {continue;}
                let distance=point.pos.distance(center)/radius;
                if distance>=1. {continue;}
                let carry=(1.-2.*point.pos.distance(origin)/radius).clamp(0.,1.);
                let t=strength*drawing.temporal*carry*falloff(distance);
                if t>0. {
                    let alpha=point.color[3];
                    point.color=mix(point.color,grid[i],t);
                    point.color[3]=alpha;
                    point.dirty=true;
                }
            }
        }
    }
}
fn curve(curve:&Curve,preset:i64,x:f32)->f32{
    let f=1.-x;
    match preset {0=>curve.value(x),1=>f*f*(3.-2.*f),2=>(1.-x*x).sqrt(),3=>f.sqrt(),4=>f*f,5=>f,6=>f.powi(4),7=>1.-x*x,8=>1.,_=>f}
}
