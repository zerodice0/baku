use super::*;
use mesh_nodes::Attr;
use crate::dom::render::grease_pencil::influence::Curve;

pub(super) fn supports(m:ba_blend::Value<'_>)->bool {
    matches!(m.ty(),"GreasePencilOpacityModifierData"|"GreasePencilThickModifierData"|"GreasePencilOffsetModifierData"|"GreasePencilSmoothModifierData")
}

fn values<'a>(attrs:&'a mut Vec<Attr>,name:&str,domain:Domain,count:usize,default:f32,budget:&mut usize)->Result<&'a mut [f32]> {
    let i=if let Some(i)=attrs.iter().position(|a|a.name==name){i}else{
        charge(budget,count)?;
        attrs.push(Attr{name:name.to_owned(),domain,data:Data::Float(vec![default;count]),storage:Storage::Array});
        attrs.len()-1
    };
    let attr=&mut attrs[i];
    ensure!(attr.domain==domain,"invalid Grease Pencil modifier attribute domain for {name}");
    let Data::Float(values)=&mut attr.data else{bail!("invalid Grease Pencil modifier attribute type for {name}");};
    attr.storage=Storage::Array;
    Ok(values)
}

fn smooth<T,U>(values:&mut [U],source:&mut Vec<T>,steps:usize,factor:f32,cyclic:bool,
               ends:bool,keep:bool,weight:impl Fn(usize)->f32,decode:impl Fn(&U)->T,encode:impl Fn(T)->U)
where T:Copy+std::ops::Add<Output=T>+std::ops::Sub<Output=T>+std::ops::Mul<f32,Output=T>{
    if values.len()<=1{return;}
    source.clear();
    source.extend(values.iter().map(decode));
    let n=values.len();
    for (i,value) in values.iter_mut().enumerate(){
        if !cyclic && !ends && (i==0 || i+1==n){continue;}
        let influence=factor*weight(i);
        if influence==0.{continue;}
        let center=source[i];
        let (shift,total)=ba_blend::grease_pencil::smooth_weights(steps,n as isize,i as isize,cyclic,ends,keep)
            .fold((center*0.,0.),|(sum,total),(j,w)|(sum+(source[j]-center)*w as f32,total+w));
        if total>0.{*value=encode(center+shift*(influence/total as f32));}
    }
}

pub(super) fn apply(file:&Blend<'_>,geo:&mut Geo,modifier:ba_blend::Value<'_>,object:&str,
                    eligible:Option<&HashSet<u64>>,authored_layers:Option<usize>,budget:&mut usize)->Result<()> {
    for component in &mut geo.components {
        if component.layers.is_some() || !component.components.is_empty() {
            apply(file,Rc::make_mut(component),modifier,object,eligible,authored_layers,budget)?;
        }
    }
    let Some(layers)=&mut geo.layers else{return Ok(());};
    let Layers{rows,attrs,..}=Rc::make_mut(layers);
    let flags=modifier.int("influence.flag");
    let curve=if flags&128!=0 {modifier.follow("influence.custom_curve").and_then(Curve::read)}else{None};
    let passed=|value:bool,bit|value!=(flags&bit!=0);
    let pass_attr=attrs.iter().find(|a|a.name=="pass_index" && a.domain==Domain::Point);
    let name=modifier.string("influence.layer_name");
    let group=modifier.string("influence.vertex_group_name");
    let material=modifier.ptr("influence.material");
    let mat_pass=modifier.int("influence.material_pass");
    let flag=modifier.int("flag");
    let factor=modifier.float("color_factor");
    let mode=modifier.int("color_mode");
    let layer_count=rows.len();
    let ty=modifier.ty();
    let offset_mode=modifier.int("offset_mode");
    let smoothing=ty=="GreasePencilSmoothModifierData";
    let steps=modifier.int("step").max(0) as usize;
    let smooth_factor=modifier.float("factor");
    if smoothing && (steps==0 || smooth_factor<=0. || flag&15==0){return Ok(());}
    let mut position_scratch=Vec::new();
    let mut scalar_scratch=Vec::new();
    for (layer_i,layer) in rows.iter_mut().enumerate(){
        if eligible.is_some_and(|set|layer.source.is_none_or(|(_,_,id,_)|!set.contains(&id))){continue;}
        let Some(strokes)=&mut layer.strokes else{continue;};
        if !name.is_empty() {
            let mut matched=layer.name==name;
            if !matched && flags&256!=0 && let Some((_,_,old,_))=layer.source {
                let mut parent=file.get(old).and_then(|v|v.follow("base.parent"));
                while let Some(node)=parent {
                    if node.string("base.name")==name{matched=true;break;}
                    parent=node.follow("base.parent");
                }
            }
            if !passed(matched,1){continue;}
        }
        let pass=pass_attr.and_then(|a|match &a.data{Data::Int(v)=>v.get(layer_i).copied(),_=>None}).unwrap_or(0);
        if flags&2!=0 && !passed(i64::from(pass)==modifier.int("influence.layer_pass"),4){continue;}
        if (smoothing || ty=="GreasePencilOffsetModifierData" && offset_mode!=1)
            && let Some(Data::Int(types))=strokes.attr("curve_type").map(|a|&a.data)
            && types.contains(&2)
        {
            let selection=types.iter().map(|&ty|ty==2).collect::<Vec<_>>();
            let evaluated=super::simzone_splines::evaluated_selected(strokes.as_ref(),Some(&selection),budget)?.into_owned();
            *strokes=Rc::new(evaluated);
        }
        let layout=strokes.curves.as_ref().context("Grease Pencil modifier requires stroke curves")?;
        let counts=(strokes.positions.len(),layout.ends.len());
        let material_indices=strokes.attr("material_index").and_then(|a|match &a.data{Data::Int(v)=>Some(v),_=>None});
        let mut begin=0;
        let mut selected=Vec::new();
        for (i,&end) in layout.ends.iter().enumerate(){
            let slot=material_indices.and_then(|v|v.get(i).copied()).unwrap_or(0).max(0) as usize;
            let id=strokes.materials.get(slot).copied().unwrap_or(0);
            let pass=||file.get(id).map_or(0,|m|m.int("index"));
            if (material==0 || passed(id==material,8)) && (flags&16==0 || passed(pass()==mat_pass,32)) {
                selected.push((i,slot,begin..end));
            }
            begin=end;
        }
        if selected.is_empty(){continue;}
        let strokes=Rc::make_mut(strokes);
        let group_index=strokes.groups.iter().position(|n|n==group).map(|i|i as u32);
        let weights=&strokes.weights;
        let weight=|i:usize|{
            if group.is_empty(){return 1.;}
            let w=group_index.and_then(|g|weights.get(i)?.iter().find(|(k,_)|*k==g)).map_or(0.,|&(_,w)|w);
            if flags&64!=0{1.-w}else{w}
        };
        let influence=|i:usize,n:usize|curve.as_ref().map_or(1.,|c|c.at(i as f32/n.saturating_sub(1).max(1) as f32));
        if smoothing {
            let layout=strokes.curves.as_ref().unwrap();
            let ends=flag&32!=0;
            if flag&1!=0{
                for (i,_,range) in &selected{
                    let positions=&mut strokes.positions[range.clone()];
                    smooth(positions,&mut position_scratch,steps,smooth_factor,layout.cyclic[*i],ends,flag&16!=0,
                           |j|weight(range.start+j),|p|Vec3::from_array(*p),|p|p.to_array());
                }
            }
            for (bit,name) in [(2,"opacity"),(4,"radius"),(8,"rotation")]{
                if flag&bit==0{continue;}
                let Some(attr)=strokes.attrs.iter_mut().find(|a|a.name==name && a.domain==Domain::Point && a.storage==Storage::Array) else{continue;};
                let Data::Float(values)=&mut attr.data else{continue;};
                for (i,_,range) in &selected{
                    smooth(&mut values[range.clone()],&mut scalar_scratch,steps,smooth_factor,layout.cyclic[*i],ends,false,
                           |j|weight(range.start+j),|v|*v,|v|v);
                }
            }
        }else if ty=="GreasePencilOffsetModifierData" {
            use crate::dom::render::grease_pencil::influence::{offset_components,offset_factors,apply_offset};
            let local=offset_components(modifier,true);
            let global=offset_components(modifier,false);
            if local==[Vec3::ZERO;3] && global==[Vec3::ZERO;3]{continue;}
            let radii=if global[2]!=Vec3::ZERO{Some(values(&mut strokes.attrs,"radius",Domain::Point,counts.0,0.01,budget)?)}else{None};
            let mut radii=radii;
            let materials=strokes.materials.len();
            let (layer_index,layers)=authored_layers.zip(layer.source).map_or((layer_i,layer_count),|(n,(_,_,_,i))|(i,n));
            for (i,slot,range) in selected{
                let factors=if local==[Vec3::ZERO;3]{[Vec3::ZERO;3]}
                    else{offset_factors(modifier,object,i,counts.1,layer_index,layers,slot as i32,materials)};
                for point in range{
                    let p=Vec3::from_array(strokes.positions[point]);
                    let (p,radius_scale)=apply_offset(p,local,global,factors,weight(point));
                    strokes.positions[point]=p.to_array();
                    if let Some(r)=&mut radii{r[point]*=radius_scale;}
                }
            }
        }else if modifier.ty()=="GreasePencilThickModifierData" {
            let radii=values(&mut strokes.attrs,"radius",Domain::Point,counts.0,0.01,budget)?;
            let radius_scale=modifier.float("thickness_fac");
            let target_radius=modifier.float("thickness");
            for (_,_,range) in selected {
                let n=range.len();
                for (local,i) in range.enumerate(){
                    let w=weight(i);
                    if w<=0.{continue;}
                    let radius=radii[i];
                    let target=if flag&1!=0 {target_radius*influence(local,n)}
                        else if flag&2!=0 {radii[i]=(radius*w).max(0.);continue;}
                        else {radius*(1.+(radius_scale-1.)*influence(local,n))};
                    radii[i]=(radius+(target-radius)*w).max(0.);
                }
            }
        }else {
            if matches!(mode,0|2){
                let opacity=values(&mut strokes.attrs,"opacity",Domain::Point,counts.0,1.,budget)?;
                for (_,_,range) in &selected {
                    for (local,i) in range.clone().enumerate(){
                        let w=weight(i);
                        if w<=0.{continue;}
                        let c=influence(local,range.len());
                        opacity[i]=if flag&2!=0{factor*c}else if flag&1!=0{w*c}else{opacity[i]+(factor*c-1.)*w}.clamp(0.,1.);
                    }
                }
            }
            if matches!(mode,1|2){
                let opacity=values(&mut strokes.attrs,"fill_opacity",Domain::Face,counts.1,1.,budget)?;
                for (i,_,range) in &selected {
                    let w=if range.is_empty(){0.}else{weight(range.start)};
                    if flag&1!=0 {opacity[*i]=if w<=0.{1.}else{w.clamp(0.,1.)};}
                    else if w>0.{opacity[*i]=(factor*w).clamp(0.,1.);}
                }
            }
            if mode==3 {
                let softness=values(&mut strokes.attrs,"softness",Domain::Face,counts.1,0.,budget)?;
                let hardness=modifier.float("hardness_factor");
                for (i,_,_) in selected {softness[i]=1.-((1.-softness[i])*hardness).clamp(0.,1.);}
            }
        }
    }
    Ok(())
}
