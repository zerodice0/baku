use super::{Handle, Rna, Run, ShimError, apidata, resolve_caller_media_path};
use ba_core::dom::media::{EditorRenderPass, ImagePixels, RenderChannel};
use exr::{image::FlatImage, meta::{BlockDescription, MetaData}, prelude::*};
use std::{collections::{BTreeMap, HashMap}, io::Cursor, sync::Arc};

const MAGIC:[u8;4]=[0x76,0x2f,0x31,0x01];
fn allocation_limit() -> u64 { ::image::Limits::default().max_alloc.unwrap_or(u64::MAX) }

fn invalid(error:exr::error::Error)->ShimError {ShimError::value(format!("Cannot read OpenEXR: {error}"))}

fn decode(bytes:&[u8],meta:&MetaData) -> Rna<FlatImage> {
    let mut budget=allocation_limit().saturating_sub(bytes.len() as u64);
    for h in &meta.headers {
        if h.channels.list.iter().any(|c|c.sampling!=exr::math::Vec2(1,1)) {
            return Err(ShimError::unsupported("OpenEXR channel sampling does not match the image frame buffer"));
        }
        if h.deep && matches!(h.blocks,BlockDescription::Tiles(_)) {
            return Err(ShimError::unsupported("cannot read a deep-tiled OpenEXR as a scanline image"));
        }
        budget=(h.layer_size.0 as u64).checked_mul(h.layer_size.1 as u64)
            .and_then(|n|n.checked_mul(h.channels.list.len() as u64))
            .and_then(|n|n.checked_mul(24)).and_then(|n|budget.checked_sub(n))
            .ok_or_else(||ShimError::range("decoded EXR exceeds the image allocation limit"))?;
    }
    if meta.headers.iter().any(|h|h.deep) {
        return ba_imaging::exr_io::decode_deep_scanline(bytes,allocation_limit()).map_err(|e|ShimError::value(format!("Cannot read OpenEXR: {e}")));
    }
    exr::prelude::read().no_deep_data().largest_resolution_level().all_channels()
        .all_layers().all_attributes().non_parallel().from_buffered(Cursor::new(bytes)).map_err(invalid)
}

pub(in crate::native_script_ops) fn read(bytes:&[u8]) -> Rna<FlatImage> {
    let meta=MetaData::read_from_buffered(Cursor::new(bytes),false).map_err(invalid)?;
    decode(bytes,&meta)
}

fn open(bytes:&[u8]) -> Rna<Option<(FlatImage,bool)>> {
    if !bytes.starts_with(&MAGIC) {return Ok(None);}
    let meta=MetaData::read_from_buffered(Cursor::new(bytes),false).map_err(invalid)?;
    let layered=meta.headers.len()>1 || meta.headers.iter().any(|h|{
        h.own_attributes.multi_view_names.as_ref().is_some_and(|v|!v.is_empty())
            || h.channels.list.iter().any(|c|c.name.as_slice().contains(&b'.'))
    });
    Ok(Some((decode(bytes,&meta)?,layered)))
}

pub(in crate::native_script_ops) fn load_image(bytes:&[u8],allow_layers:bool)
    -> Rna<(Option<ImagePixels>,Option<Vec<EditorRenderPass>>,Option<&'static str>)> {
    if let Some((exr,layered))=open(bytes)? {
        let colorspace=source_space(&exr);
        if !layered {return Ok((Some(simple_pixels(exr,colorspace)?),None,Some(colorspace)));}
        let passes=passes(exr)?;
        if allow_layers {return Ok((None,Some(passes),Some(colorspace)));}
        let pass=EditorRenderPass::select(&passes,None).ok_or_else(||ShimError::missing("EXR has no flat image passes"))?;
        return Ok((Some((*pass.pixels).clone()),None,Some(colorspace)));
    }
    Ok((Some(ba_core::dom::media::decode_bounded_image_pixels(bytes)?),None,None))
}

fn simple_pixels(flat:FlatImage,space:&str) -> Rna<ImagePixels> {
    let layer=flat.layer_data.first().ok_or_else(||ShimError::missing("EXR has no image parts"))?;
    let list=&layer.channel_data.list;
    let channel=|name:&str|list.iter().find(|c|c.name.eq(name));
    let matching=|name:&str|list.iter().find(|c|c.name.as_slice().last().is_some_and(|v|
        name.len()==1 && v.eq_ignore_ascii_case(&name.as_bytes()[0]))).or_else(||channel(name));
    let mut colors=[None;3];
    let mut rgb=0;
    for name in ["V","R","Red","G","Green","B","Blue","AR","RA","AG","GA","AB","BA"] {
        if channel(name).is_some() || channel(&name.to_ascii_lowercase()).is_some() {
            colors[rgb]=matching(name);
            rgb+=1;
            if rgb==3 {break;}
        }
    }
    let xyz=rgb==0 && ["X","Y","Z"].iter().all(|n|channel(n).is_some()||channel(&n.to_ascii_lowercase()).is_some());
    let ycc=rgb==0 && !xyz && channel("Y").is_some() && channel("BY").is_some() && channel("RY").is_some();
    if xyz {colors=["X","Y","Z"].map(matching);}
    else if rgb==0 {
        let y=channel("Y").and_then(|_|matching("Y"));
        // The chroma slices are installed after the luma slice; an aliased slice is replaced.
        colors[0]=if channel("Y").is_some() {
            y.filter(|c|!c.name.eq("BY")&&!c.name.eq("RY"))
        }else {list.first()};
        if ycc {colors[1]=channel("BY");colors[2]=channel("RY");}
    }
    let alpha=matching("A");
    let convert=exr_transform(space);
    let [w,h]=[layer.size.0,layer.size.1];
    let mut raw=Vec::with_capacity(w*h*4);
    for row in (0..h).rev() {
        for i in row*w..(row+1)*w {
            let sample=|c:Option<&AnyChannel<FlatSamples>>,missing:f32|c.map_or(missing,|c|c.sample_data.value_by_flat_index(i).to_f32());
            let mut rgb_values=colors.map(|c|sample(c,0.));
            if ycc {
                let [y,cb,cr]=rgb_values.map(|v|v*255.);
                let y=1.164*(y-16.);
                let (cb,cr)=(cb-128.,cr-128.);
                rgb_values=[(y+1.793*cr)/255.,(y-0.534*cr-0.213*cb)/255.,(y+2.115*cb)/255.];
            }else if !xyz && rgb<=1 {
                rgb_values=[rgb_values[0];3];
            }
            let a=sample(alpha,1.);
            if let Some(convert)=convert {rgb_values=linear_rgb(convert,rgb_values,a);}
            raw.extend(rgb_values);
            raw.push(a);
        }
    }
    let mut px=ImagePixels::new(u32::try_from(w).map_err(|_|ShimError::range("EXR width overflow"))?,
        u32::try_from(h).map_err(|_|ShimError::range("EXR height overflow"))?,raw)?;
    px.depth=if channel("A").is_some(){128}else{96};
    px.scalar=list.len()==1;
    resolution(&mut px,layer.attributes.horizontal_density,flat.attributes.pixel_aspect);
    Ok(px)
}

fn resolution(pixels:&mut ImagePixels,dpi:Option<f32>,aspect:f32) {
    if let Some(dpi)=dpi.filter(|d|d.is_finite()&&*d>0.) {
        pixels.resolution=[dpi/0.0254,dpi*aspect/0.0254];
    }
}

fn interop(attributes:&LayerAttributes) -> Option<&'static str> {
    let AttributeValue::Text(value)=attributes.other.get(&Text::from("colorInteropID"))? else{return None;};
    match value.as_slice() {
        b"data"=>Some("Non-Color"),
        b"srgb_rec709_scene"|b"srgb_rec709_display"=>Some("sRGB"),
        b"lin_rec709_scene"|b"lin_rec709_display"=>Some("Linear Rec.709"),
        b"lin_rec2020_scene"|b"lin_rec2020_display"=>Some("Linear Rec.2020"),
        b"lin_p3d65_scene"|b"lin_p3d65_display"=>Some("Linear DCI-P3 D65"),
        b"lin_ap0_scene"=>Some("ACES2065-1"),
        b"lin_ap1_scene"=>Some("ACEScg"),
        b"lin_ciexyzd65_scene"=>Some("Linear CIE-XYZ D65"),
        _=>None,
    }
}

fn source_space(exr:&FlatImage)->&'static str {
    exr.layer_data.iter().filter_map(|l|interop(&l.attributes)).find(|&s|s!="Non-Color")
        .or_else(||exr.layer_data.first().and_then(|l|interop(&l.attributes))).unwrap_or("Linear Rec.709")
}

fn exr_transform(space:&str) -> Option<ba_imaging::view::ColorTransform> {
    let space=match space {
        "Linear Rec.709"|"Non-Color"=>return None,
        "Linear DCI-P3 D65"=>"Linear Display P3",
        _=>space,
    };
    ba_imaging::view::ColorTransform::new(space,"Linear Rec.709")
}

fn linear_rgb(convert:ba_imaging::view::ColorTransform,rgb:[f32;3],alpha:f32)->[f32;3] {
    let divisor=if alpha!=0. {alpha}else{1.};
    convert.apply(rgb.map(|v|v/divisor)).map(|v|v*divisor)
}

pub(in crate::native_script_ops) fn stored(run:&Run<'_>,image:Handle) -> Rna<Vec<u8>> {
    if let Some(bytes)=run.engine.image_packed_bytes(image)? {return Ok(bytes);}
    let raw=run.engine.image_filepath(image)?;
    apidata::read_bounded(&resolve_caller_media_path(run,&raw,"OpenEXR image")?)
}

pub(super) fn ensure_passes(run:&mut Run<'_>,image:Handle)->Rna<()> {
    let record=run.engine.value(image)?;
    if record.int("source")==1&&record.int("type")==1&&run.engine.image_editor_render_passes(image).is_none() {
        let layers=passes(read(&stored(run,image)?)?)?;
        run.engine.image_editor_cache_render(image,layers)?;
    }
    Ok(())
}

pub(in crate::native_script_ops) fn pixels(run:&Run<'_>,image:Handle,selection:[usize;3]) -> Rna<Arc<ImagePixels>> {
    if let Some(px)=run.engine.image_editor_render_pixels(image,Some(selection)) {return Ok(px);}
    let passes=passes(read(&stored(run,image)?)?)?;
    let pass=EditorRenderPass::select(&passes,Some(selection))
        .ok_or_else(||ShimError::missing("EXR has no flat image layers"))?;
    Ok(Arc::clone(&pass.pixels))
}

#[derive(Clone,Copy)]
pub(in crate::native_script_ops) enum Edit { Flip(bool,bool), Rotate(u16), Invert([bool;4]), Resize([usize;2]) }

fn mapped<T:Copy>(v:&mut Vec<T>,[w,h]:[usize;2],edit:Edit) {
    match edit {
        Edit::Flip(x,y) => {
            if x {for row in v.chunks_exact_mut(w) {row.reverse();}}
            if y {for i in 0..h/2 {let (a,b)=v.split_at_mut((h-1-i)*w);a[i*w..(i+1)*w].swap_with_slice(&mut b[..w]);}}
        }
        Edit::Rotate(180)=>v.reverse(),
        Edit::Rotate(angle) => {
            // EXR rows are top-first; Image Editor's pixel buffer is bottom-first.
            let source=|i:usize|{let (x,y)=(i%h,i/h);if angle==90 {(h-1-x)*w+y}else{x*w+w-1-y}};
            *v=(0..v.len()).map(|i|v[source(i)]).collect();
        }
        _=>unreachable!(),
    }
}

fn resize<T:Copy>(v:&mut Vec<T>,[w,h]:[usize;2],[nw,nh]:[usize;2],into:impl Fn(T)->f64,back:impl Fn(f64)->T) {
    let scale=[w as f64/nw as f64,h as f64/nh as f64];
    let mut output=Vec::with_capacity(nw*nh);
    for y in 0..nh {
        let [y0,y1]=[y,y+1].map(|y|y as f64*scale[1]);
        for x in 0..nw {
            let [x0,x1]=[x,x+1].map(|x|x as f64*scale[0]);
            let mut sum=0.;
            for sy in y0.floor() as usize..(y1.ceil() as usize).min(h) {
                let dy=y1.min(sy as f64+1.)-y0.max(sy as f64);
                for sx in x0.floor() as usize..(x1.ceil() as usize).min(w) {
                    let dx=x1.min(sx as f64+1.)-x0.max(sx as f64);
                    sum+=into(v[sy*w+sx])*dx*dy;
                }
            }
            output.push(back(sum/(scale[0]*scale[1])));
        }
    }
    *v=output;
}

fn component(name:&Text) -> Option<usize> {
    let text=name.to_string();
    match text.rsplit('.').next()? {"R"|"r"=>Some(0),"G"|"g"=>Some(1),"B"|"b"=>Some(2),"A"|"a"=>Some(3),_=>None}
}

pub(in crate::native_script_ops) fn transform(file:&mut FlatImage,edit:Edit) -> Rna<()> {
    let display=file.attributes.display_window;
    let [dw,dh]=[display.size.0,display.size.1];
    let mut budget=allocation_limit();
    for layer in &mut file.layer_data {
        let [w,h]=[layer.size.0,layer.size.1];
        let [x,y]=[i64::from(layer.attributes.layer_position.0)-i64::from(display.position.0),
            i64::from(layer.attributes.layer_position.1)-i64::from(display.position.1)];
        let ([px,py],dims)=match edit {
            Edit::Flip(fx,fy)=>([if fx {dw as i64-x-w as i64}else{x},if fy {dh as i64-y-h as i64}else{y}],[w,h]),
            Edit::Rotate(180)=>([dw as i64-x-w as i64,dh as i64-y-h as i64],[w,h]),
            Edit::Rotate(90)=>([dh as i64-y-h as i64,x],[h,w]),
            Edit::Rotate(_)=>([y,dw as i64-x-w as i64],[h,w]),
            Edit::Invert(_)=>([x,y],[w,h]),
            Edit::Resize([nw,nh])=>{
                let sx=|x:i64|(x as f64*nw as f64/dw as f64).round() as i64;
                let sy=|y:i64|(y as f64*nh as f64/dh as f64).round() as i64;
                ([sx(x),sy(y)],[(sx(x+w as i64)-sx(x)).max(1) as usize,(sy(y+h as i64)-sy(y)).max(1) as usize])
            }
        };
        budget=(dims[0] as u64).checked_mul(dims[1] as u64).and_then(|n|n.checked_mul(layer.channel_data.list.len() as u64))
            .and_then(|n|n.checked_mul(24)).and_then(|n|budget.checked_sub(n))
            .ok_or_else(||ShimError::range("edited EXR exceeds the image allocation limit"))?;
        let pos=|anchor:i32,d:i64|i32::try_from(i64::from(anchor)+d).map_err(|_|ShimError::range("edited EXR data-window origin overflows"));
        layer.size=exr::math::Vec2(dims[0],dims[1]);
        layer.attributes.layer_position=exr::math::Vec2(pos(display.position.0,px)?,pos(display.position.1,py)?);
        for c in &mut layer.channel_data.list {
            match edit {
                Edit::Invert(flags)=> {
                    if component(&c.name).is_some_and(|i|flags[i]) {
                        match &mut c.sample_data {
                            FlatSamples::F32(v)=>v.iter_mut().for_each(|v|*v=1.-*v),
                            FlatSamples::F16(v)=>v.iter_mut().for_each(|v|*v=f16::from_f32(1.-v.to_f32())),
                            FlatSamples::U32(v)=>v.iter_mut().for_each(|v|*v=1u32.saturating_sub(*v)),
                        }
                    }
                }
                Edit::Resize(_) if [w,h]!=dims => match &mut c.sample_data {
                    FlatSamples::F32(v)=>resize(v,[w,h],dims,f64::from,|v|v as f32),
                    FlatSamples::F16(v)=>resize(v,[w,h],dims,|v|f64::from(v.to_f32()),|v|f16::from_f32(v as f32)),
                    FlatSamples::U32(v)=>resize(v,[w,h],dims,f64::from,|v|v.round() as u32),
                },
                Edit::Resize(_)=>{},
                _=>match &mut c.sample_data {
                    FlatSamples::F32(v)=>mapped(v,[w,h],edit),
                    FlatSamples::F16(v)=>mapped(v,[w,h],edit),
                    FlatSamples::U32(v)=>mapped(v,[w,h],edit),
                }
            }
        }
    }
    let [w,h]=match edit {Edit::Rotate(90|270)=>[dh,dw],Edit::Resize(size)=>size,_=>[dw,dh]};
    file.attributes.display_window.size=exr::math::Vec2(w,h);
    Ok(())
}

pub(in crate::native_script_ops) fn encode_flat_pixels(px:&ImagePixels, source:&[u8]) -> Rna<Vec<u8>> {
    let meta=MetaData::read_from_buffered(Cursor::new(source),false).map_err(invalid)?;
    let header=meta.headers.first().ok_or_else(||ShimError::missing("EXR has no image parts"))?;
    let half=header.channels.list.iter().all(|c|c.sample_type==SampleType::F16);
    let alpha=px.depth!=24&&px.depth!=96;
    let size=Vec2(px.width as usize,px.height as usize);
    let sample=|Vec2(x,y):Vec2<usize>| {
        let start=((size.1-1-y)*size.0+x)*4;
        let c=&px.rgba[start..start+4];
        (c[0],c[1],c[2],c[3])
    };
    let mut bytes=Cursor::new(Vec::new());
    let aspect=header.shared_attributes.pixel_aspect;
    let density=header.own_attributes.horizontal_density.unwrap_or(72.);
    let encoding=Encoding {compression:header.compression,blocks:Blocks::ScanLines,line_order:LineOrder::Increasing};
    macro_rules! write_image {
        ($channels:expr) => {{
            let mut image=Image::from_channels(size,$channels);
            image.attributes.pixel_aspect=aspect;
            image.layer_data.encoding=encoding;
            image.layer_data.attributes.horizontal_density=Some(density);
            image.layer_data.attributes.other.insert(Text::from("colorInteropID"),
                AttributeValue::Text(Text::from(ba_imaging::exr_io::LIN_REC709_SCENE)));
            image.write().non_parallel().to_buffered(&mut bytes)
        }};
    }
    match (half,alpha) {
        (false,true)=>write_image!(SpecificChannels::rgba(sample)),
        (false,false)=>write_image!(SpecificChannels::rgb(|p|{let (r,g,b,_)=sample(p);(r,g,b)})),
        (true,true)=>write_image!(SpecificChannels::rgba(|p|{
            let (r,g,b,a)=sample(p);(f16::from_f32(r),f16::from_f32(g),f16::from_f32(b),f16::from_f32(a))
        })),
        (true,false)=>write_image!(SpecificChannels::rgb(|p|{
            let (r,g,b,_)=sample(p);(f16::from_f32(r),f16::from_f32(g),f16::from_f32(b))
        })),
    }.map_err(|e|ShimError::value(format!("Cannot save OpenEXR: {e}")))?;
    Ok(bytes.into_inner())
}

pub(in crate::native_script_ops) fn encode(file:&FlatImage) -> Rna<Vec<u8>> {
    let mut bytes=Cursor::new(Vec::new());
    file.write().non_parallel().to_buffered(&mut bytes).map_err(|e|ShimError::value(format!("Cannot save OpenEXR: {e}")))?;
    Ok(bytes.into_inner())
}

pub(in crate::native_script_ops) fn passes(flat:FlatImage) -> Rna<Vec<EditorRenderPass>> {
    let display=flat.attributes.display_window;
    let aspect=flat.attributes.pixel_aspect;
    let convert=exr_transform(source_space(&flat));
    let display_size=[u32::try_from(display.size.0).map_err(|_|ShimError::range("render width overflow"))?,
        u32::try_from(display.size.1).map_err(|_|ShimError::range("render height overflow"))?];
    let mut views=Vec::new();
    for layer in &flat.layer_data {
        for view in layer.attributes.multi_view_names.iter().flatten().chain(layer.attributes.view_name.iter()) {
            let name=view.to_string();
            if !views.contains(&name) {views.push(name);}
        }
    }
    let default_view=views.first().cloned().unwrap_or_default();
    views.sort_by_key(|view|match view.as_str() {"left"=>0,"right"=>1,_=>2});
    let view_order=|name:&str|views.iter().position(|v|v==name).unwrap_or(views.len());
    let mut results=Vec::new();
    let mut order=HashMap::new();
    for layer in flat.layer_data {
        let [w,h]=[layer.size.0,layer.size.1];
        let Some(n)=w.checked_mul(h) else { return Err(ShimError::range("render dimensions overflow")); };
        let name=layer.attributes.layer_name.as_ref().map_or_else(String::new,ToString::to_string);
        let view_attr=layer.attributes.view_name.as_ref().map(ToString::to_string);
        let base=name.rsplit_once('.').filter(|(_,suffix)|view_attr.as_deref()==Some(*suffix)).map_or(name.as_str(),|(prefix,_)|prefix);
        let plane_data=interop(&layer.attributes)==Some("Non-Color");
        let dpi=layer.attributes.horizontal_density;
        let mut groups:BTreeMap<(String,String,String),Vec<(String,FlatSamples)>>=BTreeMap::new();
        for channel in layer.channel_data.list {
            if channel.sample_data.len()!=n { continue; }
            let cname=channel.name.to_string();
            let (head, component)=cname.rsplit_once('.').unwrap_or(("",&cname));
            let named_view=head.rsplit_once('.').filter(|(_,suffix)|views.iter().any(|v|v==*suffix));
            let (label,view)=named_view.unwrap_or((head,view_attr.as_deref().unwrap_or(&default_view)));
            let (name,pass)=if label.is_empty() {
                base.rsplit_once('.').unwrap_or((base,"Combined"))
            }else{
                label.rsplit_once('.').unwrap_or((base,label))
            };
            groups.entry((name.to_owned(),pass.to_owned(),view.to_owned())).or_default()
                .push((component.to_owned(),channel.sample_data));
        }
        let layer_origin=layer.attributes.layer_position;
        for ((layer,pass,view),channels) in groups {
            let ordinal=order.len();
            order.entry(layer.clone()).or_insert(ordinal);
            let lookup=|names:&[&str]|channels.iter().position(|(name,_)|names.contains(&name.as_str()));
            let scalar=(channels.len()==1).then_some(0);
            let set=[lookup(&["R","r","X","U"]).or(scalar),lookup(&["G","g","Y","V"]).or(scalar),
                lookup(&["B","b","Z"]).or(scalar),lookup(&["A","a","W"])];
            let has=|key:&str|channels.iter().any(|(name,_)|name.eq_ignore_ascii_case(key));
            let colors=usize::from(has("R"))+usize::from(has("G"))+usize::from(has("B"));
            let alpha=has("A");
            let data=plane_data||!(colors==3&&(channels.len()==3||channels.len()==4&&alpha)
                ||colors==1&&(channels.len()==1||channels.len()==2&&alpha)||channels.len()==1&&alpha);
            let transform=convert.filter(|_|!data&&colors>0);
            let mut rgba=Vec::new();
            rgba.try_reserve_exact(n.checked_mul(4).ok_or_else(||ShimError::range("render dimensions overflow"))?)
                .map_err(|_|ShimError::range("cached render pass does not fit"))?;
            for y in (0..h).rev() {
                for x in 0..w {
                    let i=y*w+x;
                    let mut values:[f32;4]=std::array::from_fn(|c|set[c]
                        .map_or(if c==3 {1.} else {0.},|index|channels[index].1.value_by_flat_index(i).to_f32()));
                    if let Some(transform)=transform {
                        let linear=linear_rgb(transform,[values[0],values[1],values[2]],values[3]);
                        values[..3].copy_from_slice(&linear);
                    }
                    rgba.extend(values);
                }
            }
            let mut px=ImagePixels::new(u32::try_from(w).map_err(|_|ShimError::range("render width overflow"))?,
                u32::try_from(h).map_err(|_|ShimError::range("render height overflow"))?,rgba)?;
            px.depth=128;
            px.scalar=scalar.is_some();
            resolution(&mut px,dpi,aspect);
            let channels=channels.into_iter().enumerate().map(|(i,(name,values))|{
                let samples=match values {
                    FlatSamples::U32(data)=>RenderChannel::Unsigned(data),
                    values=>set.iter().position(|&j|j==Some(i)).map_or_else(
                        ||RenderChannel::Plane(match values {FlatSamples::F32(data)=>data,_=>values.values_as_f32().collect()}),RenderChannel::Rgba),
                };
                (name,samples)
            }).collect();
            results.push(EditorRenderPass {layer,pass,view,channels,data,display_size,
                display_origin:[display.position.0,display.position.1],
                data_origin:[layer_origin.0,layer_origin.1],pixels:Arc::new(px)});
        }
    }
    fn rank(pass:&str)->usize {
        const BUILTIN:&[&str]=&["Combined","Depth","Shadow","Ambient Occlusion","Normal","Vector","Object Index","UV",
            "Mist","Emission","Environment","Material Index","Diffuse Direct","Diffuse Indirect","Diffuse Color",
            "Glossy Direct","Glossy Indirect","Glossy Color","Transmission Direct","Transmission Indirect","Transmission Color",
            "Subsurface Direct","Subsurface Indirect","Subsurface Color"];
        BUILTIN.iter().position(|&n|pass==n).unwrap_or(BUILTIN.len())
    }
    results.sort_by(|a,b|order[&a.layer].cmp(&order[&b.layer])
        .then_with(||rank(&a.pass).cmp(&rank(&b.pass)))
        .then_with(||a.pass.cmp(&b.pass))
        .then_with(||view_order(&a.view).cmp(&view_order(&b.view))));
    Ok(results)
}
