use super::*;
use ba_blend::grease_pencil as gp;
use ba_core::dom::{GpVectorAttribute,GpVectorGeometry};
use ba_imaging::grease_vector::{self as image,Contour,Page,Shape,Stroke};
use glam::{DVec2,Mat4,Vec2,Vec3,Vec4};
use std::collections::HashMap;

type Record<'a> = ba_blend::Value<'a>;

pub(super) fn export<const PDF: bool>(run: &mut Run<'_>,k: &Kw,t: &Targets,reports: &mut Reports) -> Rna<&'static str> {
    if t.invoked() {return Ok("RUNNING_MODAL");}
    let path = operator_string(k,"filepath","")?;
    if !k.contains_key("filepath") { reports.push("No filepath given".into()); return Ok(CANCELLED); }
    let e = &mut *run.engine;
    let scene = t.scene(e)?;
    let s = e.value(scene)?;
    let mode = choice(k,"frame_mode","ACTIVE",&["ACTIVE","SELECTED","SCENE"])?;
    let selected = choice(k,"selected_object_type","ACTIVE",&["ACTIVE","SELECTED","VISIBLE"])?;
    let uniform = operator_bool(k,"use_uniform_width",false)?;
    let fill = operator_bool(k,"use_fill",true)?;
    let sample = match k.get("stroke_sample") {
        None=>0.,Some(n)=>n.as_f64().filter(|n|n.is_finite()).ok_or_else(|| ShimError::rna_type("stroke_sample must be a finite number"))?.clamp(0.,100.) as f32,
    };
    let Some((space,region))=super::vector::biggest_view(e,t) else {
        reports.push("Unable to find valid 3D View area".into()); return Ok(CANCELLED);
    };
    let view = View::from_region(e,t,space,region)?;
    let camera = region.follow("regiondata").is_some_and(|rv|rv.int("persp")==2) && space.ptr("camera")!=0;
    let clip = camera && !PDF && operator_bool(k,"use_clip_camera",false)?;
    let current = s.int("r.cfra") as i32;
    let (first,last) = (s.int("r.sfra") as i32,s.int("r.efra") as i32);
    let rate = s.float("r.frs_sec_base") as f32 / (s.int("r.frs_sec").max(1) as f32);
    let asp = Vec2::new(s.float("r.xasp") as f32,s.float("r.yasp") as f32);
    // `PDFExporter::add_page`: 72 points per inch over the scene's pixels per inch.
    let ppm_base = f64::from(s.float("r.ppm_base") as f32);
    let ppm_factor = f64::from(s.float("r.ppm_factor") as f32);
    let (xasp,yasp) = (f64::from(asp.x),f64::from(asp.y));
    let aspect = DVec2::new((yasp/xasp).min(1.),(xasp/yasp).min(1.));
    let pdf_scale = DVec2::splat(72.) / (ppm_factor / ppm_base * aspect / (1000. / 25.4));
    let frames = match mode {
        "ACTIVE" => vec![current],
        "SCENE" => (first..=last).collect(),
        _ => {
            let Some(object) = t.active(e) else { reports.push("Active object is not a Grease Pencil object".into()); return Ok(FINISHED); };
            let Some(data) = e.ptr(object,"data")?.filter(|&d| e.value(d).is_ok_and(|v|v.ty()=="GreasePencil")) else {
                reports.push("Active object is not a Grease Pencil object".into()); return Ok(FINISHED);
            };
            let mut frames = Vec::new();
            let node_input=e.gp_has_node_modifier(object)?;
            let layers=if node_input {
                e.gp_capture_evaluated(object,data,false,reports)?.into_iter()
                    .filter_map(|d|d.node_layer?.source).collect::<Vec<_>>()
            }else{
                e.gp_nodes(data,None,gp::LAYER)?.into_iter().enumerate()
                    .map(|(i,layer)|(object,layer,i)).collect::<Vec<_>>()
            };
            for (source,layer,index) in layers {
                let l=e.evaluated_value(layer)?;
                if !visible(l) { continue; }
                let mut keys=e.gp_evaluated_layer_keys(source,layer,index,current,node_input)?.into_iter().peekable();
                while let Some(key)=keys.next() {
                    if key.index>=0 && key.flag&1!=0 {
                        let stop=keys.peek().map_or(last,|k|k.number.saturating_sub(1).min(last));
                        frames.extend(key.number.max(first)..=stop);
                    }
                }
            }
            frames.sort_unstable(); frames.dedup(); frames
        }
    };
    // Blender still writes a PDF, without pages, when no frame is selected.
    if frames.is_empty() && !(PDF && mode=="SELECTED") {reports.push("No frames selected in the Grease Pencil object".into());return Ok(FINISHED);}
    if path.is_empty() {reports.push("Unable to open empty export path".into());return Ok(FINISHED);}
    let objects = match selected {
        "ACTIVE" => t.active(e).into_iter().collect(),
        "SELECTED" => t.selected(e)?,
        _ => e.value(e.view_layer()?)?.list("object_bases").filter(|v|v.int("flag")&(1<<7)!=0)
            .filter_map(|v|v.follow("object")).map(|v| e.find(Kind::Object,v.id_name())).collect::<Rna<Vec<_>>>()?,
    };
    let mut inputs = Vec::new();
    for object in objects {
        let v = e.value(object)?;
        if v.int("type")!=30 { continue; }
        let data=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("Grease Pencil object data"))?;
        let modified=e.gp_needs_evaluated_geometry(object,data)?;
        inputs.push(Input {
            object,data,layers:e.gp_nodes(data,None,gp::LAYER)?,slots:e.material_slots(object)?,modified,
            animated:super::bake::animated_visibility(e.value(data)?),
        });
    }
    let options = Options { fill,uniform,sample };
    let svg_size=if !PDF && frames[0]!=current {
        let project=if camera {View::render_camera(e,e.evaluated_value(scene)?)?}else{view};
        Some(PageBuilder::new(view,project,camera,options)
            .page::<PDF>(e,frames[0],Some(current),&inputs,reports)?.size)
    }else{None};
    let original = (mode!="ACTIVE").then(||e.checkpoint());
    let pages = (|| -> Rna<Vec<Page>> {
        let mut pages = Vec::with_capacity(frames.len());
        for &frame in &frames {
            if frame != current || mode!="ACTIVE" { e.frame_set_for_render(frame)?; }
            let project = if camera { View::render_camera(e,e.evaluated_value(scene)?)? } else { view };
            let page=PageBuilder::new(view,project,camera,options).page::<PDF>(e,frame,None,&inputs,reports)?;
            pages.push(page);
        }
        Ok(pages)
    })();
    if let Some(original)=original {e.restore(&original)?;}
    let pages = pages?;
    let bytes = if PDF {
        if !pdf_scale.is_finite() || pdf_scale.min_element() <= 0. { return Err(ShimError::value("invalid document resolution in pixels per meter")); }
        image::pdf(&pages,pdf_scale)
    } else { image::svg(&pages,svg_size.unwrap_or(pages[0].size),(mode!="ACTIVE").then_some(rate * pages.len() as f32),clip).into_bytes() };
    let path=crate::expand_path(path,&e.file_path()).map_err(|err|ShimError::value(err.message))?;
    let mut tracked = None;
    let journal = run.commands.files();
    let result = run.jail.write(if PDF { "grease_pencil_export_pdf" } else { "grease_pencil_export_svg" },&path,&bytes,&mut |full| {
        tracked = journal.before_write(full)?;
        Ok(())
    });
    if let Some(key) = tracked { journal.after_write(&key); }
    let full = result.map_err(|err|ShimError::value(err.message))?.to_string_lossy().into_owned();
    if !run.files.contains(&full) { run.files.push(full); }
    Ok(FINISHED)
}

fn visible(mut layer: Record<'_>) -> bool {
    for _ in 0..gp::MAX_RECORDS {
        if layer.int("base.flag")&1!=0 { return false; }
        match layer.follow("base.parent") { Some(p)=>layer=p,None=>return true }
    }
    false
}
fn drawing_index_at(keys:&[gp::Frame],frame:i32)->Option<i32>{
    let i=keys.partition_point(|f|f.number<=frame).checked_sub(1)?;
    (keys[i].index>=0).then_some(keys[i].index)
}
fn float<const N:usize>(a:Option<GpVectorAttribute<'_>>,i:usize,default:[f32;N])->[f32;N] { a.and_then(|a|a.float(i)).unwrap_or(default) }
fn int(a:Option<GpVectorAttribute<'_>>,i:usize)->i32 { a.and_then(|a|a.int(i)).unwrap_or(0) }

#[derive(Clone,Copy)]
struct Options { uniform: bool, fill: bool, sample: f32 }
struct PageBuilder {
    view: View, projected: View, camera: bool, options: Options, min: Vec2, max: Vec2,
}
struct Input {
    object:Handle,data:Handle,layers:Vec<Handle>,slots:Vec<Option<Handle>>,modified:bool,
    animated:std::collections::HashSet<String>,
}
const CLIPPED:Vec2=Vec2::splat(12000.);
impl PageBuilder {
    fn new(view: View,projected: View,camera: bool,options: Options) -> Self {
        Self { view,projected,camera,options,min:Vec2::splat(f32::INFINITY),max:Vec2::splat(f32::NEG_INFINITY) }
    }
    fn page<const PDF: bool>(mut self,e:&NativeEngine,frame:i32,header_at:Option<i32>,inputs:&[Input],reports:&mut Reports)->Rna<Page> {
        if header_at.is_some() && self.camera {
            return Ok(Page{frame,size:self.projected.size,objects:Vec::new()});
        }
        let mut ordered = inputs.iter().map(|item| {
            let m = Mat4::from_cols_array(&e.object_world_matrix(item.object)?);
            let p=m.w_axis.truncate();
            let depth=if self.camera || !self.view.is_perspective {self.view.view.transform_point3(p).z}
                else {let z=self.view.clip(p).w.abs();if z<1e-6 {-1.}else{-z}};
            Ok((depth,item))
        }).collect::<Rna<Vec<_>>>()?;
        if header_at.is_none() {ordered.sort_by(|a,b| a.0.total_cmp(&b.0));}
        let mut objects = Vec::new();
        for (_,Input{object,data,layers,slots,modified,animated}) in ordered {
            let mut layers_out = Vec::new();
            let styles_of=|slots:&[Option<Handle>]|slots.iter().map(|m|m.and_then(|h|e.evaluated_value(h).ok()?.follow("gp_style"))).collect::<Vec<_>>();
            let styles=styles_of(slots);
            let mut append=|layer:Option<Handle>,node:Option<(&str,f32,Mat4,&[Option<Handle>])>,d:GpVectorGeometry<'_>|->Rna<()> {
                let l=layer.map(|layer|e.evaluated_value(layer)).transpose()?;
                let draw=header_at.is_none() && l.is_none_or(visible);
                if !draw && (self.camera || l.is_some_and(|l|!super::bake::retain_layer(l,animated))) {return Ok(());}
                let node_styles;
                let (name,opacity,world,styles)=if let Some((name,opacity,world,slots))=node {
                    node_styles=styles_of(slots);
                    (name,opacity,world,node_styles.as_slice())
                }else{
                    let layer=layer.ok_or_else(||ShimError::missing("Grease Pencil layer"))?;
                    let l=l.ok_or_else(||ShimError::missing("Grease Pencil layer"))?;
                    (l.string("base.name"),l.float("opacity"),e.gp_layer_world(*object,layer)?,styles.as_slice())
                };
                let offsets=d.offsets()?;
                if !self.camera { self.extend_bounds(d,&offsets,world,styles); }
                if draw {
                    let shapes=self.layer::<PDF>(d,&offsets,world,styles,opacity)?;
                    layers_out.push(image::Layer{name:name.to_owned(),shapes});
                }
                Ok(())
            };
            let mut capture=if *modified {e.gp_capture_evaluated(*object,*data,true,reports)?}else{Vec::new()};
            if let Some(current)=header_at && *modified && e.gp_has_node_modifier(*object)? {
                for d in &capture {
                    let Some(node)=&d.node_layer else{continue;};
                    let info=Some((node.name.as_str(),node.opacity,node.world,node.slots.as_slice()));
                    if let Some((source,layer,index))=node.source {
                        let keys=e.gp_evaluated_layer_keys(source,layer,index,current,true)?;
                        let Some(target)=drawing_index_at(&keys,frame) else{continue;};
                        if drawing_index_at(&keys,current)==Some(target) {
                            if node.has_drawing {append(d.layer,info,GpVectorGeometry::Evaluated(d))?;}
                        }else if let Some(drawing)=e.gp_layer_drawing_for_index(layer,target)?{
                            if node.slots.is_empty(){
                                let source_slots=e.material_slots(source)?;
                                append(d.layer,Some((&node.name,node.opacity,node.world,&source_slots)),GpVectorGeometry::Authored(e.evaluated_value(drawing)?))?;
                            }else{
                                append(d.layer,info,GpVectorGeometry::Authored(e.evaluated_value(drawing)?))?;
                            }
                        }
                    }else if frame>=0 && node.has_drawing {
                        // Newly constructed Grease Pencil geometry starts with eval_frame = 0.
                        append(None,info,GpVectorGeometry::Evaluated(d))?;
                    }
                }
            }else if *modified && header_at.is_none() {
                for d in &capture {
                    if let Some(node)=&d.node_layer {
                        if node.has_drawing {
                            append(d.layer,Some((&node.name,node.opacity,node.world,&node.slots)),GpVectorGeometry::Evaluated(d))?;
                        }
                    }else{append(d.layer,None,GpVectorGeometry::Evaluated(d))?;}
                }
            }else{
                for (index,&layer) in layers.iter().enumerate() {
                    let drawing=if *modified && let Some(current)=header_at{
                        let keys=e.gp_evaluated_layer_keys(*object,layer,index,current,false)?;
                        let Some(target)=drawing_index_at(&keys,frame) else{continue;};
                        if drawing_index_at(&keys,current)==Some(target)
                            && let Some(i)=capture.iter().position(|d|d.layer==Some(layer))
                        {
                            let d=capture.swap_remove(i);
                            append(Some(layer),None,GpVectorGeometry::Evaluated(&d))?;
                            continue;
                        }
                        e.gp_layer_drawing_for_index(layer,target)?
                    }else if let Some(key)=e.gp_frame_at(layer,frame)?{
                        e.gp_frame_drawing(layer,key)?
                    }else{None};
                    if let Some(drawing)=drawing{
                        append(Some(layer),None,GpVectorGeometry::Authored(e.evaluated_value(drawing)?))?;
                    }
                }
            }
            if header_at.is_none() {
                objects.push(image::Object { name:e.value(*object)?.id_name().into(), layers:layers_out });
            }
        }
        // Padded corners first, as Blender's bounds are: the difference rounds differently.
        let size = if self.camera { self.projected.size } else if self.min.is_finite() { (self.max+Vec2::splat(10.))-(self.min-Vec2::splat(10.)) } else { Vec2::ZERO };
        if !self.camera && self.min.is_finite() {
            let offset = self.min-Vec2::splat(10.);
            for c in objects.iter_mut().flat_map(|o| &mut o.layers).flat_map(|l| &mut l.shapes).flat_map(|s| &mut s.contours) {
                for p in c.points.iter_mut().chain(c.handles.iter_mut().flat_map(|h|h.iter_mut().flatten())) {
                    if *p!=CLIPPED {*p-=offset;}
                }
            }
        }
        Ok(Page { frame,size,objects })
    }
    fn extend_bounds(&mut self,d:GpVectorGeometry<'_>,offsets:&[usize],world:Mat4,styles:&[Option<Record<'_>>]) {
        let (pos,radii,material)=(d.attr("position"),d.attr("radius"),d.attr("material_index"));
        for (curve,span) in offsets.windows(2).enumerate() {
            if style(styles,int(material,curve)).is_some_and(|s|s.int("flag")&2!=0) { continue; }
            for i in span[0]..span[1] {
                let p = world.transform_point3(Vec3::from_array(float(pos,i,[0.;3])));
                let q=self.screen(p);
                if q!=CLIPPED {
                    let r = Vec2::splat(float(radii,i,[0.01])[0]/self.view.pixel(p).max(f32::EPSILON));
                    self.min=self.min.min(q-r); self.max=self.max.max(q+r);
                }
            }
        }
    }
    fn screen(&self,p:Vec3)->Vec2 {
        let q=self.projected.clip(p);
        let w=if self.camera {q.w}else{q.w.abs()};
        let scalar=if !self.camera && w==0. {0.}else{1./w};
        let xy=(q.truncate().truncate()*scalar+Vec2::ONE)*self.projected.size*0.5;
        if !xy.is_finite() || !self.camera && (xy.x==CLIPPED.x || xy.y==CLIPPED.y) {CLIPPED}else{xy}
    }
    fn layer<const PDF:bool>(&self,d:GpVectorGeometry<'_>,offsets:&[usize],world:Mat4,
                             styles:&[Option<Record<'_>>],opacity:f32)->Rna<Vec<Shape>> {
        let pos=d.attr("position");
        let (fill_id,cyclic,material,hide_stroke)=(d.attr("fill_id"),d.attr("cyclic"),d.attr("material_index"),d.attr("hide_stroke"));
        let (radius,pressure,colors,fills)=(d.attr("radius"),d.attr("opacity"),d.attr("vertex_color"),d.attr("fill_color"));
        let (start_cap,end_cap,miter,kind)=(d.attr("start_cap"),d.attr("end_cap"),d.attr("miter_angle"),d.attr("curve_type"));
        let mut groups: HashMap<i32,Vec<usize>> = HashMap::new();
        if self.options.fill {
            for c in 0..offsets.len()-1 {
                let f = int(fill_id,c);
                if f!=0 { groups.entry(f).or_default().push(c); }
            }
        }
        let mut shapes = Vec::new();
        let world_to_view = self.view.view;
        let view_to_world = world_to_view.inverse();
        let project=|p|->Rna<Vec2>{Ok(self.screen(p))};
        let point = |i| world.transform_point3(Vec3::from_array(float(pos,i,[0.;3])));
        let contour = |c: usize| -> Rna<Contour> {
            let a = offsets[c]; let b=offsets[c+1];
            let closed = int(cyclic,c)!=0;
            let mut handles = None;
            let mut samples = Vec::new();
            if PDF { d.sample(c,offsets,|p,_|samples.push(world.transform_point3(p))); }
            if !PDF && b>a {
                match int(kind,c) {
                    0 => {
                        let n=b-a;
                        let mut out = Vec::with_capacity(n);
                        for i in 0..n {
                            let previous = if i>0 { i-1 } else if closed { n-1 } else { 0 };
                            let next = if i+1<n { i+1 } else if closed { 0 } else { n-1 };
                            let delta = (point(a+next)-point(a+previous))/6.;
                            out.push([project(point(a+i)-delta)?,project(point(a+i)+delta)?]);
                        }
                        handles=Some(out);
                    }
                    2 => {
                        let (l,r)=(d.attr("handle_left"),d.attr("handle_right"));
                        if let (Some(l),Some(r)) = (l,r) {
                            handles=Some((a..b).map(|i| -> Rna<[Vec2;2]> {
                                let p = float(pos,i,[0.;3]);
                                Ok([project(world.transform_point3(Vec3::from_array(float(Some(l),i,p))))?,project(world.transform_point3(Vec3::from_array(float(Some(r),i,p))))?])
                            }).collect::<Rna<_>>()?);
                        }
                    }
                    3 => {
                        let converted=d.nurbs_controls(c,a..b,closed);
                        let mut h=Vec::with_capacity(converted.len());
                        for (_, [left,p,right]) in converted {
                            samples.push(world.transform_point3(p));
                            h.push([project(world.transform_point3(left))?,project(world.transform_point3(right))?]);
                        }
                        if !h.is_empty() { handles=Some(h); }
                    },
                    _ => (),
                }
            }
            let points = if samples.is_empty() { (a..b).map(|i|project(point(i))).collect::<Rna<Vec<_>>>()? }
                        else { samples.into_iter().map(project).collect::<Rna<Vec<_>>>()? };
            Ok(Contour { points,handles,closed })
        };
        for (curve,span) in offsets.windows(2).enumerate() {
            let style = style(styles,int(material,curve));
            if style.is_some_and(|s|s.int("flag")&2!=0) { continue; }
            if let Some(group) = groups.get(&int(fill_id,curve)).filter(|g|g[0]==curve) {
                let base = Vec4::from_array(style.map_or([0.,0.,0.,1.],|s|s.floats("fill_rgba")));
                let f = Vec4::from_array(float(fills,curve,[0.;4]));
                let color = base.lerp(f,f.w).to_array();
                let contours=group.iter().copied().filter(|&i|offsets[i]!=offsets[i+1]).map(contour).collect::<Rna<_>>()?;
                shapes.push(Shape { contours,color,opacity,stroke:None,outline:false });
            }
            if int(hide_stroke,curve)!=0 { continue; }
            let (a,b)=(span[0],span[1]);
            if a==b {continue;}
            let closed=int(cyclic,curve)!=0;
            let flat=[int(start_cap,curve)!=0,int(end_cap,curve)!=0];
            let outline_transform=world_to_view*world;
            let mut outline_coords=Vec::new();
            let mut outline_attrs=Vec::new();
            let mut min_miter=f32::INFINITY;
            let mut last_miter=0.;
            let mut summed=Vec4::ZERO; let mut width=0.; let mut strength=0.; let mut count=0;
            let mut accumulate=|p:Vec3,r:f32,alpha:f32,c:Vec4,m:f32| {
                if self.options.uniform {
                    width+=r*2./self.view.pixel(world.transform_point3(p)).max(f32::EPSILON);
                    if closed && m>0. {min_miter=min_miter.min(m);}
                    if !closed && count>=2 && last_miter>0. {min_miter=min_miter.min(last_miter);}
                    last_miter=m;
                }else{
                    outline_coords.push(outline_transform.transform_point3(p));
                    outline_attrs.push([r,m]);
                }
                summed+=c; strength+=alpha; count+=1;
            };
            let sampled=PDF && d.sample(curve,offsets,|p,weights|{
                let (mut r,mut alpha,mut c,mut m)=(0.,0.,Vec4::ZERO,0.);
                for &(i,w) in weights {
                    r+=w*float(radius,a+i,[0.01])[0];
                    alpha+=w*float(pressure,a+i,[1.])[0];
                    c+=w*Vec4::from_array(float(colors,a+i,[0.;4]));
                    m+=w*float(miter,a+i,[0.])[0];
                }
                accumulate(p,r,alpha,c,m);
            });
            if !sampled {
                let mut source=|i:usize,p:Vec3|accumulate(p,float(radius,i,[0.01])[0],float(pressure,i,[1.])[0],
                    Vec4::from_array(float(colors,i,[0.;4])),float(miter,i,[0.])[0]);
                if !PDF && int(kind,curve)==3 {
                    for (i,[_,p,_]) in d.nurbs_controls(curve,a..b,closed) {source(a+i,p);}
                } else {
                    for i in a..b {source(i,Vec3::from_array(float(pos,i,[0.;3])));}
                }
            }
            if count==0 {continue;}
            let avg = summed / count as f32;
            let base = Vec4::from_array(style.map_or([0.6,0.6,0.6,1.],|s|s.floats("stroke_rgba")));
            let color = base.lerp(avg,avg.w).to_array();
            let opacity = opacity * strength / count as f32;
            let (contours,stroke) = if self.options.uniform {
                let miter_angle=if min_miter.is_finite(){min_miter}else{0.};
                (vec![contour(curve)?],Some(Stroke{width:width/count as f32,round_cap:!flat[0]||!flat[1],miter_angle}))
            } else {
                let mut contours = Vec::new();
                for mut outline in GpVectorGeometry::outline(outline_coords,|i,m|outline_attrs[i][usize::from(m)],closed,flat,outline_transform)? {
                    let points=if self.options.sample>0. {
                        let inverse=outline_transform.inverse();
                        for p in &mut outline { *p=inverse.transform_point3(*p); }
                        resample(outline,self.options.sample)?.into_iter().map(|p|project(world.transform_point3(p))).collect::<Rna<_>>()?
                    }else{
                        outline.into_iter().map(|p|project(view_to_world.transform_point3(p))).collect::<Rna<_>>()?
                    };
                    contours.push(Contour { points,handles:None,closed:true });
                }
                (contours,None)
            };
            shapes.push(Shape { contours,color,opacity,stroke,outline:!self.options.uniform });
        }
        Ok(shapes)
    }
}
fn style<'a>(styles: &[Option<Record<'a>>],i: i32) -> Option<Record<'a>> { styles.get(i as usize).copied().flatten() }
fn resample(points: Vec<Vec3>,distance: f32) -> Rna<Vec<Vec3>> {
    if distance==0. || points.len()<2 { return Ok(points); }
    let mut acc = 0.;
    let lengths: Vec<_> = points.iter().zip(points.iter().cycle().skip(1)).map(|(a,b)| {
        acc += a.distance(*b); acc
    }).collect();
    let n = (acc/distance) as usize;
    if n >= gp::MAX_POINTS { return Err(ShimError::range("outline resampling point budget")); }
    let mut next = 0;
    Ok((0..=n).map(|i| {
        let at = i as f32*acc/(n+1) as f32;
        while next+1<lengths.len() && lengths[next]<at { next+=1; }
        let before = if next==0 { 0. } else { lengths[next-1] };
        let ratio = if lengths[next]>before { (at-before)/(lengths[next]-before) } else { 0. };
        points[next].lerp(points[(next+1)%points.len()],ratio)
    }).collect())
}
