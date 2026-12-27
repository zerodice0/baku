use crate::editor::{Cx, Editor, Space};
use crate::timeline::*;
use super::sequence_preview::{Display,FrameImage,Gizmo,GizmoAction,Outlines,draw_scope};
use ba_ui_rpc::bku2::sequencer::{Overview,OverviewKind,WAVEFORM_BINS};
use egui::{Align2, Color32, FontId, PointerButton, Pos2, Rect, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const CHANNELS: f32 = 160.;
const TOOLS: f32 = 56.;
const SIDEBAR: f32 = 364.;
const MAX_CHANNELS: usize = 128;
const SELECTED_STRIP: Color32 = Color32::from_rgb(255,143,13);
const QUERY: &str = r#"
const area=C.window.screen.areas[params.area], space=area.spaces.active, sc=C.sequencer_scene, e=sc?.sequence_editor;
let drawn=null;
if (e && space.view_type!=='SEQUENCER' && space.show_overlays!==false) {
    // A strip whose font cannot be read draws no outline rather than hiding the editor.
    try { drawn=sc.studio_preview_overlay(area); } catch (error) {}
}
const array = v => Array.from(v ?? []);
const active = e?.active_strip, overlay = space.timeline_overlay, preview = space.preview_overlay;
const strips = array(e?.strips).map(s => {
    return {name:s.name, kind:s.type, ch:s.channel, frame:[s.frame_final_start,s.frame_final_end], start:s.frame_start,
        media:s.studio_media_stamp,
        selected:s.select, left:s.select_left_handle,right:s.select_right_handle,mute:s.mute,lock:s.lock,
        showTiming:space.show_overlays!==false && overlay?.show_strip_retiming!==false && s.show_retiming_keys,
        timing:s.studio_retiming_keys,
        waveform:s.show_waveform, active:s === active, color:space.show_overlays!==false&&overlay?.show_strip_tag_color!==false ? s.color_tag : '',
        solid:s.type==='COLOR'&&space.show_overlays!==false ? array(s.color) : null};
});
return {hasScene:!!sc,strips,channels:array(e?.channels).map((c,i)=>[c.number,c.name,c.lock,c.mute,i]),
    thumbnails:space.show_overlays!==false&&overlay?.show_thumbnails!==false ? overlay?.thumbnail_display_style??'CONTINUOUS' : '',
    waveforms:space.show_overlays === false ? 'NO_WAVEFORMS' : overlay?.waveform_display_type,
    half:overlay?.waveform_display_style==='HALF_WAVEFORMS',
    textEditing:!!active?.studio_text_editing,
    previewOverlay:sc && preview && space.show_overlays && space.display_mode==='IMAGE' ? {
        areas:preview.show_safe_areas ? [array(sc.safe_areas.title),array(sc.safe_areas.action),
            ...(preview.show_safe_center ? [array(sc.safe_areas.title_center),array(sc.safe_areas.action_center)] : [])] : [],
        guides:preview.show_composition_guides ? ['center','center_diagonal','thirds','golden',
            'golden_tria_a','golden_tria_b','harmony_tri_a','harmony_tri_b'].map(k=>preview['show_composition_'+k]) : [],
        color:array(preview.composition_guide_color),
        cursor:preview.show_cursor ? array(space.cursor_location) : null} : null,
    grid:space.show_overlays!==false&&overlay?.show_grid!==false,
    cache:space.show_overlays!==false&&space.cache_overlay?.show_cache===true&&space.cache_overlay?.show_cache_final_out===true,
    names:space.show_overlays!==false&&overlay?.show_strip_name!==false,
    duration:space.show_overlays!==false&&(overlay?.show_strip_duration ?? space.show_strip_duration),
    proxy:space.use_proxies ? space.proxy_render_size : '',
    offsets:space.show_overlays!==false&&(overlay?.show_strip_offset ?? space.show_strip_offset),
    render:sc ? [sc.render.resolution_x*sc.render.pixel_aspect_x/sc.render.pixel_aspect_y,sc.render.resolution_y] : null,
    tools:C.workspace?.studio_sequence_tools ?? [], drawn, outlines:preview?.show_image_outline!==false,
    display:space.display_mode, frameType:space.overlay_frame_type,
    annotations:sc && space.view_type!=='SEQUENCER' && space.display_mode==='IMAGE'
        && space.show_overlays!==false && preview?.show_annotation!==false ? space.studio_sequence_annotations : null,
    gizmo:space.show_gizmo!==false && space.show_gizmo_tool!==false,
    zoomInput:[C.preferences.inputs.view_zoom_method==='SCALE',C.preferences.inputs.view_zoom_axis==='HORIZONTAL',
        !!C.preferences.inputs.invert_mouse_zoom],
    navigate:C.preferences.view.show_navigate_ui!==false && space.show_gizmo!==false && space.show_gizmo_navigate!==false};
"#;


struct RetimeKey {frame:f32, flags:u32}

struct Strip {
    name:String,kind:String,channel:usize,range:[f32;2],start:f32,
    selected:bool,handles:[bool;2],mute:bool,lock:bool,
    show_timing:bool, keys:Vec<RetimeKey>, waveform:bool, active:bool, color:Option<Color32>, solid:Option<Color32>,
    uid:u64,stamp:MediaStamp,
}

impl Strip {
    fn parse(v:&Value)->Option<Self> {
        let color=match text(v,"color") {
            "COLOR_01"=>Some(Color32::from_rgb(153,73,70)), "COLOR_02"=>Some(Color32::from_rgb(147,100,58)),
            "COLOR_03"=>Some(Color32::from_rgb(150,133,57)), "COLOR_04"=>Some(Color32::from_rgb(91,128,67)),
            "COLOR_05"=>Some(Color32::from_rgb(60,121,120)), "COLOR_06"=>Some(Color32::from_rgb(71,105,151)),
            "COLOR_07"=>Some(Color32::from_rgb(115,79,150)), "COLOR_08"=>Some(Color32::from_rgb(144,79,128)),
            "COLOR_09"=>Some(Color32::from_rgb(125,104,88)), _=>None,
        };
        let solid=<[f32;3] as serde::Deserialize>::deserialize(&v["solid"]).ok().map(|rgb|{
            let [r,g,b]=rgb.map(|v|(v.clamp(0.,1.)*255.).round() as u8);
            Color32::from_rgb(r,g,b)
        });
        let keys=items(&v["timing"]).filter_map(|k|Some(RetimeKey{
            frame:k["timeline_frame"].as_f64()? as f32,flags:k["flag"].as_u64().unwrap_or(0) as u32,
        })).collect();
        Some(Self {name:text(v,"name").to_owned(),kind:text(v,"kind").to_owned(),channel:v["ch"].as_u64()? as usize,
            range:pair(&v["frame"])?,start:num(v,"start"),
            selected:yes(v,"selected"),handles:[yes(v,"left"),yes(v,"right")],mute:yes(v,"mute"),lock:yes(v,"lock"),
            show_timing:yes(v,"showTiming"),keys,waveform:yes(v,"waveform"),active:yes(v,"active"),color,solid,
            uid:v["media"][0].as_str().and_then(|v|v.parse().ok()).unwrap_or_default(),
            stamp:(v["media"][2].as_u64().unwrap_or_default(),v["media"][1].as_u64().unwrap_or_default(),0),
        })
    }
    fn fill(&self)->Color32 {
        let color=self.color.unwrap_or_else(||match self.kind.as_str(){
            "SOUND"=>Color32::from_rgb(86,143,109),"IMAGE"=>Color32::from_rgb(140,84,140),
            "MOVIE"=>Color32::from_rgb(98,130,163),"MOVIECLIP"=>Color32::from_rgb(143,110,86),
            "SCENE"=>Color32::from_gray(153),"MASK"=>Color32::from_rgb(143,86,86),
            "META"=>Color32::from_rgb(123,153,92),"TEXT"=>Color32::from_rgb(159,146,111),
            "COLOR"=>Color32::from_rgb(153,153,92),
            "CROSS"|"GAMMA_CROSS"|"WIPE"=>Color32::from_rgb(134,122,204),_=>Color32::from_rgb(123,95,128),
        });
        if self.mute {
            let [r,g,b,_]=color.to_array();
            Color32::from_rgba_unmultiplied((r>>1)+64,(g>>1)+64,(b>>1)+64,128)
        } else { color }
    }
}

struct Channel { name:String, lock:bool, mute:bool, index:usize }

// Blender Authors' GPL-2.0-or-later geometry icons from release/datafiles/icons.
fn sequence_tool_icon(ui: &Ui, cell: f32, label: &'static str) -> egui::Image<'static> {
    let id = egui::Id::unique("studio.sequencer_tool_icons");
    let texture = ui.data(|d| d.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
        let image = image::load_from_memory_with_format(include_bytes!("sequence-tools.png"), image::ImageFormat::Png)
            .expect("embedded Blender sequencer icons").into_rgba8();
        let size = [image.width() as usize, image.height() as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
        let texture = ui.ctx().load_texture("Blender sequencer tool icons", image, egui::TextureOptions::LINEAR);
        ui.data_mut(|d| d.insert_temp(id, texture.clone()));
        texture
    });
    let size = Vec2::splat(23.);
    egui::Image::from_texture((texture.id(), size)).fit_to_exact_size(size).alt_text(label)
        .uv(Rect::from_min_size(pos2(cell / 8., 0.), vec2(1. / 8., 1.)))
}

#[derive(Default)]
struct Model {
    has_scene:bool,
    rows:Vec<Strip>, index:Spatial, channels:BTreeMap<usize,Channel>, active:Option<usize>,
    thumbnails:String,waveforms:String,half:bool,names:bool,duration:bool,offsets:bool,aspect:f32,proxy:u64,text_editing:bool,
    grid:bool,cache:bool,
    overlay:PreviewOverlay, render:[f32;2],
    /// Workspace tool ids for the sequencer, preview and combined views.
    tools:[String;3],
    drawn:Outlines, display:Display, frame_type:String, gizmo:bool, navigate:bool, zoom_input:[bool;3],
    annotations:Vec<Annotation>,
}

struct Annotation {
    flags:i64,
    stroke:Stroke,
    points:Vec<[f32; 2]>,
}

impl Annotation {
    fn parse(v:&Value)->Option<Self> {
        let rgba: [f32;4] = serde::Deserialize::deserialize(v.get(2)?).ok()?;
        let [r,g,b,a] = rgba.map(|c| (c.clamp(0.,1.)*255.).round() as u8);
        Some(Self {flags:v[0].as_i64()?,stroke:Stroke::new(v[1].as_f64()? as f32,Color32::from_rgba_unmultiplied(r,g,b,a)),
            points:serde::Deserialize::deserialize(v.get(3)?).ok()?})
    }

    fn draw(&self, p:&egui::Painter, screen:Rect, image_point:impl Fn(f32,f32)->Pos2) {
        let point=|&[x,y]:&[f32;2]| if self.flags & 2 != 0 { image_point(x,y) }
            else { pos2(screen.left()+screen.width()*x/100.,screen.bottom()-screen.height()*y/100.) };
        if let [one] = self.points.as_slice() {
            p.circle_filled(point(one),self.stroke.width*0.5,self.stroke.color);
        } else if self.flags & (1<<7) != 0 {
            p.add(egui::Shape::closed_line(self.points.iter().map(point).collect(),self.stroke));
        } else {
            p.add(egui::Shape::line(self.points.iter().map(point).collect(),self.stroke));
        }
    }
}

#[derive(Default)]
struct AnnotationGesture {
    points:Vec<Pos2>,
    tool:Option<Tool>,
}

impl AnnotationGesture {
    fn input(&mut self, ui:&Ui, cx:&mut Cx<'_>, reply:&egui::Response, tool:Tool,
        pixel:impl Fn(Pos2)->Option<[i32;2]>) {
        if self.tool!=Some(tool) { self.tool=Some(tool); self.points.clear(); }
        let Some(mode)=tool.annotation() else { return; };
        let primary=PointerButton::Primary;
        let (origin,cancel,finish)=ui.input(|i|(i.pointer.press_origin(),i.key_pressed(egui::Key::Escape),
            i.key_pressed(egui::Key::Enter)));
        if cancel { self.points.clear(); return; }
        let at=reply.interact_pointer_pos();
        let polygon=tool==Tool::AnnotatePoly;
        let done=if polygon {
            if reply.clicked_by(primary) && let Some(at)=at { self.points.push(at); }
            finish || reply.clicked_by(PointerButton::Secondary)
        } else {
            let clicked=reply.clicked_by(primary);
            let dragging=reply.dragged_by(primary);
            let stopped=reply.drag_stopped_by(primary);
            if clicked && self.points.is_empty() && let Some(at)=at {self.points.push(at);}
            if dragging || stopped || reply.is_pointer_button_down_on() {
                if self.points.is_empty() && let Some(origin)=origin {self.points.push(origin);}
                ui.input(|i| {
                    // A paint stroke uses each motion event, not the coalesced response position.
                    for event in &i.events {
                        match event {
                            egui::Event::PointerButton{button,pressed:false,..} if *button==primary=>break,
                            egui::Event::PointerMoved(point) if !self.points.is_empty() && self.points.last()!=Some(point)=>{
                                if tool==Tool::AnnotateLine && self.points.len()>1 {self.points[1]=*point;}
                                else {self.points.push(*point);}
                            }
                            _=>{}
                        }
                    }
                });
            }
            clicked || stopped
        };
        if done && !self.points.is_empty() {
            let raw=self.points.drain(..).filter_map(pixel).map(|[x,y]|vec2(x as f32,y as f32));
            let samples=if tool==Tool::Annotate {annotation_motion(raw)}else{raw.collect()};
            let stroke:Vec<_>=samples.into_iter().enumerate().map(|(i,p)|
                json!({"mouse":[p.x,p.y],"pressure":1.,"time":i as f32/60.,"is_start":i==0||polygon})).collect();
            if !stroke.is_empty() {
                cx.client.op_in("gpencil.annotate",json!({"mode":mode,"stroke":stroke}),crate::client::OpContext{
                    area:cx.area,region:"PREVIEW",exec:"EXEC_DEFAULT",members:json!({"event":{"annotation_live":true}}),
                });
            }
        }
    }

    fn draw(&self, p:&egui::Painter, tool:Tool, at:Option<Pos2>) {
        let stroke=Stroke::new(3.,Color32::from_rgb(97,156,199));
        if tool==Tool::AnnotateErase {
            if let Some(at)=at { p.circle_stroke(at,25.,Stroke::new(1.,Color32::from_gray(174))); }
        } else if tool.annotation().is_some() {
            if self.points.len()>1 { p.add(egui::Shape::line(self.points.clone(),stroke)); }
            if let Some((&last,at))=self.points.last().zip(at).filter(|_|tool==Tool::AnnotatePoly) {
                p.line_segment([last,at],stroke);
            }
        }
    }
}

fn annotation_motion(raw:impl IntoIterator<Item=Vec2>)->Vec<Vec2> {
    let mut raw=raw.into_iter();
    let Some(first)=raw.next() else{return Vec::new();};
    let mut samples=vec![first];
    let add=|samples:&mut Vec<Vec2>,p:Vec2|{
        let delta=p-*samples.last().unwrap();
        let x=delta.x.abs().trunc();
        let y=delta.y.abs().trunc();
        if x>1. && y>1. || x*x+y*y>4. {samples.push(p);}
    };
    for next in raw {
        let start=*samples.last().unwrap();
        // Blender fills gaps with positions between the last accepted sample and the next event.
        let end=next+Vec2::splat(1.);
        let length=(end-start).length();
        let slices=if length<=2. {2}else if length>=10. {2+((length-1.)/10.) as u32}else{1};
        let step=1./slices as f32;
        for i in 1..slices {
            let a=step*i as f32;
            let interpolated=start*(1.-a)+end*a;
            add(&mut samples,next-(end-interpolated));
        }
        add(&mut samples,next);
    }
    samples
}

#[derive(Default)]
struct PreviewOverlay {
    areas:[[f32;2];4],
    guides:[bool;8],
    color:Color32,
    cursor:Option<[f32;2]>,
}

impl PreviewOverlay {
    fn parse(v:&Value)->Self {
        let component=|i:usize| v["color"][i].as_f64().filter(|n|n.is_finite()).unwrap_or(1.).clamp(0.,1.);
        let [r,g,b,a]=std::array::from_fn(|i|(component(i)*255.).round() as u8);
        Self {areas:std::array::from_fn(|i|pair(&v["areas"][i]).unwrap_or_default()),
            guides:std::array::from_fn(|i|v["guides"][i]==true),
            color:Color32::from_rgba_unmultiplied(r,g,b,a),cursor:pair(&v["cursor"])}
    }

    fn draw(&self,p:&egui::Painter,shot:Rect,playing:bool){
        if shot.width()<=0.||shot.height()<=0.{return;}
        for [x,y] in self.areas.into_iter().filter(|m|*m!=[0.;2]){
            let safe=shot.shrink2(shot.size()*vec2(x,y)*0.5);
            p.rect_stroke(safe,0.,Stroke::new(1.,Color32::from_gray(128)),StrokeKind::Middle);
        }
        let at=|x:f32,y:f32|pos2(shot.left()+x*shot.width(),shot.bottom()-y*shot.height());
        let line=|a:[f32;2],b:[f32;2]|p.line_segment([at(a[0],a[1]),at(b[0],b[1])],Stroke::new(1.,self.color));
        let grid=|f|{line([0.,f],[1.,f]);line([f,0.],[f,1.]);};
        if self.guides[0]{grid(0.5);}
        if self.guides[1]{line([0.,0.],[1.,1.]);line([0.,1.],[1.,0.]);}
        for (shown,f) in [(self.guides[2],1./3.),(self.guides[3],0.381_966)]{
            if shown {grid(f);grid(1.-f);}
        }
        let wide=shot.width()>shot.height();
        let ratio=if wide{shot.height()/shot.width()}else{shot.width()/shot.height()};
        for i in 4..8 {
            if !self.guides[i]{continue;}
            let offset=if i<6{ratio*ratio}else{0.381_966};
            let flip=|[x,y]:[f32;2]|if i%2==0{[x,y]}else if wide{[x,1.-y]}else{[1.-x,y]};
            line(flip([0.,0.]),flip([1.,1.]));
            if wide {
                line(flip([1.,0.]),flip([1.-offset,1.]));
                line(flip([0.,1.]),flip([offset,0.]));
            }else{
                line(flip([1.,0.]),flip([0.,offset]));
                line(flip([0.,1.]),flip([1.,1.-offset]));
            }
        }
        if !playing&&let Some([x,y])=self.cursor{
            let center=at(x+0.5,y+0.5);
            let stroke=Stroke::new(1.,Color32::WHITE);
            p.circle_stroke(center,7.,Stroke::new(1.,Color32::RED));
            for axis in [vec2(1.,0.),vec2(0.,1.)]{
                p.line_segment([center-12.*axis,center-3.*axis],stroke);
                p.line_segment([center+3.*axis,center+12.*axis],stroke);
            }
        }
    }
}

impl Model {
    fn parse(v:&Value)->Self {
        let rows:Vec<_>=items(&v["strips"]).filter_map(Strip::parse).collect();
        let channels=items(&v["channels"]).filter_map(|c|Some((c[0].as_u64()? as usize,Channel {
            name:c[1].as_str()?.to_owned(),lock:c[2].as_bool().unwrap_or(false),mute:c[3].as_bool().unwrap_or(false),
            index:c[4].as_u64()? as usize,
        }))).collect();
        let index=Spatial::new(rows.iter().enumerate().map(|(i,s)|(i,Bounds{x:s.range,y:[s.channel as f32;2]})));
        let active=rows.iter().position(|s|s.active);
        let render=pair(&v["render"]).filter(|[w,h]|*w>0.&&*h>0.).unwrap_or([1920.,1080.]);
        let tools=std::array::from_fn(|i|v["tools"][i].as_str().unwrap_or("").to_owned());
        Self {has_scene:yes(v,"hasScene"),rows,index,channels,active,thumbnails:text(v,"thumbnails").to_owned(),waveforms:text(v,"waveforms").to_owned(),render,tools,
            drawn:Outlines::parse(&v["drawn"],yes(v,"outlines")),display:Display::parse(text(v,"display")),
            frame_type:text(v,"frameType").to_owned(),gizmo:yes(v,"gizmo"),navigate:yes(v,"navigate"),
            zoom_input:std::array::from_fn(|i|v["zoomInput"][i].as_bool().unwrap_or(false)),
            annotations:items(&v["annotations"]).filter_map(Annotation::parse).collect(),grid:yes(v,"grid"),cache:yes(v,"cache"),
            half:yes(v,"half"),names:yes(v,"names"),text_editing:yes(v,"textEditing"),overlay:PreviewOverlay::parse(&v["previewOverlay"]),
            duration:yes(v,"duration"),offsets:yes(v,"offsets"),proxy:match text(v,"proxy"){
                "PROXY_25"=>25,"PROXY_50"=>50,"PROXY_75"=>75,"PROXY_100"=>100,_=>0,
            },
            aspect:render[0]/render[1]}
    }
    fn locked(&self,s:&Strip)->bool {s.lock||self.channels.get(&s.channel).is_some_and(|c|c.lock)}
}

#[derive(Clone, Copy)]
enum Gesture { Slide(Option<Pos2>), Retime{strip:usize,frame:f32,selected:bool}, Box }

#[derive(Clone,Copy,PartialEq,Eq)]
enum Tool { Box,Tweak,Lasso,Circle,Blade,Slip,Cursor,Sample,Move,Rotate,Scale,Transform,
    Annotate,AnnotateLine,AnnotatePoly,AnnotateErase }

impl Tool {
    fn name(self)->&'static str{
        match self{Self::Box=>"Select Box",Self::Tweak=>"Tweak",Self::Lasso=>"Select Lasso",Self::Circle=>"Select Circle",
            Self::Blade=>"Blade",Self::Slip=>"Slip",Self::Cursor=>"Cursor",Self::Sample=>"Sample",
            Self::Move=>"Move",Self::Rotate=>"Rotate",Self::Scale=>"Scale",Self::Transform=>"Transform",
            Self::Annotate=>"Annotate",Self::AnnotateLine=>"Annotate Line",Self::AnnotatePoly=>"Annotate Polygon",Self::AnnotateErase=>"Annotate Eraser"}
    }

    /// Blender's tool identifier, as `wm.tool_set_by_id` stores it on the workspace.
    fn id(self)->&'static str{
        match self{Self::Box=>"builtin.select_box",Self::Tweak=>"builtin.select",Self::Lasso=>"sequencer.select_lasso",
            Self::Circle=>"sequencer.select_circle",Self::Blade=>"builtin.blade",Self::Slip=>"builtin.slip",
            Self::Cursor=>"builtin.cursor",Self::Sample=>"builtin.sample",Self::Move=>"builtin.move",
            Self::Rotate=>"builtin.rotate",Self::Scale=>"builtin.scale",Self::Transform=>"builtin.transform",
            Self::Annotate=>"builtin.annotate",Self::AnnotateLine=>"builtin.annotate_line",
            Self::AnnotatePoly=>"builtin.annotate_polygon",Self::AnnotateErase=>"builtin.annotate_eraser"}
    }

    fn from_id(id:&str)->Self{
        [Self::Tweak,Self::Lasso,Self::Circle,Self::Blade,Self::Slip,Self::Cursor,Self::Sample,Self::Move,Self::Rotate,
            Self::Scale,Self::Transform,Self::Annotate,Self::AnnotateLine,Self::AnnotatePoly,Self::AnnotateErase]
            .into_iter().find(|tool|tool.id()==id).unwrap_or(Self::Box)
    }

    fn image(self, ui: &Ui) -> egui::Image<'static> {
        let shared = match self {
            Self::Tweak => Some(0), Self::Box => Some(1), Self::Circle => Some(2), Self::Lasso => Some(3),
            Self::Cursor => Some(4), Self::Move => Some(5), Self::Rotate => Some(6), Self::Scale => Some(7),
            Self::Transform => Some(8), _ => None,
        };
        if let Some(cell) = shared { return crate::layout_data::icons::tool(ui, cell, self.name()); }
        let cell = match self {
            Self::Blade=>0.,Self::Slip=>1.,Self::Sample=>2.,Self::Annotate=>3.,Self::AnnotateLine=>4.,
            Self::AnnotatePoly=>5.,Self::AnnotateErase=>6.,_=>unreachable!(),
        };
        sequence_tool_icon(ui, cell, self.name())
    }

    fn annotation(self)->Option<&'static str> {
        Some(match self {
            Self::Annotate=>"DRAW",Self::AnnotateLine=>"DRAW_STRAIGHT",Self::AnnotatePoly=>"DRAW_POLY",
            Self::AnnotateErase=>"ERASER",_=>return None,
        })
    }

    fn set(self, cx:&mut Cx<'_>, selected:&mut Self, region:&str) {
        *selected=self;
        op(cx,"wm.tool_set_by_id",json!({"name":self.id(),"space_type":"SEQUENCE_EDITOR"}),region);
    }

    fn buttons(ui:&mut Ui,cx:&mut Cx<'_>,selected:&mut Self,preview:bool,combined:bool) {
        const ANNOTATION: &[Tool] = &[Tool::Annotate,Tool::AnnotateLine,Tool::AnnotatePoly,Tool::AnnotateErase];
        let groups: &[&[Self]] = if preview {
            &[&[Self::Tweak,Self::Box,Self::Circle,Self::Lasso], &[Self::Cursor], &[],
                &[Self::Move], &[Self::Rotate], &[Self::Scale], &[Self::Transform], &[], &[Self::Sample], ANNOTATION]
        } else if combined {
            &[&[Self::Box], ANNOTATION, &[], &[Self::Blade]]
        } else {
            &[&[Self::Box,Self::Circle,Self::Lasso], &[Self::Blade], &[Self::Slip]]
        };
        let region = if preview { "PREVIEW" } else { "WINDOW" };
        ui.spacing_mut().item_spacing.y = 1.;
        for group in groups {
            let Some(&first) = group.first() else { ui.add_space(5.); continue; };
            let current = if group.contains(selected) { *selected } else { first };
            let active = *selected == current;
            let size = vec2(38., 33.);
            let icon = current.image(ui);
            let button = ui.add_sized(size, egui::Button::image(icon).selected(active).frame(active))
                .on_hover_text(current.name());
            if group.len() == 1 {
                if button.clicked() { current.set(cx, selected, region); }
                continue;
            }
            let corner = button.rect.right_bottom() - vec2(2., 2.);
            ui.painter().add(egui::Shape::convex_polygon(vec![corner, corner - vec2(5., 0.),
                corner - vec2(0., 5.)], ui.visuals().weak_text_color(), Stroke::NONE));
            let hold_id=button.id.with("tool-group-hold");
            let now=ui.input(|i|i.time);
            let (pressed,held)=ui.input(|i|(i.pointer.button_pressed(PointerButton::Primary),
                i.pointer.button_down(PointerButton::Primary)));
            if pressed && button.is_pointer_button_down_on() {
                ui.data_mut(|d| d.insert_temp(hold_id, now));
            }
            let held_at=ui.data(|d| d.get_temp::<f64>(hold_id));
            let corner_clicked=button.clicked()&&button.interact_pointer_pos().is_some_and(|p|
                Rect::from_min_max(corner-Vec2::splat(10.),button.rect.max).contains(p));
            let fire=corner_clicked || held && button.is_pointer_button_down_on() && held_at.is_some_and(|t|now-t>=0.3);
            if let Some(t)=held_at {
                if fire || !held { ui.data_mut(|d|d.remove_temp::<f64>(hold_id)); }
                else { ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((0.3-(now-t)).max(0.))); }
            }
            if button.clicked() && !fire && !egui::Popup::is_id_open(ui.ctx(),egui::Popup::default_response_id(&button)) {
                current.set(cx, selected, if current.annotation().is_some() { "PREVIEW" } else { region });
            }
            egui::Popup::menu(&button).align(egui::emath::RectAlign::RIGHT_START)
                .open_memory(fire.then_some(egui::SetOpenCommand::Bool(true))).show(|ui| {
                    ui.horizontal(|ui| for &tool in *group {
                        let icon=tool.image(ui);
                        if ui.add(egui::Button::image(icon).selected(tool==*selected)).on_hover_text(tool.name()).clicked() {
                            tool.set(cx, selected, if tool.annotation().is_some() { "PREVIEW" } else { region });
                            ui.close();
                        }
                    });
                });
        }
    }

    fn shape(self,ui:&Ui,response:&egui::Response,cx:&mut Cx<'_>,path:&mut Vec<Pos2>,map:impl Fn(Pos2)->Option<[i32;2]>,
        region:&str)
    {
        let (mods,cancel,origin)=ui.input(|i|(i.modifiers,i.key_pressed(egui::Key::Escape),i.pointer.press_origin()));
        let mode=if mods.shift{"ADD"}else if mods.ctrl{"SUB"}else{"SET"};
        if cancel{path.clear();return;}
        let Some(p)=response.interact_pointer_pos() else{return;};
        if self==Self::Circle {
            if response.drag_started_by(PointerButton::Primary){path.clear();path.push(origin.unwrap_or(p));}
            if !path.is_empty()&&path.last()!=Some(&p){path.push(p);}
            if response.clicked_by(PointerButton::Primary)||response.drag_stopped_by(PointerButton::Primary){
                if let Some([x,y])=map(p){
                    let locations=path.iter().filter_map(|at|map(*at)).map(|[x,y]|json!({"x":x,"y":y})).collect::<Vec<_>>();
                    let mut members=event([x,y],mods);
                    members["event"]["path"]=json!(locations);
                    invoke(cx,"sequencer.select_circle",json!({"x":x,"y":y,"radius":25,"wait_for_input":false,
                        "mode":mode,"ignore_connections":mods.alt}),region,members);
                }
                path.clear();
            }
            return;
        }
        if response.drag_started_by(PointerButton::Primary){
            path.clear();
            path.push(origin.unwrap_or(p));
        }
        if path.is_empty(){return;}
        if self==Self::Lasso {
            if path.last().is_some_and(|last|last.distance_sq(p)>=1.){path.push(p);}
        }else if path.len()==1{path.push(p);}else{path[1]=p;}
        if !response.drag_stopped_by(PointerButton::Primary){return;}
        let first=path.first().copied();
        match self{
            Self::Lasso if path.len()>=3=>{
                let points:Vec<_>=path.iter().copied().filter_map(&map).map(|xy|json!({"loc":xy})).collect();
                if points.len()>=3{op(cx,"sequencer.select_lasso",json!({"path":points,"mode":mode}),region);}
            }
            Self::Blade|Self::Box=>{
                if let Some(([ax,ay],[bx,by]))=first.and_then(&map).zip(map(p)){
                    let id=if self==Self::Blade{"sequencer.box_blade"}else{"sequencer.select_box"};
                    let mut args=json!({"xmin":ax.min(bx),"xmax":ax.max(bx),"ymin":ay.min(by),"ymax":ay.max(by),
                        "ignore_connections":mods.alt});
                    if self==Self::Blade{args["remove_gaps"]=json!(!mods.shift);}
                    else{args["mode"]=json!(mode);}
                    op(cx,id,args,region);
                }
            }
            _=>{}
        }
        path.clear();
    }
}

pub struct Sequence {
    space:Space,
    area:Option<usize>, meta:Meta, meta_rev:Option<u64>, model:Model, model_rev:Option<u64>,
    view:View,drag:Option<(Gesture,Pos2)>,media:Media,
    image:FrameImage, reference:FrameImage,
    error:Option<String>,preview_pan:Option<Pos2>,split:Option<f32>,tool:Tool,preview_tool:Tool,
    sidebar_tab:String,navigation:Navigation,preview_zoom_span:Option<Vec2>,
    tool_path:Vec<Pos2>,preview_path:Vec<Pos2>,modal:Option<(SequenceModal,ModalDrag)>,
    box_gesture:Option<crate::timeline::BoxGesture>,
    annotation:AnnotationGesture,
}

#[derive(Clone,Copy)]
enum SequenceModal {
    Slide, Slip{keys:bool,cursor:bool,ignore_connections:bool}, Extend,
    Preview{kind:PreviewTransform,cursor:bool,origin:bool},
}

#[derive(Clone,Copy)]
enum PreviewTransform { Move, Rotate, Scale, Mirror }

impl PreviewTransform {
    fn spec(self)->(&'static str,&'static str) {
        match self {Self::Move=>("transform.translate","Move"),Self::Rotate=>("transform.rotate","Rotate"),
            Self::Scale=>("transform.resize","Scale"),Self::Mirror=>("transform.mirror","Mirror")}
    }
}

impl Sequence {
    pub fn new(space:Space)->Self {
        Self{space,area:None,meta:Meta::default(),meta_rev:None,model:Model::default(),model_rev:None,
            view:View::default(),drag:None,media:Media::default(),image:FrameImage::default(),
            reference:FrameImage::default(),error:None,preview_pan:None,split:None,sidebar_tab:String::new(),
            navigation:Navigation::default(),preview_zoom_span:None,
            tool:Tool::Box,preview_tool:Tool::Box,tool_path:Vec::new(),preview_path:Vec::new(),modal:None,box_gesture:None,
            annotation:AnnotationGesture::default()}
    }

    fn refresh(&mut self,cx:&mut Cx<'_>) {
        if self.area!=Some(cx.area) {
            self.area=Some(cx.area);self.meta_rev=None;self.model_rev=None;
            self.image=FrameImage::default();self.reference=FrameImage::default();
            self.preview_pan=None;self.split=None;self.view=View::default();self.media=Media::default();self.sidebar_tab.clear();
            self.modal=None;self.box_gesture=None;self.annotation.points.clear();self.navigation=Navigation::default();self.preview_zoom_span=None;
        }
        self.error=self.meta.read(cx.client,cx.area,&mut self.meta_rev);
        if self.model_rev==Some(cx.client.revision()) || self.meta.playing&&self.model_rev.is_some(){return;}
        let key=format!("timeline/sequence/rows/{}",cx.area);
        match cx.client.query_versioned(&key,QUERY,json!({"area":cx.area})) {
            Some((r,Ok(v))) if Some(r)!=self.model_rev=>{
                self.model=Model::parse(v);self.model_rev=Some(r);
                let combined=self.meta.view=="SEQUENCER_PREVIEW";
                self.tool=Tool::from_id(&self.model.tools[if combined{2}else{0}]);
                self.preview_tool=Tool::from_id(&self.model.tools[if combined{2}else{1}]);
            }
            Some((_,Err(e)))=>self.error=Some(e.clone()),_=>{}
        }
    }

    fn gizmo(&self,shot:Rect)->Option<Gizmo> {
        let (translate,rotate,scale)=match self.preview_tool {
            Tool::Move=>(true,false,false),Tool::Rotate=>(false,true,false),Tool::Scale=>(false,false,true),
            Tool::Transform=>(true,true,true),_=>return None,
        };
        if !self.model.gizmo||self.meta.playing||self.meta.view!="PREVIEW"||self.model.display!=Display::Image {return None;}
        let pivot=self.model.drawn.pivot(shot.center(),shot.width()/self.model.render[0].max(1.))?;
        Some(Gizmo{pivot,translate,rotate,scale})
    }

    fn preview_navigation(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,rect:Rect) {
        if !self.model.has_scene||!self.model.navigate {
            self.navigation=Navigation::default();self.preview_zoom_span=None;return;
        }
        let Some((view,_))=self.meta.preview_bounds() else{return;};
        let span=vec2(view.x[1]-view.x[0],view.y[1]-view.y[0]);
        let [scale_axis,horizontal,invert]=self.model.zoom_input;
        let initial=self.preview_zoom_span.unwrap_or(span);
        let mut current=initial;
        let result=self.navigation.draw_motion(ui,rect,|zoom,last,at|{
            if !zoom{return;}
            // View2D's aspect-locked preview scales both axes on every motion event.
            let delta=if scale_axis{at.distance(rect.center())-last.distance(rect.center())}
                else if horizontal{at.x-last.x}else{last.y-at.y};
            let factor=0.01*if invert{-delta}else{delta};
            current *= 1.-2.*factor;
        });
        if current!=initial {
            let zoom=(initial-current)*0.5;
            op(cx,"view2d.zoom",json!({"deltax":zoom.x,"deltay":zoom.y,"use_cursor_init":false}),"PREVIEW");
        }
        self.preview_zoom_span=self.navigation.delta(ui).filter(|(zoom,_)|*zoom).map(|_|current);
        if let Some((false,delta))=result {
            let center=vec2(view.x[0],view.y[0])+span*0.5;
            let scale=(rect.width()/span.x).min(rect.height()/span.y).max(f32::EPSILON);
            if let (Some(a),Some(b))=(self.meta.preview_pixel(center.x,center.y),self.meta.preview_pixel(center.x-delta.x/scale,center.y+delta.y/scale)){
                op(cx,"view2d.pan",json!({"deltax":b[0]-a[0],"deltay":b[1]-a[1]}),"PREVIEW");
            }
        }
    }

    fn preview(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,rect:Rect) {
        cx.register_region("PREVIEW",rect);
        let p=ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        p.rect_filled(rect,0.,Color32::BLACK);
        let aspect=self.model.aspect.max(f32::EPSILON);
        let height=(rect.width()/aspect).min(rect.height());
        let width=height*aspect;
        let img=ui.interact(rect,ui.id().with("sequence-preview"),egui::Sense::click_and_drag());
        if self.meta.view=="PREVIEW"&&img.hovered()&&ui.input(|i|i.modifiers.is_none()&&i.pointer.button_pressed(PointerButton::Extra1)){
            op(cx,"sequencer.view_selected",json!({}),"PREVIEW");
        }
        let (mods,origin,cancel)=ui.input(|i|(i.modifiers,i.pointer.press_origin(),i.key_pressed(egui::Key::Escape)));
        if cancel{self.preview_pan=None;}
        if img.drag_started_by(PointerButton::Middle){self.preview_pan=origin;}
        let pan=self.preview_pan.zip(img.interact_pointer_pos()).map_or(Vec2::ZERO,|(a,b)|b-a);
        let mut shot=Rect::from_center_size(rect.center(),vec2(width,height));
        if let Some((view,total))=self.meta.preview_bounds() {
            let span=vec2(view.x[1]-view.x[0],view.y[1]-view.y[0]);
            let center=vec2(view.x[0],view.y[0])+span*0.5;
            let scale=(rect.width()/span.x).min(rect.height()/span.y).max(f32::EPSILON);
            let point=|x,y|rect.center()+vec2(x-center.x,center.y-y)*scale;
            shot=Rect::from_two_pos(point(total.x[0],total.y[0])+pan,point(total.x[1],total.y[1])+pan);
            if img.drag_stopped_by(PointerButton::Middle)&&self.preview_pan.take().is_some()&&pan!=Vec2::ZERO
                && let (Some(a),Some(b))=(self.meta.preview_pixel(center.x,center.y),self.meta.preview_pixel(center.x-pan.x/scale,center.y+pan.y/scale))
            {
                op(cx,"view2d.pan",json!({"deltax":b[0]-a[0],"deltay":b[1]-a[1]}),"PREVIEW");
            }
            // Modal transforms need the whole editor, so they run before the pointer closures borrow it.
            let modal=self.preview_modal(ui,cx,&p,shot,scale);
            let transform=|at:Pos2| [center.x+(at.x-rect.center().x)/scale,center.y-(at.y-rect.center().y)/scale];
            let pixel=|at:Pos2| {let [x,y]=transform(at);self.meta.preview_pixel(x,y)};
            if modal {
            }else if self.preview_tool.annotation().is_some() {
                self.annotation.input(ui,cx,&img,self.preview_tool,pixel);
            }else if self.model.text_editing && self.model.active.is_some_and(|i|{
                let strip=&self.model.rows[i];
                self.meta.frame>=strip.range[0]&&self.meta.frame<strip.range[1]
            }) {
                if img.hovered()&&!ui.ctx().egui_wants_keyboard_input(){
                    let text=ui.input(|i|i.events.iter().filter_map(|event|match event{
                        egui::Event::Text(text)=>Some(text.as_str()),_=>None
                    }).collect::<String>());
                    if !text.is_empty(){op(cx,"sequencer.text_insert",json!({"string":text}),"PREVIEW");}
                }
                let drag=img.drag_stopped_by(PointerButton::Primary);
                if (drag||img.clicked_by(PointerButton::Primary))
                    &&let Some(end)=img.interact_pointer_pos().and_then(pixel)
                {
                    let begin=if drag{origin.and_then(pixel).unwrap_or(end)}else{end};
                    let mut members=event(begin,mods);
                    if drag {
                        members["event"]["end_mouse_region_x"]=json!(end[0]);
                        members["event"]["end_mouse_region_y"]=json!(end[1]);
                    }
                    invoke(cx,"sequencer.text_cursor_set",json!({"select_text":mods.shift}),"PREVIEW",members);
                }
            }else if self.preview_tool==Tool::Cursor &&
                (img.clicked_by(PointerButton::Primary)||img.drag_stopped_by(PointerButton::Primary))&&let Some(at)=img.interact_pointer_pos()
            {
                op(cx,"sequencer.cursor_set",json!({"location":transform(at)}),"PREVIEW");
            }else if self.preview_tool==Tool::Sample&&img.clicked_by(PointerButton::Primary)
                &&let Some(at)=img.interact_pointer_pos().and_then(pixel)
            {
                let mut members=event(at,mods);
                members["event"]["end_mouse_region_x"]=json!(at[0]);
                members["event"]["end_mouse_region_y"]=json!(at[1]);
                invoke(cx,"sequencer.sample",json!({}),"PREVIEW",members);
            }else if self.meta.view=="PREVIEW"&&matches!(self.preview_tool,Tool::Tweak|Tool::Move|Tool::Rotate|Tool::Scale|Tool::Transform){
                // Click selects (the fallback tool); dragging runs the tool's transform.
                if img.clicked_by(PointerButton::Primary)&&let Some([x,y])=img.interact_pointer_pos().and_then(pixel){
                    op(cx,"sequencer.select",json!({"mouse_x":x,"mouse_y":y,"extend":mods.shift,"toggle":mods.shift,
                        "deselect_all":!mods.shift,"wait_to_deselect_others":false,"ignore_connections":mods.alt}),"PREVIEW");
                }
                if img.drag_started_by(PointerButton::Primary)&&self.modal.is_none()&&let Some(at)=origin {
                    let (kind,axis)=match self.gizmo(shot).and_then(|gizmo|gizmo.hit(at)) {
                        Some((GizmoAction::Move,axis))=>(PreviewTransform::Move,axis),
                        Some((GizmoAction::Scale,axis))=>(PreviewTransform::Scale,axis),
                        Some((GizmoAction::Rotate,axis))=>(PreviewTransform::Rotate,axis),
                        None=>(match self.preview_tool{Tool::Rotate=>PreviewTransform::Rotate,Tool::Scale=>PreviewTransform::Scale,
                            _=>PreviewTransform::Move},None),
                    };
                    self.modal=Some((SequenceModal::Preview{kind,cursor:false,origin:false},
                        ModalDrag::new(Some(at),Some(PointerButton::Primary)).along(axis)));
                }
            }else if self.meta.view=="PREVIEW"{
                self.preview_tool.shape(ui,&img,cx,&mut self.preview_path,pixel,"PREVIEW");
                if self.preview_tool==Tool::Box&&img.clicked_by(PointerButton::Primary)&&let Some([x,y])=img.interact_pointer_pos().and_then(pixel){
                    op(cx,"sequencer.select",json!({"mouse_x":x,"mouse_y":y,"extend":mods.shift,"toggle":mods.shift,
                        "deselect_all":!mods.shift,"wait_to_deselect_others":false,"ignore_connections":mods.alt}),"PREVIEW");
                }
            }
        }
        if self.preview_tool.annotation().is_none() {
            self.annotation.points.clear();
            img.context_menu(|ui|entries(ui,cx,"SEQUENCER_MT_preview_context_menu","PREVIEW"));
        }
        if self.model.rows.is_empty() {
            self.draw_annotations(&p,rect,pan,img.hover_pos());
            self.preview_navigation(ui,cx,rect);
            return;
        }
        let size=[width,height].map(|v|(v*ui.ctx().pixels_per_point()).round().clamp(1.,2048.) as u32);
        let frame=self.meta.frame.floor() as i32;
        let subframe=self.meta.frame-frame as f32;
        // The overlay frame replaces the image, fills a rectangle of it, or is the current frame.
        let offset=self.model.drawn.offset.filter(|_|self.model.frame_type!="CURRENT");
        let replace=self.model.frame_type=="REFERENCE";
        let shown=frame+offset.filter(|_|replace).unwrap_or(0);
        let key=(cx.client.revision(),self.meta.area_uid,shown,subframe.to_bits(),size);
        let display=self.model.display;
        self.image.update(ui,cx,"sequence-preview",key,display);
        let uv=Rect::from_min_max(Pos2::ZERO,pos2(1.,1.));
        if let Some(texture)=&self.image.texture {
            if display==Display::Image {p.image(texture.id(),shot,uv,Color32::WHITE);}
            else{draw_scope(&p,shot,texture,display);}
        }
        if let Some(offset)=offset.filter(|_|!replace&&display==Display::Image) {
            let key=(key.0,key.1,frame+offset,key.3,key.4);
            self.reference.update(ui,cx,"sequence-reference",key,display);
            let [x0,x1,y0,y1]=self.model.drawn.rect;
            if let Some(texture)=&self.reference.texture&&x1>x0&&y1>y0 {
                let part=Rect::from_min_max(pos2(x0,1.-y1),pos2(x1,1.-y0));
                let at=|x:f32,y:f32|pos2(shot.left()+x*shot.width(),shot.top()+y*shot.height());
                p.image(texture.id(),Rect::from_min_max(at(part.min.x,part.min.y),at(part.max.x,part.max.y)),part,Color32::WHITE);
            }
        }
        if display==Display::Image {
            self.model.overlay.draw(&p,shot,self.meta.playing);
            if !self.meta.playing && self.meta.view=="PREVIEW" {
                self.model.drawn.draw(&p,shot.center(),shot.width()/self.model.render[0].max(1.),SELECTED);
            }
        }
        self.draw_annotations(&p,rect,pan,img.hover_pos());
        draw_tool_path(&p,self.preview_tool,&self.preview_path);
        if let Some(gizmo)=self.gizmo(shot).filter(|_|self.modal.is_none()) {gizmo.draw(&p);}
        if let Some(error)=&self.image.error {
            p.text(rect.center(),Align2::CENTER_CENTER,error,FontId::proportional(12.),ui.visuals().error_fg_color);
        }
        self.preview_navigation(ui,cx,rect);
    }

    fn draw_annotations(&self,p:&egui::Painter,rect:Rect,pan:Vec2,at:Option<Pos2>) {
        if let Some((view,_))=self.meta.preview_bounds() {
            let span=vec2(view.x[1]-view.x[0],view.y[1]-view.y[0]);
            let center=vec2(view.x[0],view.y[0])+span*0.5;
            let scale=(rect.width()/span.x).min(rect.height()/span.y);
            for annotation in &self.model.annotations {
                annotation.draw(p,rect,|x,y|rect.center()+vec2(x-center.x,center.y-y)*scale+pan);
            }
        }
        self.annotation.draw(p,self.preview_tool,at);
    }

    fn labels(&self,ui:&mut Ui,cx:&mut Cx<'_>,c:&Canvas) {
        let lo=(c.value(c.body.bottom()).floor() as usize).max(1);
        let hi=(c.value(c.body.top()).ceil() as usize).min(MAX_CHANNELS);
        for ch in (lo..=hi).rev() {
            let [top,bottom]=[c.y(ch as f32+1.),c.y(ch as f32)];
            if c.label.width()<40. || !c.label.y_range().contains((top+bottom)*0.5) || bottom-top<12. {continue;}
            let mut row=c.row_label_range(ui,ch,[top,bottom],10.);
            let channel=self.model.channels.get(&ch);
            if let Some(s)=channel {
                let parent=format!("C.sequencer_scene.sequence_editor.channels[{}]",s.index);
                let toggle=|ui:&mut Ui,icon,tip|{
                    crate::layout_data::icons::image(ui,icon).is_some_and(|img|
                        ui.add_sized(vec2(14.,16.),egui::Button::image(img.fit_to_exact_size(vec2(12.,12.))).frame(false))
                            .on_hover_text(tip).clicked())
                };
                if toggle(&mut row,if s.lock{"LOCKED"}else{"UNLOCKED"},format!("{} channel {ch}",if s.lock{"Unlock"}else{"Lock"})){
                    cx.client.set(&parent,"lock",json!(!s.lock));
                }
                if toggle(&mut row,if s.mute{"CHECKBOX_DEHLT"}else{"CHECKBOX_HLT"},format!("{} channel {ch}",if s.mute{"Unmute"}else{"Mute"})){
                    cx.client.set(&parent,"mute",json!(!s.mute));
                }
            }
            let r=row.available_rect_before_wrap();
            let id=row.id().with(("sequencer-channel-name",ch));
            if let Some(mut text)=row.data(|data|data.get_temp::<String>(id)) {
                let edit=row.put(r,egui::TextEdit::singleline(&mut text).id(id.with("edit")));
                let (enter,cancel)=row.input(|i|(i.key_pressed(egui::Key::Enter),i.key_pressed(egui::Key::Escape)));
                if enter||cancel||edit.lost_focus() {
                    if !cancel&&let Some(channel)=channel.filter(|old|old.name!=text){
                        let owner=format!("C.sequencer_scene.sequence_editor.channels[{}]",channel.index);
                        cx.client.set(&owner,"name",json!(text));
                    }
                    row.data_mut(|data|data.remove_temp::<String>(id));
                }else{row.data_mut(|data|data.insert_temp(id,text));}
            }else{
                let text=channel.filter(|s|!s.name.is_empty()).map_or_else(||format!("Channel {ch}"),|s|s.name.clone());
                row.painter().text(r.left_center(),Align2::LEFT_CENTER,text,FontId::proportional(11.),Color32::from_gray(184));
                if row.interact(r,id,egui::Sense::click()).double_clicked()&&let Some(channel)=channel{
                    row.data_mut(|data|data.insert_temp(id,channel.name.clone()));
                    row.memory_mut(|memory|memory.request_focus(id.with("edit")));
                }
            }
        }
    }

    fn strips(&mut self,ui:&Ui,c:&Canvas,offset:[f32;2],retime:Option<(usize,f32,bool,f32)>) {
        let visible=Bounds{x:[c.bounds.x[0]-offset[0].abs(),c.bounds.x[1]+offset[0].abs()],
            y:[c.bounds.y[0].floor()-offset[1].abs(),c.bounds.y[1].floor()+offset[1].abs()]};
        let p=c.painter(ui);
        for index in self.model.index.visible(visible) {
            let s=&self.model.rows[index];
            let locked=self.model.locked(s);
            let moving=s.selected&&!locked;
            let left=s.range[0]+if moving&&!s.handles[1]{offset[0]}else{0.};
            let right=s.range[1]+if moving&&!s.handles[0]{offset[0]}else{0.};
            let [left,right]=if right<=left{if s.handles[0]{[right-1.,right]}else{[left,left+1.]}}else{[left,right]};
            let channel=s.channel as f32+if moving&&!s.handles.contains(&true){offset[1]}else{0.};
            let rect=Rect::from_min_max(pos2(c.x(left),c.y(channel+0.95)),pos2(c.x(right),c.y(channel+0.05)));
            if !rect.intersects(c.body) {continue;}
            let fill=s.fill();
            let border=if s.active {Color32::WHITE}else if s.selected{SELECTED_STRIP}else{Color32::from_black_alpha(64)};
            p.rect_filled(rect,4.,fill);
            let clip=p.with_clip_rect(rect.intersect(c.body));
            let wave=self.model.waveforms=="ALL_WAVEFORMS" || self.model.waveforms!="NO_WAVEFORMS"&&s.waveform;
            let title_height=(c.row_height*0.4).min(20.);
            let title_y=if rect.height()>20. { rect.top()+title_height*0.5 } else { rect.center().y };
            if let Some(solid)=s.solid.filter(|_|rect.height()>8.) {
                let content=Rect::from_min_max(pos2(rect.left()+2.,rect.top()+title_height),rect.max-vec2(2.,2.));
                if content.is_positive() { clip.rect_filled(content,1.,solid); }
            }
            let mut pad=5.;
            if wave&&s.kind=="SOUND"&&s.uid!=0 {
                let y=if self.model.half{rect.bottom()-3.}else{rect.center().y};
                let pixels=rect.intersect(c.body);
                let shift=if moving&&!s.handles.contains(&true){offset[0]}else{0.};
                let ratio=48000./f64::from(self.meta.fps);
                let sample=|x| (f64::from(c.time(x)-shift)*ratio).floor() as i64;
                let left=sample(pixels.left());
                let right=sample(pixels.right());
                let per_pixel=((right-left) as f64/f64::from(pixels.width().max(1.))).ceil().max(1.) as u32;
                let step=per_pixel.checked_next_power_of_two().unwrap_or(1<<31);
                let span=i64::from(step)*i64::from(WAVEFORM_BINS);
                for tile in left.div_euclid(span)..=right.div_euclid(span) {
                    let start=tile*span;
                    let request=Overview{area_uid:self.meta.area_uid,strip:s.uid,
                        kind:OverviewKind::Waveform{start_sample:start,samples_per_bin:step}};
                    let Some(peaks)=self.media.peaks(ui.ctx(),s.stamp,request)else{continue;};
                    for (i,&[low,high]) in peaks.iter().enumerate() {
                        let sample=start+(i as i64)*i64::from(step);
                        let x=c.x(((sample as f64+f64::from(step)*0.5)/ratio) as f32+shift);
                        if !pixels.x_range().contains(x)||low==high {continue;}
                        let h=(rect.height()-3.).max(0.);
                        let (low,high,scale)=if self.model.half{(0.,high.max(-low),h)}else{(low,high,h*0.5)};
                        clip.vline(x,y-high.min(1.)*scale..=y-low.max(-1.)*scale,
                            Stroke::new(1.,Color32::from_rgba_unmultiplied(226,255,229,160)));
                    }
                }
            } else if !self.model.thumbnails.is_empty()&&s.uid!=0&&matches!(s.kind.as_str(),"IMAGE"|"MOVIE"|"MOVIECLIP")&&rect.width()>32. {
                let wide=28.;
                let left=rect.left()+3.;
                let right=rect.right()-3.;
                let shift=if moving&&!s.handles.contains(&true){offset[0]}else{0.};
                let mut thumb=|x,at:f32|{
                    let thumbnail=Rect::from_min_size(pos2(x,rect.top()+1.),vec2(wide,(rect.height()-2.).max(0.)));
                    if !thumbnail.intersects(c.body){return;}
                    let frame=(c.time(at)-shift).floor().clamp(s.range[0],(s.range[1]-1.).max(s.range[0])) as i32;
                    let request=Overview{area_uid:self.meta.area_uid,strip:s.uid,kind:OverviewKind::Thumbnail{frame,size:[64,36]}};
                    if let Some(texture)=self.media.image(ui.ctx(),(s.stamp.0,s.stamp.1,self.model.proxy),request){
                        clip.image(texture.id(),thumbnail,Rect::from_min_max(Pos2::ZERO,pos2(1.,1.)),Color32::WHITE.gamma_multiply(0.75));
                    }
                };
                match self.model.thumbnails.as_str(){
                    "MIDDLE"=>thumb(rect.center().x-wide*0.5,rect.center().x),
                    "STRIP_ENDS"=>{
                        thumb(left,rect.left());
                        if right-left>=2.*wide {thumb(right-wide,rect.right());}
                        pad=35.;
                    }
                    _=>{
                        let first=((c.body.left()-left)/wide).floor().max(0.) as usize;
                        let last=((c.body.right().min(right)-left)/wide).ceil().max(0.) as usize;
                        for i in first..last {let x=left+i as f32*wide;thumb(x,x+wide*0.5);}
                        pad=35.;
                    }
                }
            }
            let threshold=if s.solid.is_some()||s.kind=="TEXT"||(s.kind=="SOUND"&&wave) {20.} else {8.};
            if rect.width()>16. && rect.height()>=threshold && (self.model.names||self.model.duration) {
                let text=match (self.model.names,self.model.duration) {
                    (true,true)=>std::borrow::Cow::Owned(format!("{} | {:.0}",s.name,right-left)),
                    (false,true)=>std::borrow::Cow::Owned(format!("{:.0}",right-left)),
                    _=>std::borrow::Cow::Borrowed(&*s.name),
                };
                clip.text(pos2(rect.left()+pad,title_y),Align2::LEFT_CENTER,text,FontId::proportional(11.),Color32::WHITE);
            }
            let hx=rect.width().mul_add(0.2,0.).min(5.);
            if !locked {
                for (i,x) in [rect.left(),rect.right()-hx].into_iter().enumerate(){
                    let h=Rect::from_min_size(pos2(x,rect.top()),vec2(hx,rect.height()));
                    p.rect_filled(h,1.,if s.handles[i]{SELECTED}else{Color32::from_black_alpha(55)});
                }
            }
            if s.show_timing {
                let pad=retime.map_or(0.,|(_,_,_,delta)|delta.abs());
                let lo=s.keys.partition_point(|k|k.frame<c.bounds.x[0]-pad);
                let hi=s.keys.partition_point(|k|k.frame<=c.bounds.x[1]+pad);
                let diamond=|frame:f32,flags:u32|{
                    let selected=flags&16!=0;
                    let moving=retime.filter(|&(strip,key,group,_)|!locked&&(group&&selected||strip==index&&key==frame));
                    let x=c.x(frame+moving.map_or(0.,|(_,_,_,d)|d));let y=rect.bottom()-3.;
                    let color=if selected||moving.is_some(){SELECTED}else if flags&15!=0{Color32::from_rgb(151,207,239)}else{Color32::WHITE};
                    clip.add(egui::Shape::convex_polygon(vec![pos2(x-3.,y),pos2(x,y-3.),pos2(x+3.,y),pos2(x,y+3.)],color,Stroke::NONE));
                };
                for key in &s.keys[lo..hi] {diamond(key.frame,key.flags);}
                if s.keys.is_empty(){for frame in s.range {diamond(frame,0);}}
            }
            if self.model.offsets&&s.start<s.range[0] {
                p.hline(c.x(s.start)..=rect.left(),rect.bottom()-1.,Stroke::new(1.,fill));
            }
            p.rect_stroke(rect,4.,Stroke::new(if s.selected {2.} else {1.},border),StrokeKind::Inside);
        }
    }

    fn hit_index(&self,c:&Canvas,p:Pos2)->Option<usize> {
        let f=c.time(p.x);let ch=c.value(p.y).floor();
        self.model.index.visible(Bounds{x:[f;2],y:[ch;2]}).max()
    }

    fn retime_hit(&self,c:&Canvas,p:Pos2)->Option<(usize,f32,bool)> {
        let i=self.hit_index(c,p)?;
        let strip=&self.model.rows[i];
        let y=c.y(strip.channel as f32+0.05)-3.;
        if !strip.show_timing||self.model.locked(strip)||(p.y-y).abs()>=6. {return None;}
        let lo=strip.keys.partition_point(|k|k.frame<c.time(p.x-7.));
        let mid=c.time(p.x);
        if strip.keys.is_empty() {
            let k=strip.range.into_iter().min_by(|a,b|(a-mid).abs().total_cmp(&(b-mid).abs()))?;
            return ((c.x(k)-p.x).abs()<7.).then_some((i,k,false));
        }
        strip.keys[lo..].iter().take_while(|k|k.frame<=c.time(p.x+7.))
            .min_by(|a,b|(a.frame-mid).abs().total_cmp(&(b.frame-mid).abs()))
            .map(|k|(i,k.frame,k.flags&16!=0))
    }

    fn point(&self,c:&Canvas,p:Pos2)->[i32;2] {sequence_pixel(&self.meta,c,p)}

    fn timeline_modal(&mut self,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas)->Option<[f32;2]>{
        use crate::keymap::ModalResult;
        let (mode,modal)=self.modal.as_mut()?;
        let mode=*mode;
        if matches!(mode,SequenceModal::Preview{..}){return Some([0.;2]);}
        let input=modal.sample(ui,c.body.center());
        let mut offset=[(c.time(input.pointer.x)-c.time(input.origin.x)).round(),(c.value(input.pointer.y)-c.value(input.origin.y)).round()];
        if let Some(axis)=input.axis{offset[1-axis]=0.;}
        if let Some(number)=input.number{offset=[0.;2];offset[input.axis.unwrap_or(0)]=number;}
        if !matches!(mode,SequenceModal::Slide){offset[1]=0.;}
        if !matches!(input.result,ModalResult::Pending){
            self.modal=None;
            if matches!(input.result,ModalResult::Confirm)&&offset!=[0.;2]{
                match mode {
                    SequenceModal::Slide=>op(cx,"transform.seq_slide",json!({"value":offset,"view2d_edge_pan":true}),"WINDOW"),
                    SequenceModal::Extend=>op(cx,"transform.transform",json!({"mode":"TIME_EXTEND",
                        "mirror":c.time(input.origin.x)<self.meta.frame.floor(),"value":[offset[0],0.,0.,0.]}),"WINDOW"),
                    SequenceModal::Slip{keys,cursor,ignore_connections}=>{
                        let [x,y]=self.point(c,input.origin);
                        cx.client.op_in("sequencer.slip",json!({"offset":offset[0] as i32,"slip_keyframes":keys,
                            "use_cursor_position":cursor,"ignore_connections":ignore_connections}),
                            crate::client::OpContext{area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members:event([x,y],egui::Modifiers::NONE)});
                    }
                    _=>{}
                }
            }
            return Some([0.;2]);
        }
        let name=match mode{SequenceModal::Slide=>"Slide",SequenceModal::Extend=>"Extend",_=>"Slip"};
        c.painter(ui).text(c.body.left_top()+vec2(8.,8.),Align2::LEFT_TOP,
            format!("{name}: {:.0} frames, {:.0} channels",offset[0],offset[1]),FontId::monospace(12.),SELECTED);
        Some(if matches!(mode,SequenceModal::Slide){offset}else{[0.;2]})
    }

    fn preview_modal(&mut self,ui:&Ui,cx:&mut Cx<'_>,p:&egui::Painter,shot:Rect,scale:f32)->bool {
        use crate::keymap::ModalResult;
        let Some((SequenceModal::Preview{kind,cursor,origin},modal))=self.modal.as_mut() else{return false;};
        let (kind,cursor,origin)=(*kind,*cursor,*origin);
        let sample=modal.sample(ui,shot.center());
        let (id,label)=kind.spec();
        let center=self.model.drawn.pivot(shot.center(),shot.width()/self.model.render[0].max(1.)).unwrap_or(shot.center());
        let a=sample.origin-center;
        let b=sample.pointer-center;
        let axis=sample.axis;
        let mut args=json!({});
        let value=match kind {
            PreviewTransform::Move=>{
                let d=(sample.pointer-sample.origin)/scale.max(f32::EPSILON);
                let mut v=[d.x,-d.y,0.];
                if let Some(axis)=axis{v[1-axis]=0.;}
                if let Some(number)=sample.number{v=[0.;3];v[axis.unwrap_or(0)]=number;}
                else if sample.snap {v=v.map(f32::round);}
                if cursor {
                    v[0]/=self.model.render[0].max(1.);
                    v[1]/=self.model.render[1].max(1.);
                    args["cursor_transform"]=json!(true);
                }
                if origin{args["translate_origin"]=json!(true);}
                json!(v)
            }
            PreviewTransform::Rotate=>{
                let mut angle=sample.number.map(f32::to_radians).unwrap_or_else(||(a.y*b.x-a.x*b.y).atan2(a.dot(b)));
                if sample.number.is_none()&&sample.snap{angle=(angle/0.08726646).round()*0.08726646;}
                json!(angle)
            }
            PreviewTransform::Scale=>{
                let mut factor=sample.number.unwrap_or_else(||b.length()/a.length().max(1.));
                if sample.number.is_none()&&sample.snap{factor=(factor*10.).round()/10.;}
                json!([if axis!=Some(1){factor}else{1.},if axis!=Some(0){factor}else{1.},1.])
            }
            PreviewTransform::Mirror=>{
                let axis=axis.unwrap_or(0);
                args["constraint_axis"]=json!([axis==0,axis==1,false]);
                Value::Null
            }
        };
        match sample.result {
            ModalResult::Pending=>{
                p.line_segment([sample.origin,sample.pointer],Stroke::new(1.,SELECTED));
                p.text(shot.left_top()+vec2(8.,8.),Align2::LEFT_TOP,
                    format!("{label}{}",axis.map_or("",|axis|if axis==0{" X"}else{" Y"})),FontId::monospace(12.),SELECTED);
            }
            ModalResult::Cancel=>self.modal=None,
            ModalResult::Confirm=>{
                self.modal=None;
                if !value.is_null(){args["value"]=value;}
                op(cx,id,args,"PREVIEW");
            }
        }
        true
    }

    fn pointer(&mut self,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas) {
        let r=&c.response;
        let (mods,origin,cancel)=ui.input(|i|(i.modifiers,i.pointer.press_origin(),i.key_pressed(egui::Key::Escape)));
        if self.tool==Tool::Slip {
            self.drag=None;
            if r.is_pointer_button_down_on()&&ui.input(|i|i.pointer.button_pressed(PointerButton::Primary))
                && let Some(at)=origin
            {
                self.modal=Some((SequenceModal::Slip{keys:true,cursor:true,ignore_connections:mods.alt},
                    ModalDrag::new(Some(at),Some(PointerButton::Primary))));
            }
            return;
        }
        if !matches!(self.tool,Tool::Box|Tool::Tweak) && self.tool.annotation().is_none(){
            self.drag=None;
            if self.tool==Tool::Blade&&r.clicked_by(PointerButton::Primary)&&let Some(at)=r.interact_pointer_pos(){
                invoke(cx,"sequencer.split",json!({"side":"NO_CHANGE","use_cursor_position":true,
                    "all_channels":mods.shift,"ignore_connections":mods.alt}),"WINDOW",event(self.point(c,at),mods));
            }
            let native=&self.meta;
            self.tool.shape(ui,r,cx,&mut self.tool_path,|p|Some(sequence_pixel(native,c,p)),"WINDOW");
            draw_tool_path(&c.painter(ui),self.tool,&self.tool_path);
            return;
        }
        if r.clicked_by(PointerButton::Secondary)&&mods.shift&&let Some(at)=r.interact_pointer_pos(){
            invoke(cx,"anim.change_frame",json!({"seq_solo_preview":true,"pass_through_on_strip_handles":false}),
                "WINDOW",event(self.point(c,at),mods));
        }
        if cancel {self.drag=None;}
        if r.clicked_by(PointerButton::Primary)&&let Some(p)=r.interact_pointer_pos(){
            let point=self.point(c,p);
            let [x,y]=self.retime_hit(c,p).map_or(point,|(i,f,_)|self.meta.retime_pixel(f,self.model.rows[i].channel,point));
            op(cx,"sequencer.select",json!({"mouse_x":x,"mouse_y":y,"extend":mods.shift,"toggle":mods.shift,
                "deselect_all":!mods.shift,"wait_to_deselect_others":false,"ignore_connections":mods.alt}),"WINDOW");
        }
        if r.drag_started_by(PointerButton::Primary)&&let Some(o)=origin {
            let what=if let Some((strip,frame,selected))=self.retime_hit(c,o) {
                Gesture::Retime{strip,frame,selected}
            }else if self.hit_index(c,o).is_some_and(|i|self.model.rows[i].selected&&!self.model.locked(&self.model.rows[i])) {
                Gesture::Slide(None)
            }else{Gesture::Box};
            self.drag=Some((what,o));
        }
        // egui can start a drag on press. Blender's transform origin is the first
        // motion beyond the click-drag threshold, not the button-down position.
        if let Some((Gesture::Slide(start @ None),origin))=&mut self.drag {
            *start=first_drag_motion(ui,*origin);
        }
        if r.drag_stopped_by(PointerButton::Primary)&&let (Some((what,a)),Some(b))=(self.drag.take(),r.interact_pointer_pos()){
            match what {
                Gesture::Slide(Some(start))=>{
                    let [x,y]=[(c.time(b.x)-c.time(start.x)).round(),(c.value(b.y)-c.value(start.y)).round()];
                    if x!=0.||y!=0. {op(cx,"transform.seq_slide",json!({"value":[x,y]}),"WINDOW");}
                }
                Gesture::Slide(None)=>{}
                Gesture::Retime{strip,frame,selected}=>{
                    let delta=(c.time(b.x)-c.time(a.x)).round() as i32;
                    if delta==0 {return;}
                    let args=json!({"value":[delta,0]});
                    if selected {
                        op(cx,"transform.seq_slide",args,"WINDOW");
                    }else if let Some(strip)=self.model.rows.get(strip) {
                        let [x,y]=self.meta.retime_pixel(frame,strip.channel,self.point(c,a));
                        gesture(cx,"Retime Keys","WINDOW",("sequencer.select",
                            json!({"mouse_x":x,"mouse_y":y,"deselect_all":!mods.shift,"extend":mods.shift})),("transform.seq_slide",args),json!({}));
                    }
                }
                Gesture::Box=>{
                    let a=self.point(c,a);let b=self.point(c,b);
                    op(cx,"sequencer.select_box",json!({"xmin":a[0].min(b[0]),"xmax":a[0].max(b[0]),"ymin":a[1].min(b[1]),"ymax":a[1].max(b[1]),
                        "mode":if mods.shift{"ADD"}else if mods.ctrl{"SUB"}else{"SET"},"include_handles":false,
                        "ignore_connections":mods.alt}),"WINDOW");
                }
            }
        }
    }

}

fn sequence_pixel(meta:&Meta,c:&Canvas,p:Pos2)->[i32;2] {
    meta.native_pixel(c.time(p.x),c.value(p.y),[(p.x-c.body.left()).round() as i32,(c.body.bottom()-p.y).round() as i32])
}

fn draw_tool_path(painter:&egui::Painter,tool:Tool,path:&[Pos2]) {
    let stroke=Stroke::new(1.,PLAYHEAD);
    if tool==Tool::Lasso {
        for pair in path.windows(2){painter.line_segment([pair[0],pair[1]],stroke);}
    }else if tool==Tool::Circle {
        if let Some(&p)=path.last(){painter.circle_stroke(p,25.,stroke);}
    }else if let Some((&a,&b))=path.first().zip(path.last()) {
        painter.rect_stroke(Rect::from_two_pos(a,b),0.,stroke,StrokeKind::Inside);
    }
}

impl Editor for Sequence {
    fn space(&self)->Space {self.space}
    fn begin_editor_transform(&mut self,id:&str,args:&Value,region:&'static str,origin:Option<Pos2>,release:Option<PointerButton>)->bool {
        use crate::timeline::BoxGesture;
        if region=="WINDOW"&&self.meta.view!="PREVIEW" {
            self.box_gesture=match id {
                "anim.previewrange_set"=>Some(BoxGesture::preview_range()),
                "sequencer.select_box"=>Some(BoxGesture::selection("sequencer.select_box",args)),
                _=>None,
            };
            if self.box_gesture.is_some() { self.drag=None;return true; }
        }
        let mode=match region {
            "WINDOW" if self.meta.view!="PREVIEW"=>match id {
                "transform.seq_slide"=>SequenceModal::Slide,
                "transform.transform" if TimeMode::parse(id,args)==Some(TimeMode::Extend)=>SequenceModal::Extend,
                "sequencer.slip"=>SequenceModal::Slip{keys:yes(args,"slip_keyframes"),
                    cursor:yes(args,"use_cursor_position"),ignore_connections:yes(args,"ignore_connections")},
                _=>return false,
            },
            "PREVIEW" if self.meta.view=="PREVIEW"=>SequenceModal::Preview{
                kind:match id{"transform.translate"=>PreviewTransform::Move,"transform.rotate"=>PreviewTransform::Rotate,
                    "transform.resize"=>PreviewTransform::Scale,"transform.mirror"=>PreviewTransform::Mirror,_=>return false},
                cursor:yes(args,"cursor_transform"),origin:yes(args,"translate_origin"),
            },
            _=>return false,
        };
        self.drag=None;
        self.modal=Some((mode,ModalDrag::new(origin,release)));
        true
    }
    fn transform_active(&self)->bool {self.modal.is_some()||self.box_gesture.is_some()}
    fn body(&mut self,ui:&mut Ui,cx:&mut Cx<'_>) {
        self.refresh(cx);
        if let Some(error)=&self.error {ui.colored_label(ui.visuals().error_fg_color,error);}
        if self.model.has_scene && self.meta.footer { playback_footer(ui, cx, self.meta.footer_top); }
        let mut rect=allocate(ui);
        let preview = self.meta.view == "PREVIEW";
        let combined = self.meta.view == "SEQUENCER_PREVIEW";
        let left = if self.meta.toolbar { TOOLS } else { 0. };
        let right = if self.meta.sidebar { SIDEBAR } else { 0. };
        let scale = (rect.width()/(left + right + 1.)).min(1.);
        if left > 0. {
            let pane=Rect::from_min_max(rect.min,pos2(rect.left()+left*scale,rect.bottom()));
            rect.min.x=pane.right();
            cx.register_region("TOOLS",pane);
            ui.painter().rect_filled(pane, 0., Color32::from_gray(48));
            let content = Rect::from_min_max(pane.min + vec2(8., 8.), pane.max - vec2(2., 1.));
            ui.scope_builder(egui::UiBuilder::new().id_salt("sequencer-toolbar").max_rect(content),|ui|{
                ui.set_clip_rect(ui.clip_rect().intersect(pane));
                let tool = if preview { &mut self.preview_tool } else { &mut self.tool };
                Tool::buttons(ui,cx,tool,preview,combined);
            });
        }
        if right > 0. {
            let pane=Rect::from_min_max(pos2(rect.right()-right*scale,rect.top()),rect.max);
            rect.max.x=pane.left();
            cx.register_region("UI",pane);
            ui.scope_builder(egui::UiBuilder::new().id_salt("sequencer-sidebar").max_rect(pane),|ui|{
                ui.set_clip_rect(ui.clip_rect().intersect(pane));
                crate::layout_data::sidebar(ui,cx,crate::layout_data::Request::region("UI"),&mut self.sidebar_tab);
            });
        }
        if preview {self.preview(ui,cx,rect);return;}
        if combined {
            self.preview_tool=self.tool;
            let split=rect.top()+rect.height()*self.split.unwrap_or(self.meta.preview_fraction);
            let gutter=Rect::from_min_max(pos2(rect.left(),split-3.),pos2(rect.right(),split+3.));
            let drag=ui.interact(gutter,ui.id().with("sequence-preview-split"),egui::Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeVertical);
            if drag.dragged()&&let Some(p)=drag.interact_pointer_pos(){self.split=Some(((p.y-rect.top())/rect.height().max(1.)).clamp(0.18,0.82));}
            let preview=Rect::from_min_max(rect.min,pos2(rect.right(),split));
            self.preview(ui,cx,preview);rect.min.y=split;
        }
        let width=if self.meta.channels&&!combined{CHANNELS}else{0.};
        let kind=CanvasKind::Sequence{linked:self.model.has_scene,grid:self.model.grid};
        let c=self.view.canvas(ui,rect,&self.meta,width,0,ROW,kind);
        if width>0.{cx.register_region("CHANNELS",c.label);}
        cx.register_region("WINDOW",c.window_rect());
        if !self.model.has_scene {return;}
        self.media.begin(ui.ctx(),cx.client.socket());
        self.labels(ui,cx,&c);
        if self.model.cache {
            let [start,end]=self.meta.scene_range;
            let band=Rect::from_min_max(pos2(c.x(start),c.body.top()),pos2(c.x(end),c.body.top()+4.));
            c.painter(ui).rect_filled(band,0.,Color32::from_rgb(78,78,145));
        }
        let drag=self.drag.zip(c.response.interact_pointer_pos());
        let sliding=self.timeline_modal(ui,cx,&c);
        let mut offset=sliding.unwrap_or([0.;2]);
        if let Some(((Gesture::Slide(Some(a)),_),b))=drag {offset=[(c.time(b.x)-c.time(a.x)).round(),(c.value(b.y)-c.value(a.y)).round()];}
        let retime=if let Some(((Gesture::Retime{strip,frame,selected},a),b))=drag {
            Some((strip,frame,selected,(c.time(b.x)-c.time(a.x)).round()))
        }else if let Some([dx,_])=sliding {
            self.model.rows.iter().enumerate().find_map(|(i,s)|s.keys.iter().find(|k|k.flags&16!=0)
                .map(|k|(i,k.frame,true,dx))).inspect(|_|offset=[0.;2])
        }else{None};
        self.strips(ui,&c,offset,retime);
        if let Some(error)=self.media.error(){
            c.painter(ui).text(c.body.right_top()+vec2(-8.,8.),Align2::RIGHT_TOP,format!("Media overview: {error}"),
                FontId::proportional(12.),ui.visuals().error_fg_color);
        }
        if let Some(((Gesture::Box,a),b))=drag {c.painter(ui).rect_stroke(Rect::from_two_pos(a,b),0.,Stroke::new(1.,PLAYHEAD),StrokeKind::Inside);}
        if let Some(p)=c.response.hover_pos()&&let Some(i)=self.hit_index(&c,p){
            let s=&self.model.rows[i];
            c.response.clone().on_hover_text(format!("{} · {}\nFrame {:.0}–{:.0} · Channel {}",s.name,s.kind,s.range[0],s.range[1],s.channel));
        }
        let mut gesture=self.box_gesture.take();
        let boxed=crate::timeline::BoxGesture::draw(&mut gesture,ui,cx,&c,|p|self.point(&c,p));
        self.box_gesture=gesture;
        if sliding.is_none()&&!boxed {
            if c.response.hovered()&&ui.input(|i|i.modifiers.is_none()&&i.pointer.button_pressed(PointerButton::Extra1)){
                op(cx,"sequencer.view_selected",json!({}),"WINDOW");
            }
            if !ui.input(|i|i.modifiers.shift){c.response.clone().context_menu(|ui|entries(ui,cx,"SEQUENCER_MT_context_menu","WINDOW"));}
            self.pointer(ui,cx,&c);
            self.view.transport_canvas(ui,cx,&c,&self.meta,false);
        }else{c.playhead(ui,&self.meta,self.meta.frame);}
        self.media.end();
    }
}
