pub(crate) mod audio;
mod media;
mod menus;
mod spatial;
mod transform;
pub(crate) use transform::{ModalDrag, TimeMode};
pub(crate) mod stream;
pub(crate) use stream::Worker as MediaWorker;

pub(crate) use media::{Lens,Media,MediaStamp};
pub(crate) use menus::*;
pub(crate) use spatial::Spatial;

use crate::client::{Client, OpContext, PanelReadScope};
use crate::editor::Cx;
use egui::{Align2, Color32, FontId, Modifiers, Painter, PointerButton, Pos2, Rect, Response, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use serde_json::{Value, json};
use std::ops::Range;

pub(crate) const ROW: f32 = 22.0;
pub(crate) const RULER: f32 = 23.0;
pub(crate) const MARKERS: f32 = 23.0;
pub(crate) const PLAYHEAD: Color32 = Color32::from_rgb(71, 114, 179);
const BACK: Color32 = Color32::from_gray(48);
const CHANNEL_BACK: Color32 = Color32::from_gray(29);
const SCRUB_BACK: Color32 = Color32::from_gray(29);
const SCRUB_TEXT: Color32 = Color32::from_gray(128);
const GRAPH_GRID: Color32 = Color32::from_gray(26);
const GRAPH_GRID_MINOR: Color32 = Color32::from_gray(42);
const MIN_GRID_PIXELS: f32 = 45.;
const MIN_ANIM_HEIGHT: f32 = 26. * 1.1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CanvasKind {
    Animation,
    Nla,
    Graph,
    Drivers,
    Sequence { linked:bool, grid:bool },
    ClipGraph,
    ClipDopeSheet,
}
pub(crate) const SELECTED: Color32 = Color32::from_rgb(255, 163, 76);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Bounds {
    pub x: [f32; 2],
    pub y: [f32; 2],
}

impl Bounds {
    pub fn overlaps(self, other: Self) -> bool {
        self.x[0] <= other.x[1] && self.x[1] >= other.x[0]
            && self.y[0] <= other.y[1] && self.y[1] >= other.y[0]
    }
}

#[derive(Clone, Copy)]
struct NativeView {
    rect: Bounds,
    mask: Bounds,
}

impl NativeView {
    fn parse(v: &Value) -> Option<Self> {
        let x = |i| v.get(i).and_then(Value::as_f64).map(|x| x as f32);
        let rect = Bounds { x: [x(0usize)?, x(1)?], y: [x(2)?, x(3)?] };
        let mask = Bounds { x: [x(4)?, x(5)?], y: [x(6)?, x(7)?] };
        [rect.x, rect.y, mask.x, mask.y].into_iter().all(|[lo, hi]| lo.is_finite() && hi.is_finite() && lo < hi)
            .then_some(Self { rect, mask })
    }

    fn visible(self, region: Rect, size: [f32;2]) -> Rect {
        let x = |v| egui::remap(v,0. ..=size[0].max(1.),region.left()..=region.right());
        let y = |v| egui::remap(v,0. ..=size[1].max(1.),region.bottom()..=region.top());
        Rect::from_min_max(pos2(x(self.mask.x[0]),y(self.mask.y[1])),pos2(x(self.mask.x[1]),y(self.mask.y[0])))
    }

    fn pixel(self, x: f32, y: f32) -> [i32; 2] {
        let map = |v: f32, [a, b]: [f32; 2], [m, n]: [f32; 2]| (m + (v - a) / (b - a) * (n - m)).round() as i32;
        [map(x, self.rect.x, self.mask.x), map(y, self.rect.y, self.mask.y)]
    }
}

struct Scrollbars {
    region_size: [f32; 2],
    total: [[f32; 2]; 2],
    tracks: [[[f32; 2]; 2]; 2],
    flags: i64,
    zoom_lock: i64,
    alpha: [f32; 2],
}

fn axes(v: &Value) -> Option<[[f32; 2]; 2]> {
    let y = [v.get(2)?.as_f64()? as f32, v.get(3)?.as_f64()? as f32];
    y.into_iter().all(f32::is_finite).then_some([pair(v)?, y])
}

pub(crate) struct Marker {
    frame: f32,
    name: String,
    selected: bool,
}

pub(crate) struct Meta {
    pub area_uid:u64,
    pub frame: f32,
    pub range: [f32; 2],
    pub scene_range: [f32; 2],
    pub fps: f32,
    pub grid_pixels:f32,
    pub show_subframe: bool,
    pub show_key_interpolation:bool,
    pub seconds: bool,
    pub show_markers: bool,
    pub mode: String,
    pub view: String,
    pub preview_fraction:f32,
    preview_range: bool,
    pub playing: bool,
    pub channels: bool,
    pub channel_filter: String,
    pub channel_filter_invert: bool,
    pub footer: bool,
    pub footer_top: bool,
    pub sidebar: bool,
    pub toolbar: bool,
    pub show_handles: bool,
    pub show_extrapolation: bool,
    pub graph_cursor: Option<[f32; 2]>,
    pub selected_handles: bool,
    pub normalize: bool,
    pub auto_normalize: bool,
    pub lock_markers: bool,
    compact_nla: bool,
    markers: Vec<Marker>,
    native: Option<NativeView>,
    scrollbars: Option<Scrollbars>,
    channel_view: Option<NativeView>,
    preview_view:Option<NativeView>,
    preview_total:Option<Bounds>,
    pub clip_stabilization:glam::Mat4,
}

impl Default for Meta {
    fn default() -> Self {
        Self { area_uid:0,frame: 1., range: [1., 250.], scene_range: [1., 250.], fps: 24., grid_pixels:MIN_GRID_PIXELS, show_subframe: false,
            seconds: false, show_key_interpolation:false, show_markers: true, mode: String::new(), view: String::new(), preview_fraction:0.4, preview_range: false, playing: false,
            channels: true, channel_filter: String::new(), channel_filter_invert: false, footer: false, footer_top: false,
            sidebar: false, toolbar: false, show_handles: true, show_extrapolation: true, graph_cursor: None, selected_handles: false, lock_markers: false,
            normalize:false,auto_normalize:true,compact_nla:false,markers:Vec::new(),native:None,scrollbars:None,channel_view:None,
            preview_view:None,preview_total:None,clip_stabilization:glam::Mat4::IDENTITY }
    }
}

const META: &str = r#"
const a = C.window.screen.areas[params.area], s = a.spaces.active;
const c = a.type==='SEQUENCE_EDITOR' ? C.sequencer_scene : C.scene;
const regions = Array.from(a.regions);
const pr=regions.find(r=>r.type==='PREVIEW');
const r = a.type==='CLIP_EDITOR' && s.mode!=='MASK' && s.view!=='CLIP' ? pr : regions.find(r=>r.type==='WINDOW');
const header = regions.find(r => r.type === 'HEADER'), footer = regions.find(r => r.type === 'FOOTER');
const ch = regions.find(r => r.type === 'CHANNELS');
const rect = ['xmin','xmax','ymin','ymax'];
const view = r => r ? ['cur','mask'].flatMap(k => rect.map(axis => r['v2d.' + k + '.' + axis])) : [];
const preview = c?.use_preview_range;
const markers = s.show_pose_markers && s.action ? s.action.pose_markers : c?.timeline_markers;
return {uid:a.session_uid,frame:c ? c.frame_current + (c.frame_subframe ?? 0) : 1,
    range:c ? (preview ? [c.frame_preview_start,c.frame_preview_end] : [c.frame_start,c.frame_end]) : null,
    scene_range:c ? [c.frame_start,c.frame_end] : null,
    fps:c ? c.render.fps / c.render.fps_base : 24, subframe:c?.show_subframe,
    preview_range:preview, playing:C.window.screen.is_animation_playing,
    seconds:s.show_seconds, markers:Array.from(markers ?? [], m => [m.frame,m.name,m.select]).sort((a,b) => a[0]-b[0]),
    show_markers:s.show_markers, show_key_interpolation:s.show_interpolation, mode:s.mode, view:s.view_type ?? s.view,
    channels:s.show_region_channels ?? (ch && !ch._studio_region_layout?.hidden && ch.studio_region_size?.[0]?.[0]>1),
    grid_pixels:C.preferences?.view?.view2d_grid_spacing_min,
    channel_filter:s.dopesheet?.filter_text, channel_filter_invert:s.dopesheet?.use_filter_invert,
    footer:s.show_region_footer, footer_top:(footer?._studio_region_layout?.alignment ?? 0) === 1 ||
        (footer?._studio_region_layout?.alignment ?? 0) === 0 && header?._studio_region_layout?.alignment === 2,
    graph_cursor:a.type==='GRAPH_EDITOR'&&s.show_cursor ? [s.cursor_position_x,s.cursor_position_y] : null,
    sidebar:s.show_region_ui, toolbar:s.show_region_toolbar, show_handles:s.show_handles, show_extrapolation:s.show_extrapolation,
    selected_handles:s.use_only_selected_keyframe_handles, lock_markers:c?.lock_markers,
    normalize:s.use_normalization, auto_normalize:s.use_auto_normalization,
    compact_nla:a.type === 'NLA_EDITOR' && s.show_strip_curves === false, map:view(r), channel_map:view(ch),
    preview_view:a.type === 'SEQUENCE_EDITOR' ? view(pr) : [],
    preview_height:s.view_type==='SEQUENCER_PREVIEW' ? pr?.studio_region_size?.[0]?.[1] : null,
    scrollbars:r ? {size:r.studio_region_size?.[0],total:rect.map(axis=>r['v2d.tot.'+axis]),
        tracks:['hor','vert'].map(k=>rect.map(axis=>r['v2d.'+k+'.'+axis])),
        flags:r['v2d.scroll'],locks:r['v2d.keepzoom'],alpha:[r['v2d.alpha_hor'],r['v2d.alpha_vert']]} : null,
    clip_stabilization:a.type==='CLIP_EDITOR'&&s.show_stable?s.studio_clip_stabilization?.[0]:null,
    preview_total:a.type === 'SEQUENCE_EDITOR' ? rect.map(axis=>pr?.['v2d.tot.'+axis]) : []};
"#;

impl Meta {
    pub fn read(&mut self, client: &mut Client, area: usize, version: &mut Option<u64>) -> Option<String> {
        let key = format!("timeline/meta/{area}");
        let revision = client.revision();
        if *version == Some(revision) { return None; }
        let scope=if self.mode=="TIMELINE" {PanelReadScope::SelectionInvariant} else {PanelReadScope::MeshSelectionInvariant};
        match client.panel_query_versioned(&key,META,json!({"area":area}),scope) {
            Some((r, Ok(v))) if *version != Some(r) => {
                *version = Some(r);
                self.frame = num(v, "frame");
                self.range = pair(&v["range"]).unwrap_or([1., 250.]);
                self.scene_range = pair(&v["scene_range"]).unwrap_or(self.range);
                self.fps = v["fps"].as_f64().filter(|&n| n > 0. && n.is_finite()).unwrap_or(24.) as f32;
                self.show_subframe = yes(v, "subframe");
                self.seconds = yes(v, "seconds");
                self.show_markers = v["show_markers"].as_bool().unwrap_or(true);
                self.mode = text(v, "mode").to_owned();
                self.view = text(v, "view").to_owned();
                self.preview_range = yes(v,"preview_range");
                self.playing = yes(v, "playing");
                self.channels = v["channels"].as_bool().unwrap_or(true);
                self.channel_filter = text(v, "channel_filter").to_owned();
                self.channel_filter_invert = yes(v, "channel_filter_invert");
                self.footer = yes(v, "footer");
                self.footer_top = yes(v, "footer_top");
                self.sidebar = yes(v, "sidebar");
                self.graph_cursor = pair(&v["graph_cursor"]);
                self.show_key_interpolation=yes(v,"show_key_interpolation");
                self.grid_pixels=v["grid_pixels"].as_f64().filter(|v|(1. ..=500.).contains(v)).map_or(MIN_GRID_PIXELS,|v|v as f32);
                self.toolbar = yes(v, "toolbar");
                self.show_handles = v["show_handles"].as_bool().unwrap_or(true);
                self.show_extrapolation = v["show_extrapolation"].as_bool().unwrap_or(true);
                self.selected_handles = yes(v, "selected_handles");
                self.normalize=yes(v,"normalize");
                self.auto_normalize=v["auto_normalize"].as_bool().unwrap_or(true);
                self.lock_markers = yes(v, "lock_markers");
                self.compact_nla = yes(v,"compact_nla");
                self.area_uid=v["uid"].as_u64().unwrap_or_default();
                self.clip_stabilization=serde::Deserialize::deserialize(&v["clip_stabilization"])
                    .map(|cols:[f32;16]|glam::Mat4::from_cols_array(&cols)).unwrap_or(glam::Mat4::IDENTITY);
                self.native = NativeView::parse(&v["map"]);
                let bars = &v["scrollbars"];
                self.preview_fraction=pair(&bars["size"]).zip(v["preview_height"].as_f64())
                    .filter(|([_,h],p)|*h>1.&&*p>1.).map_or(0.4,|([_,h],p)|p as f32/(h+p as f32));
                self.scrollbars = (|| Some(Scrollbars {
                    region_size: pair(&bars["size"])?,
                    total: axes(&bars["total"])?,
                    tracks: [axes(&bars["tracks"][0])?, axes(&bars["tracks"][1])?],
                    flags: bars["flags"].as_i64()?,
                    zoom_lock: bars["locks"].as_i64()?,
                    alpha: pair(&bars["alpha"])?,
                }))();
                self.channel_view = NativeView::parse(&v["channel_map"]);
                self.preview_view=NativeView::parse(&v["preview_view"]);
                self.preview_total=pair(&v["preview_total"]).zip(v["preview_total"].as_array().and_then(|a|
                    Some([a.get(2)?.as_f64()? as f32,a.get(3)?.as_f64()? as f32])))
                    .and_then(|(x,y)|(x[0]<x[1]&&y[0]<y[1]).then_some(Bounds{x,y}));
                self.markers.clear();
                self.markers.extend(items(&v["markers"]).filter_map(|m| Some(Marker {
                    frame: m[0].as_f64()? as f32, name: m[1].as_str()?.to_owned(), selected: m[2].as_bool().unwrap_or(false),
                })));
                None
            }
            Some((_, Err(error))) => Some(error.clone()),
            _ => None,
        }
    }

    pub fn seek(&self, cx: &mut Cx<'_>, frame: f32, clip: bool) {
        if self.mode == "DRIVERS" { return; }
        let frame = frame.round() as i32;
        op(cx, if clip { "clip.change_frame" } else { "anim.change_frame" }, json!({"frame":frame}),
            if clip && self.mode!="MASK" && matches!(self.view.as_str(),"GRAPH"|"DOPESHEET") { "PREVIEW" } else { "WINDOW" });
    }

    pub fn native_pixel(&self, x: f32, y: f32, fallback: [i32; 2]) -> [i32; 2] {
        self.native.map_or(fallback, |view| view.pixel(x, y))
    }

    pub fn retime_pixel(&self,frame:f32,channel:usize,fallback:[i32;2])->[i32;2] {
        self.native.map_or(fallback,|v|{
            let unit=(v.rect.y[1]-v.rect.y[0])/(v.mask.y[1]-v.mask.y[0]);
            v.pixel(frame,channel as f32+0.05+9.*unit)
        })
    }

    pub fn preview_bounds(&self)->Option<(Bounds,Bounds)> {
        Some((self.preview_view?.rect,self.preview_total?))
    }

    pub fn preview_pixel(&self,x:f32,y:f32)->Option<[i32;2]> {
        Some(self.preview_view?.pixel(x,y))
    }

    pub fn channel_height(&self,nla:bool)->f32 {if nla&&!self.compact_nla{26.}else{18.}}

    pub fn animation_row_value(&self, row: f32, nla: bool) -> f32 {
        let scale=self.native.map_or(1.,|v|(v.rect.y[1]-v.rect.y[0])/(v.mask.y[1]-v.mask.y[0]));
        -23.*scale-2.-row*self.channel_height(nla)
    }

    pub fn channel_pixel(&self, row: usize, nla: bool) -> [i32; 2] {
        self.channel_row_pixel(row as f32+0.5,nla)
    }

    /// Channel-region pixel of a fractional row position, counted from the top of the list.
    pub fn channel_row_pixel(&self, row: f32, nla: bool) -> [i32; 2] {
        let Some(channel)=self.channel_view else { return [8, (-23.-(row-0.5)*18.).round() as i32]; };
        let scale=(channel.rect.y[1]-channel.rect.y[0])/(channel.mask.y[1]-channel.mask.y[0]);
        let y=-23.*scale-2.-row*self.channel_height(nla);
        [8, channel.pixel(channel.rect.x[0],y)[1]]
    }
}

pub(crate) fn items(v: &Value) -> impl DoubleEndedIterator<Item = &Value> + Clone {
    v.as_array().into_iter().flatten()
}
pub(crate) fn num(v: &Value, k: &str) -> f32 { v[k].as_f64().unwrap_or(0.) as f32 }
pub(crate) fn yes(v: &Value, k: &str) -> bool { v[k].as_bool().unwrap_or(false) }
pub(crate) fn text<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or("") }
pub(crate) fn pair(v: &Value) -> Option<[f32; 2]> {
    let p = [v.get(0)?.as_f64()? as f32, v.get(1)?.as_f64()? as f32];
    p.into_iter().all(f32::is_finite).then_some(p)
}

pub(crate) fn op(cx: &mut Cx<'_>, id: &str, args: Value, region: &str) {
    cx.client.op_in(id, args, OpContext { area: cx.area, region, exec: "EXEC_DEFAULT", members: json!({}) });
}

/// Some gestures begin on unselected elements. Select and transform in the same
/// journaled edit, so undo never exposes the intermediate pointer selection.
pub(crate) fn gesture(cx:&mut Cx<'_>,label:&str,region:&str,select:(&str,Value),edit:(&str,Value),members:Value) {
    const SCRIPT:&str=r#"
const window=C.window,area=window.screen.areas[params.area],region=area.regions.find(r=>r.type===params.region);
return C.temp_override({window,area,region},()=>{
    const call=([id,kw])=>{const [m,n]=id.split('.');return bpy.ops[m][n]('EXEC_DEFAULT',kw);};
    const selected=Array.from(call(params.select));
    if(!selected.includes('FINISHED')&&!selected.includes('RUNNING_MODAL'))return selected;
    return C.temp_override(params.members,()=>Array.from(call(params.edit)));
});
"#;
    cx.client.edit(label,SCRIPT,json!({"area":cx.area,"region":region,"select":select,"edit":edit,"members":members}));
}

pub(crate) fn first_drag_motion(ui:&Ui,origin:Pos2) -> Option<Pos2> {
    ui.input(|input|input.events.iter().find_map(|event|{
        let egui::Event::PointerMoved(point)=event else {return None;};
        let delta=(*point-origin).abs();
        (delta.x.max(delta.y)>3.).then_some(*point)
    }))
}

pub(crate) fn invoke(cx: &mut Cx<'_>, id: &str, args: Value, region: &str, members: Value) {
    cx.client.op_in(id, args, OpContext { area: cx.area, region, exec: "INVOKE_DEFAULT", members });
}

pub(crate) struct BoxGesture {
    args: Value,
    id: &'static str,
    start: Option<Pos2>,
}

impl BoxGesture {
    pub(crate) fn preview_range() -> Self {
        Self { args:json!({"wait_for_input":false}), id:"anim.previewrange_set", start:None }
    }

    pub(crate) fn selection(id:&'static str,args:&Value) -> Self {
        let mut args=args.clone();
        args["wait_for_input"]=json!(false);
        Self {args,id,start:None}
    }

    pub(crate) fn draw(state:&mut Option<Self>,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas,
        pixel:impl Fn(Pos2)->[i32;2]) -> bool {
        let Some(gesture)=state.as_mut() else{return false;};
        let (end,cancel,pointer)=ui.input(|input|{
            let mut end=None;
            let mut cancel=!input.focused;
            for event in &input.events {
                match *event {
                    egui::Event::PointerButton{pos,button:PointerButton::Primary,pressed:true,..}
                        if c.window_rect().contains(pos)=>gesture.start=Some(pos),
                    egui::Event::PointerButton{pos,button:PointerButton::Primary,pressed:false,..}
                        if gesture.start.is_some()=>{end=Some(pos);break;}
                    egui::Event::PointerButton{button:PointerButton::Secondary,pressed:true,..}
                    |egui::Event::Key{key:egui::Key::Escape,pressed:true,..}=>{cancel=true;break;}
                    _=>{},
                }
            }
            (end,cancel,input.pointer.interact_pos())
        });
        if cancel { *state=None;return true;}
        if let Some((start,end))=gesture.start.zip(end) {
            let mut gesture=state.take().unwrap();
            let [a,b]=[pixel(start),pixel(end)];
            if a!=b {
                gesture.args["xmin"]=json!(a[0].min(b[0]));
                gesture.args["xmax"]=json!(a[0].max(b[0]));
                gesture.args["ymin"]=json!(a[1].min(b[1]));
                gesture.args["ymax"]=json!(a[1].max(b[1]));
                op(cx,gesture.id,gesture.args,"WINDOW");
            }
        }else if let Some(pointer)=pointer {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            let painter=c.painter(ui);
            let line=Stroke::new(1.,Color32::from_gray(208));
            if let Some(start)=gesture.start {
                painter.rect_stroke(Rect::from_two_pos(start,pointer),0.,line,egui::StrokeKind::Inside);
            }else{
                painter.hline(c.body.x_range(),pointer.y,line);
                painter.vline(pointer.x,c.body.y_range(),line);
            }
        }
        true
    }
}

pub(crate) fn event([x, y]: [i32; 2], mods: Modifiers) -> Value {
    json!({"event":{"type":"LEFTMOUSE","value":"PRESS","mouse_x":x,"mouse_y":y,
        "mouse_region_x":x,"mouse_region_y":y,"shift":mods.shift,"ctrl":mods.ctrl,"alt":mods.alt}})
}

pub(crate) fn space_prop(cx: &mut Cx<'_>, name: &str, value: Value) {
    cx.client.set(&format!("C.window.screen.areas[{}].spaces.active",cx.area),name,value);
}

/// `*_HT_playback_controls`, drawn on the edge opposite the header.
pub(crate) fn playback_footer(ui: &mut Ui, cx: &mut Cx<'_>, top: bool) {
    let id = egui::Id::new(("timeline-footer", cx.area));
    let panel = if top { egui::Panel::top(id) } else { egui::Panel::bottom(id) };
    panel.resizable(false).exact_size(crate::theme::HEADER_HEIGHT).show_inside(ui, |ui| {
        cx.register_region("FOOTER", ui.max_rect());
        let mut request = crate::layout_data::Request::header();
        request.region = "FOOTER";
        crate::layout_data::scroll_header(ui, cx, request, id);
    });
}

#[derive(Default)]
pub(crate) struct View {
    pub x: Option<[f32; 2]>,
    pub y: Option<[f32; 2]>,
    pub scroll: f32,
    native_seen: Option<Bounds>,
    /// Pixels of an unfinished middle-drag pan, sent to `view2d.pan` on release.
    pan: Vec2,
    pan_sent: bool,
    scrub: Option<f32>,
    marker_drag: Option<f32>,
    scrollbar_drag: Option<(usize,[i32;2],PointerButton)>,
}

impl View {
    pub fn sync(&mut self, meta: &Meta, graph: bool) {
        if let Some(native) = meta.native {
            if self.native_seen.is_none_or(|b|b.x!=native.rect.x) {self.x=Some(native.rect.x);}
            if graph&&(self.y.is_none()||self.native_seen.is_none_or(|b|b.y!=native.rect.y)) {
                self.y=Some(native.rect.y);
            }
            self.native_seen=Some(native.rect);
        }
    }

    pub fn canvas(&mut self, ui: &mut Ui, rect: Rect, meta: &Meta, channel_width: f32, count: usize, row_height:f32, kind: CanvasKind) -> Canvas {
        let sequence = matches!(kind, CanvasKind::Sequence {..});
        let graph = matches!(kind, CanvasKind::Graph | CanvasKind::Drivers | CanvasKind::ClipGraph);
        let continuous_y = graph || sequence;
        let show_markers = meta.show_markers && !meta.markers.is_empty()
            && matches!(kind, CanvasKind::Animation | CanvasKind::Nla | CanvasKind::Graph | CanvasKind::Sequence {linked:true,..});
        let seen=self.native_seen;
        self.sync(meta, continuous_y);
        let left = rect.left() + channel_width.min(rect.width() * 0.55);
        let top = if matches!(kind, CanvasKind::Sequence{linked:false,..}) {rect.top()}
            else {(rect.top()+RULER).min(rect.bottom())};
        let bottom = (rect.bottom() - if show_markers { MARKERS } else { 0. }).max(top);
        let body = Rect::from_min_max(pos2(left, top), pos2(rect.right(), bottom));
        let label = Rect::from_min_max(pos2(rect.left(), top), pos2(left, bottom));
        let region = Rect::from_min_max(pos2(left,rect.top()),rect.max);
        let view_rect=meta.native.zip(meta.scrollbars.as_ref()).map_or(body,|(v,bars)|v.visible(region,bars.region_size));
        // Follow vertical scrolling made by View2D operators.
        if !continuous_y && let Some((old,new))=seen.zip(self.native_seen) && old.y!=new.y && new.y[1]>new.y[0]
            && !std::mem::take(&mut self.pan_sent)
        {
            self.scroll+=(old.y[1]-new.y[1])*view_rect.height()/(new.y[1]-new.y[0]);
        }
        let id = ui.id().with("timeline-canvas");
        let response = ui.interact(body, id, Sense::click_and_drag());
        let ruler_rect = Rect::from_min_max(pos2(left, rect.top()), pos2(rect.right(), top));
        let ruler = ui.interact(ruler_rect, id.with("ruler"), Sense::click_and_drag());
        let markers = Rect::from_min_max(pos2(left, bottom), pos2(rect.right(), rect.bottom()));
        let marker_response = ui.interact(markers, id.with("markers"), Sense::click_and_drag());
        let [a, b] = meta.range;
        let pad = (b - a).max(1.) * 0.06;
        let mut x = self.x.unwrap_or([a - pad, b.max(a + 1.) + pad]);
        let mut y = self.y.unwrap_or_else(|| if sequence {
            [0., (body.height() / row_height).max(1.)]
        } else { [-1., 1.] });
        let max_scroll = (count as f32 * row_height - body.height()).max(0.);
        let (hover, wheel, pinch, delta, modifiers, middle) = ui.input(|i| (i.pointer.hover_pos(), i.smooth_scroll_delta(),
            i.zoom_delta(), i.pointer.delta(), i.modifiers, i.pointer.button_down(PointerButton::Middle)));
        if let Some(p) = hover.filter(|&p| rect.contains(p) && ui.clip_rect().contains(p)) {
            if middle && (response.dragged_by(PointerButton::Middle) || ruler.dragged_by(PointerButton::Middle)) {
                self.pan+=delta;
                let dx = delta.x / view_rect.width().max(1.) * (x[1] - x[0]);
                x = x.map(|v| v - dx);
                self.x = Some(x);
                if continuous_y {
                    if response.dragged_by(PointerButton::Middle) {
                        let dy = delta.y / view_rect.height().max(1.) * (y[1] - y[0]);
                        y = y.map(|v| v + dy);
                        self.y = Some(y);
                    }
                } else { self.scroll -= delta.y; }
            }
            if pinch!=1. {
                let fraction=((p.x-body.left())/body.width().max(1.)).clamp(0.,1.);
                x=zoom(x,fraction,pinch.ln()/0.007);
                self.x=Some(x);
                if continuous_y {
                    let fraction=((body.bottom()-p.y)/body.height().max(1.)).clamp(0.,1.);
                    y=zoom(y,fraction,pinch.ln()/0.007);
                    self.y=Some(y);
                }
            }else if wheel != Vec2::ZERO && meta.native.is_none() {
                // With a saved View2D the wheel goes through the factory keymap instead.
                if modifiers.ctrl || ruler_rect.contains(p) {
                    let fraction = ((p.x - body.left()) / body.width().max(1.)).clamp(0., 1.);
                    x = zoom(x, fraction, wheel.y);
                    self.x = Some(x);
                } else if graph && body.contains(p) && !modifiers.shift {
                    let fraction = ((body.bottom() - p.y) / body.height().max(1.)).clamp(0., 1.);
                    y = zoom(y, fraction, wheel.y);
                    self.y = Some(y);
                } else if modifiers.shift || wheel.x.abs() > wheel.y.abs() {
                    let dx = (wheel.x + wheel.y) / body.width().max(1.) * (x[1] - x[0]);
                    x = x.map(|v| v - dx);
                    self.x = Some(x);
                } else if sequence {
                    let dy = -wheel.y / body.height().max(1.) * (y[1] - y[0]);
                    y = y.map(|v| v + dy);
                    self.y = Some(y);
                } else { self.scroll -= wheel.y; }
            }
        }
        self.scroll = self.scroll.clamp(0., max_scroll);
        let row_height = if sequence { view_rect.height().max(1.)/(y[1]-y[0]) } else { row_height };
        let scrollbars = meta.scrollbars.as_ref().map_or([None, None], |bars| {
            let bounds = Bounds { x, y: if continuous_y { y } else { meta.native.map_or(y, |v| v.rect.y) } };
            std::array::from_fn(|axis| Scrollbar::new(ui, id.with(("scroller", axis)), region, bars, bounds, axis))
        });
        let canvas = Canvas { rect, body, label, markers, ruler_rect, ruler, marker_response, response,
            bounds: Bounds { x, y }, row_height, scroll: self.scroll, kind, scrollbars, view_rect };
        canvas.draw_base(ui, meta);
        canvas
    }

    pub fn transport_canvas(&mut self, ui: &Ui, cx: &mut Cx<'_>, canvas: &Canvas, meta: &Meta, clip: bool) {
        let r = &canvas.ruler;
        let [mods, cancel] = ui.input(|i| [i.modifiers.shift, i.key_pressed(egui::Key::Escape)]);
        let region = Rect::from_min_max(canvas.ruler_rect.min, canvas.rect.max);
        if let Some(bars) = &meta.scrollbars {
            for (axis, bar) in canvas.scrollbars.iter().enumerate().filter_map(|(i, b)| Some((i, b.as_ref()?))) {
                bar.paint(ui, axis);
                let r=&bar.response;
                if self.scrollbar_drag.is_some_and(|(other,..)|other!=axis) {continue;}
                let claimed=r.is_pointer_button_down_on()||r.drag_stopped();
                let clicked=[r.clicked_by(PointerButton::Primary),r.clicked_by(PointerButton::Middle)];
                let convert=|p:Pos2|[
                    ((p.x-region.left())/region.width().max(1.)*bars.region_size[0]).round() as i32,
                    ((region.bottom()-p.y)/region.height().max(1.)*bars.region_size[1]).round() as i32,
                ];
                let mut send=|phase:&str,pixel:[i32;2],button:PointerButton|{
                    let mut members=event(pixel,Modifiers::NONE);
                    let pointer=&mut members["event"];
                    pointer["phase"]=json!(phase);
                    if button==PointerButton::Middle {pointer["type"]=json!("MIDDLEMOUSE");}
                    invoke(cx,"view2d.scroller_activate",json!({}),if clip{"PREVIEW"}else{"WINDOW"},members);
                };
                ui.input(|input|{
                    let mut active=self.scrollbar_drag.take().map(|(_,pixel,button)|(pixel,button));
                    if cancel && let Some((pixel,button))=active {
                        send("CANCEL",pixel,button);
                        return;
                    }
                    for event in &input.events {
                        match *event {
                            egui::Event::PointerButton{pos,button,pressed:true,..}
                                if active.is_none() && matches!(button,PointerButton::Primary|PointerButton::Middle)
                                    && r.rect.contains(pos) && (claimed||clicked[usize::from(button==PointerButton::Middle)])=>{
                                let pixel=convert(pos);
                                send("BEGIN",pixel,button);
                                active=Some((pixel,button));
                            }
                            egui::Event::PointerMoved(pos)=>{
                                if let Some((last,button))=active {
                                    let pixel=convert(pos);
                                    if pixel!=last {
                                        send("UPDATE",pixel,button);
                                        active=Some((pixel,button));
                                    }
                                }
                            }
                            egui::Event::PointerButton{button,pressed:false,..} if active.is_some_and(|(_,b)|b==button)=>{
                                let (pixel,button)=active.take().unwrap();
                                send("CONFIRM",pixel,button);
                            }
                            _=>{},
                        }
                    }
                    if let Some((pixel,button))=active {
                        if input.pointer.button_down(button) {
                            self.scrollbar_drag=Some((axis,pixel,button));
                        } else {send("CANCEL",pixel,button);}
                    }
                });
            }
        }
        if self.pan!=Vec2::ZERO && ui.input(|i|!i.pointer.button_down(PointerButton::Middle)) {
            let pan=std::mem::take(&mut self.pan);
            if let Some(native)=meta.native {
                let x=(native.mask.x[1]-native.mask.x[0])/canvas.view_rect.width().max(1.);
                let y=(native.mask.y[1]-native.mask.y[0])/canvas.view_rect.height().max(1.);
                op(cx,"view2d.pan",json!({"deltax":(-pan.x*x).round() as i32,"deltay":(pan.y*y).round() as i32}),
                    if clip{"PREVIEW"}else{"WINDOW"});
                self.pan_sent=pan.y!=0.;
            }
        }
        if cancel { self.scrub = None; self.marker_drag = None; }
        let primary = PointerButton::Primary;
        let primary_down=ui.input(|i|i.pointer.button_down(primary));
        if !cancel && (r.clicked_by(primary) || r.is_pointer_button_down_on()&&primary_down || self.scrub.is_some()&&r.drag_stopped_by(primary))
            && let Some(p) = r.interact_pointer_pos() {
            let frame=canvas.time(p.x).round();
            if frame!=self.scrub.unwrap_or(meta.frame.round()) { meta.seek(cx,frame,clip); }
            self.scrub=Some(frame);
        }
        if !primary_down { self.scrub=None; }
        if canvas.markers.height() > 0. {
            let response = &canvas.marker_response;
            let p = response.interact_pointer_pos();
            let frame = p.map(|p| canvas.time(p.x));
            let hit = frame.and_then(|f| closest_marker(&meta.markers, f)).filter(|m| (canvas.x(m.frame) - p.unwrap().x).abs() < 12.);
            if response.clicked_by(PointerButton::Primary) && hit.is_some() && let Some(f) = frame {
                let point = meta.native_pixel(f, 0., [((p.unwrap().x - canvas.body.left()).round() as i32), 0]);
                op(cx, "marker.select", json!({"mouse_x":point[0],"mouse_y":point[1],"extend":mods,"wait_to_deselect_others":false}), "WINDOW");
            }
            if !meta.lock_markers && response.drag_started_by(PointerButton::Primary)
                && let Some(origin) = ui.input(|i| i.pointer.press_origin())
                && let Some(marker) = closest_marker(&meta.markers, canvas.time(origin.x))
                && marker.selected && (canvas.x(marker.frame) - origin.x).abs() < 12. {
                self.marker_drag = Some(canvas.time(origin.x));
            }
            let offset = self.marker_drag.zip(frame).map(|(start, now)| (now - start).round()).unwrap_or(0.);
            canvas.draw_markers(ui, meta, offset);
            if response.drag_stopped_by(PointerButton::Primary) && self.marker_drag.take().is_some() && offset != 0. {
                op(cx, "marker.move", json!({"frames":offset as i32}), "WINDOW");
            }
        }
        canvas.playhead(ui, meta, self.scrub.unwrap_or(meta.frame));
    }
}

fn closest_marker(markers: &[Marker], f: f32) -> Option<&Marker> {
    let i = markers.partition_point(|m| m.frame < f);
    let left = i.checked_sub(1).and_then(|i| markers.get(i));
    match (left, markers.get(i)) {
        (Some(l), Some(r)) => Some(if f - l.frame <= r.frame - f { l } else { r }),
        (l, r) => l.or(r),
    }
}

fn zoom([a, b]: [f32; 2], fraction: f32, delta: f32) -> [f32; 2] {
    let at = a + fraction * (b - a);
    let span = ((b - a) * (-delta * 0.007).exp()).max((at.abs() + 1.) * f32::EPSILON * 16.);
    let next = [at - fraction * span, at + (1. - fraction) * span];
    if next[0].is_finite() && next[1].is_finite() { next } else { [a,b] }
}

struct Scrollbar {
    track: Rect,
    thumb: Rect,
    response: Response,
    alpha: f32,
    handles: bool,
}

impl Scrollbar {
    fn new(ui: &Ui, id: egui::Id, region: Rect, bars: &Scrollbars, bounds: Bounds, axis: usize) -> Option<Self> {
        let (sides,hidden,handles,lock)=if axis==0 {
            (0x0c,1<<10,1<<6,1<<8)
        }else{(0x03,1<<9,1<<5,1<<9)};
        if bars.flags & sides == 0 || bars.flags & hidden != 0 || bars.region_size.iter().any(|n| *n <= 0.) {
            return None;
        }
        let [[l,r],[b,t]] = bars.tracks[axis];
        if r <= l || t <= b { return None; }
        let px = |x| egui::remap(x, 0. ..=bars.region_size[0], region.left()..=region.right()).round();
        let py = |y| egui::remap(y, 0. ..=bars.region_size[1], region.bottom()..=region.top()).round();
        let track = Rect::from_min_max(pos2(px(l), py(t)), pos2(px(r), py(b)));
        let response = ui.interact(track, id, Sense::click_and_drag())
            .on_hover_and_drag_cursor(egui::CursorIcon::Grab);
        let track = if axis == 0 {
            rect_with_bar_padding(track, if bars.flags & (1 << 3) != 0 { 3 } else { 1 })
        } else {
            rect_with_bar_padding(track, if bars.flags & 1 != 0 { 0 } else { 2 })
        };
        let span = if axis == 0 { track.width() } else { track.height() };
        if span <= 0. || !track.is_positive() { return None; }
        let [lo,hi]=ba_core::dom::screen_session::scrollbar_thumb(if axis==0{[l,r]}else{[b,t]},
            [bounds.x,bounds.y][axis],bars.total[axis],30.);
        let thumb=if axis==0 {
            Rect::from_min_max(pos2(px(lo),track.top()),pos2(px(hi),track.bottom()))
        }else{
            Rect::from_min_max(pos2(track.left(),py(hi)),pos2(track.right(),py(lo)))
        };
        Some(Self { track, thumb, response, alpha: bars.alpha[axis]/255.,
            handles: bars.flags & handles != 0 && bars.zoom_lock & lock == 0 && hi-lo > 12. })
    }

    fn paint(&self, ui: &Ui, axis: usize) {
        let p = ui.painter();
        let active = self.response.is_pointer_button_down_on();
        let alpha = if active || self.response.hovered() { 1. } else { self.alpha };
        let radius = if axis==0 { self.track.height() } else { self.track.width() } * 0.5;
        p.rect_filled(self.track, radius, Color32::from_rgba_unmultiplied(34,34,34,(64.*alpha).round() as u8));
        p.rect_filled(self.thumb, radius, Color32::from_rgba_unmultiplied(84,84,84,(255.*(0.4+0.6*alpha)).round() as u8));
        if self.handles && (self.response.hovered() || active) {
            let direction = if axis==0 { vec2(1.,0.) } else { vec2(0.,1.) };
            let half = if axis==0 { self.thumb.width() } else { self.thumb.height() } * 0.5;
            for sign in [-1., 1.] {
                let p0 = self.thumb.center() + direction*(half-3.)*sign;
                let p1 = p0 - direction*3.*sign;
                let normal = vec2(-direction.y, direction.x)*2.;
                p.add(egui::Shape::convex_polygon(vec![p0,p1+normal,p1-normal],Color32::from_gray(160),Stroke::NONE));
            }
        }
    }
}

fn rect_with_bar_padding(mut r: Rect, side: usize) -> Rect {
    match side { 0 => r.min.x += 2., 1 => r.min.y += 2., 2 => r.max.x -= 2., _ => r.max.y -= 2. }
    r
}

pub(crate) struct Canvas {
    pub rect: Rect,
    pub body: Rect,
    pub label: Rect,
    pub markers: Rect,
    ruler_rect: Rect,
    pub ruler: Response,
    marker_response: Response,
    pub response: Response,
    pub bounds: Bounds,
    pub row_height:f32,
    scroll: f32,
    kind: CanvasKind,
    scrollbars: [Option<Scrollbar>; 2],
    view_rect: Rect,
}

impl Canvas {
    pub fn window_rect(&self)->Rect {Rect::from_min_max(self.ruler_rect.min,self.rect.max)}
    pub fn x(&self, frame: f32) -> f32 { egui::remap(frame,self.bounds.x[0]..=self.bounds.x[1],self.view_rect.left()..=self.view_rect.right()) }
    pub fn y(&self, value: f32) -> f32 { egui::remap(value,self.bounds.y[0]..=self.bounds.y[1],self.view_rect.bottom()..=self.view_rect.top()) }
    pub fn time(&self, x: f32) -> f32 { egui::remap(x,self.view_rect.left()..=self.view_rect.right().max(self.view_rect.left()+1.),self.bounds.x[0]..=self.bounds.x[1]) }
    pub fn value(&self, y: f32) -> f32 { egui::remap(y,self.view_rect.bottom().max(self.view_rect.top()+1.)..=self.view_rect.top(),self.bounds.y[0]..=self.bounds.y[1]) }
    pub fn point(&self, p: [f32; 2]) -> Pos2 { pos2(self.x(p[0]), self.y(p[1])) }
    pub fn row(&self, index: usize) -> f32 { self.body.top() + index as f32 * self.row_height - self.scroll }
    pub fn row_at(&self, y: f32) -> usize { ((y - self.body.top() + self.scroll) / self.row_height).max(0.).floor() as usize }
    pub fn rows(&self, count: usize) -> Range<usize> {
        let start = self.row_at(self.body.top()).min(count);
        let end = self.row_at(self.body.bottom()).saturating_add(1).min(count);
        start..end
    }
    pub fn painter(&self, ui: &Ui) -> Painter { ui.painter().with_clip_rect(ui.clip_rect().intersect(self.body)) }
    pub fn row_label(&self, ui: &mut Ui, index: usize) -> Ui {
        let top = self.row(index);
        self.row_label_range(ui,index,[top,top+self.row_height],3.)
    }
    pub fn row_label_range(&self, ui: &mut Ui, index: usize, [top,bottom]: [f32;2], inset:f32) -> Ui {
        let rect = Rect::from_min_max(pos2(self.label.left()+inset,top),pos2(self.label.right()-inset,bottom));
        let mut row = ui.new_child(UiBuilder::new().id_salt(("channel", index)).max_rect(rect).layout(egui::Layout::right_to_left(egui::Align::Center)));
        row.set_clip_rect(self.label.intersect(rect).intersect(ui.clip_rect()));
        row.spacing_mut().item_spacing.x = 3.;
        row
    }
    pub fn row_stripe(&self, ui: &Ui, i: usize, selected: bool) {
        let y = self.row(i);
        let fill = if selected { ui.visuals().selection.bg_fill.gamma_multiply(0.55) }
            else if i % 2 == 0 { ui.visuals().widgets.noninteractive.bg_fill.gamma_multiply(0.37) }
            else { return; };
        ui.painter().with_clip_rect(ui.clip_rect().intersect(Rect::from_min_max(self.label.min, self.body.max)))
            .rect_filled(Rect::from_min_size(pos2(self.label.left(), y), vec2(self.rect.width(), self.row_height)), 0., fill);
    }
    fn draw_base(&self, ui: &Ui, meta: &Meta) {
        let p = ui.painter();
        let sequence = matches!(self.kind, CanvasKind::Sequence{..});
        let linked = !matches!(self.kind, CanvasKind::Sequence{linked:false,..});
        let graph = matches!(self.kind, CanvasKind::Graph | CanvasKind::Drivers);
        let drivers = self.kind == CanvasKind::Drivers;
        let seconds = meta.seconds && !drivers;
        p.rect_filled(self.rect, 0., if sequence { Color32::from_gray(24) } else { BACK });
        if self.label.width() > 0. {
            p.rect_filled(Rect::from_min_max(self.rect.min, pos2(self.label.right(), self.rect.bottom())), 0., CHANNEL_BACK);
        }
        if linked { p.rect_filled(self.ruler_rect, 0., SCRUB_BACK); }

        let font = FontId::proportional(11.);
        let min_spacing = self.bounds.x.iter().map(|x| {
            let label = if seconds { timecode(x.abs(), meta.fps, true) } else { frame_label(x.abs(), 0.) };
            p.layout_no_wrap(label, font.clone(), SCRUB_TEXT).size().x + 6.
        }).fold(meta.grid_pixels, f32::max);
        let scale = self.view_rect.width() / (self.bounds.x[1] - self.bounds.x[0]);
        let fractional = graph && !seconds;
        let base = if drivers { 10 } else { meta.fps.round() as i32 };
        let step = grid_step(base, scale, min_spacing, fractional);
        let plot = self.painter(ui);
        if sequence {
            let first = (self.value(self.body.bottom()).floor() as i32).max(1)|1;
            let last = (self.value(self.body.top()).ceil() as i32).min(first.saturating_add(self.body.height().ceil() as i32));
            for channel in (first..last).step_by(2) {
                let top = self.y(channel as f32+1.);
                let bottom = self.y(channel as f32);
                plot.rect_filled(Rect::from_min_max(pos2(self.body.left(),top),pos2(self.body.right(),bottom)),0.,Color32::from_gray(29));
            }
        }
        if self.rect.height() >= MIN_ANIM_HEIGHT {
            if !matches!(self.kind, CanvasKind::Sequence{grid:false,..}) {
                let line_step=if self.kind==CanvasKind::ClipGraph {grid_step(10,scale,min_spacing,true)} else {step};
                let minor = minor_step(line_step);
                let major = match self.kind {
                    CanvasKind::Animation => 22,
                    CanvasKind::Graph | CanvasKind::Drivers => 26,
                    CanvasKind::Nla => 42,
                    CanvasKind::Sequence {..} => 48,
                    CanvasKind::ClipDopeSheet | CanvasKind::ClipGraph => 24,
                };
                let minor_color = Color32::from_gray(major + 16);
                if !sequence && (fractional || line_step > 1.) && minor * scale > meta.grid_pixels / 5. {
                    for frame in grid_values(self.bounds.x, minor) {
                        plot.vline(self.x(frame).round(), self.body.y_range(), Stroke::new(1., minor_color));
                    }
                }
                let major_color = Color32::from_gray(major);
                for frame in grid_values(self.bounds.x, line_step) {
                    plot.vline(self.x(frame).round(), self.body.y_range(), Stroke::new(1., major_color));
                }
            }
            if matches!(self.kind, CanvasKind::Animation | CanvasKind::Nla | CanvasKind::Graph |
                CanvasKind::ClipGraph | CanvasKind::ClipDopeSheet | CanvasKind::Sequence{linked:true,..}) {
                let [start, end] = meta.scene_range;
                let end = end + if sequence { 1. } else { 0. };
                let shade = Color32::from_rgba_unmultiplied(if sequence { 14 } else { 23 },
                    if sequence { 14 } else { 23 }, if sequence { 14 } else { 23 }, 155);
                self.shade_outside(&plot, [start, end], shade);
                for frame in [start, end] { plot.vline(self.x(frame).round(), self.body.y_range(), Stroke::new(1., Color32::BLACK)); }
                if meta.preview_range {
                    let [start, end] = meta.range;
                    self.shade_outside(&plot, [start, end + if sequence { 1. } else { 0. }],
                        Color32::from_rgba_unmultiplied(136, 52, 0, 72));
                }
            }
        }
        if !linked { return; }
        let ruler = p.with_clip_rect(ui.clip_rect().intersect(self.ruler_rect));
        for frame in grid_values(self.bounds.x, step) {
            let label = if seconds { timecode(frame, meta.fps, step < meta.fps) } else { frame_label(frame, step) };
            ruler.text(pos2(self.x(frame).round(), self.ruler_rect.center().y), Align2::CENTER_CENTER,
                label, font.clone(), SCRUB_TEXT);
        }
    }

    fn shade_outside(&self, p: &Painter, [start, end]: [f32; 2], shade: Color32) {
        let l = self.x(start).clamp(self.body.left(), self.body.right());
        let r = self.x(end).clamp(self.body.left(), self.body.right());
        p.rect_filled(Rect::from_min_max(self.body.min, pos2(l, self.body.bottom())), 0., shade);
        p.rect_filled(Rect::from_min_max(pos2(r, self.body.top()), self.body.max), 0., shade);
    }

    pub fn graph_values(&self, ui: &Ui, minimum:f32, cursor: Option<[f32; 2]>) {
        if self.rect.height() < MIN_ANIM_HEIGHT { return; }
        let p = self.painter(ui);
        let scale = self.view_rect.height() / (self.bounds.y[1] - self.bounds.y[0]);
        let step = grid_step(10, scale, minimum, true);
        let minor = minor_step(step);
        let minor_color=if self.kind==CanvasKind::ClipGraph {Color32::from_gray(40)} else {GRAPH_GRID_MINOR};
        let x_density=self.view_rect.width()/(self.bounds.x[1]-self.bounds.x[0]);
        if minor * x_density > minimum / 5. {
            for v in grid_values(self.bounds.y, minor) {
                p.hline(self.body.x_range(), self.y(v).round(), Stroke::new(1., minor_color));
            }
        }
        let major=if self.kind==CanvasKind::ClipGraph{Color32::from_gray(24)}else{GRAPH_GRID};
        for v in grid_values(self.bounds.y, step) {
            p.hline(self.body.x_range(), self.y(v).round(), Stroke::new(1., major));
        }
        if let Some([x, y]) = cursor {
            let [r, g, b, _] = PLAYHEAD.to_array();
            let tinted = |shade| Color32::from_rgba_unmultiplied(r.saturating_sub(shade), g.saturating_sub(shade), b.saturating_sub(shade), 205);
            p.hline(self.body.x_range(), self.y(y).round(), Stroke::new(2., tinted(10)));
            if self.kind == CanvasKind::Drivers {
                p.vline(self.x(x).round(), self.body.y_range(), Stroke::new(2., tinted(40)));
            }
        }
        for v in grid_values(self.bounds.y, step) {
            p.text(pos2(self.body.left() + 8., self.y(v)), Align2::LEFT_CENTER,
                frame_label(v, step), FontId::proportional(11.), ui.visuals().text_color());
        }
    }
    fn draw_markers(&self, ui: &Ui, meta: &Meta, offset: f32) {
        let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(self.markers));
        p.rect_filled(self.markers, 0., ui.visuals().widgets.noninteractive.bg_fill);
        let lo = self.bounds.x[0] - offset.abs();
        let hi = self.bounds.x[1] + offset.abs();
        let start = meta.markers.partition_point(|m| m.frame < lo).saturating_sub(1);
        let end = meta.markers.partition_point(|m| m.frame <= hi);
        for m in &meta.markers[start..end] {
            let x = self.x(m.frame + if m.selected { offset } else { 0. });
            let y = self.markers.top() + 4.;
            let c = if m.selected { SELECTED } else { ui.visuals().text_color() };
            p.add(egui::Shape::convex_polygon(vec![pos2(x - 4.,y), pos2(x + 4.,y), pos2(x,y+7.)], c, Stroke::NONE));
            p.text(pos2(x + 6., y), Align2::LEFT_TOP, &m.name, FontId::proportional(11.), c);
        }
    }
    pub(crate) fn playhead(&self, ui: &Ui, meta: &Meta, frame: f32) {
        if self.kind == CanvasKind::Drivers || !(self.bounds.x[0]..=self.bounds.x[1]).contains(&frame) { return; }
        let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(Rect::from_min_max(self.ruler_rect.min, self.markers.max)));
        let x = self.x(frame).round();
        let label = if meta.seconds { timecode(frame, meta.fps, true) } else if meta.show_subframe {
            format!("{frame:.2}")
        } else { frame_label(frame, 1.) };
        let text = p.layout_no_wrap(label, FontId::proportional(11.), Color32::WHITE);
        let bounds = Rect::from_min_size(pos2(x - (text.size().x + 8.).max(24.) / 2., self.ruler_rect.top() + 1.),
            vec2((text.size().x + 8.).max(24.) + 1., (self.ruler_rect.height() - 2.).max(0.)));
        let outline = Color32::from_gray(28);
        if self.rect.height() >= MIN_ANIM_HEIGHT {
            let y = bounds.bottom() - 1.;
            let neck = self.ruler_rect.bottom() + 1.;
            p.vline(x, neck..=self.rect.bottom(), Stroke::new(5., outline));
            p.vline(x, neck..=self.rect.bottom(), Stroke::new(2., PLAYHEAD));
            p.add(egui::Shape::convex_polygon(vec![pos2(x - 6., y), pos2(x + 6., y),
                pos2(x + 1., neck), pos2(x - 1., neck)], PLAYHEAD, Stroke::new(1., outline)));
        }
        p.rect_filled(bounds, 4., PLAYHEAD);
        p.rect_stroke(bounds, 4., Stroke::new(1., outline), egui::StrokeKind::Inside);
        let at = bounds.center() - text.size() * 0.5;
        p.galley(at, text, Color32::WHITE);
    }
}

fn grid_divisor(distance: i32) -> i32 {
    [2, 3, 5].into_iter().find(|d| d * 2 == distance)
        .or_else(|| [2, 3, 5].into_iter().find(|d| distance % d == 0))
        .unwrap_or(distance.max(1))
}

fn grid_step_integer(base: i32, scale: f32, min_spacing: f32) -> i32 {
    if !scale.is_finite() || scale <= 0. { return 1; }
    let mut distance = base.max(1);
    if scale * distance as f32 > min_spacing {
        while distance > 1 {
            let next = distance / grid_divisor(distance);
            if scale * (next as f32) < min_spacing { break; }
            distance = next;
        }
    } else {
        while scale * (distance as f32) < min_spacing && distance < 1 << 30 { distance *= 2; }
    }
    distance
}

fn grid_step(base: i32, scale: f32, min_spacing: f32, fractional: bool) -> f32 {
    let step = grid_step_integer(base, scale, min_spacing);
    if step == 1 && fractional {
        grid_step_integer(100, scale / 100., min_spacing) as f32 / 100.
    } else { step as f32 }
}

fn minor_step(step: f32) -> f32 {
    let units = if step > 1. { step } else { step * 100. };
    step / grid_divisor(units.round() as i32) as f32
}

fn grid_values([start, end]: [f32; 2], step: f32) -> impl Iterator<Item = f32> {
    let interval = f64::from(step);
    let first = (f64::from(start) / interval).ceil() as i64;
    let last = (f64::from(end) / interval).floor() as i64;
    (first..=last).map(move |i| (i as f64 * interval) as f32)
}

fn frame_label(frame: f32, step: f32) -> String {
    if step >= 1. { return (frame as i32).to_string(); }
    let digits = if step >= 0.5 { 1 } else if step >= 0.01 { 2 } else { 3 };
    format!("{frame:.digits$}")
}

fn timecode(frame: f32, fps: f32, with_frames: bool) -> String {
    let sign = if frame < 0. { "-" } else { "" };
    let time = f64::from(frame.abs()) / f64::from(fps);
    let whole = time as u64;
    let (h, m) = (whole / 3600, (whole / 60) % 60);
    let s = if with_frames { whole % 60 } else { (time % 60.).round() as u64 };
    let mut clock = if h > 0 { format!("{sign}{h:02}:{m:02}:{s:02}") } else { format!("{sign}{m:02}:{s:02}") };
    if with_frames {
        use std::fmt::Write;
        let frames = ((time.fract() * f64::from(fps)).round()) as u64;
        let _ = write!(clock, "+{frames:02}");
    }
    clock
}

#[cfg(test)]
mod grid_tests {
    use super::*;

    #[test]
    fn timeline_grid_uses_frame_rate_and_prefers_animating_on_twos() {
        assert_eq!(grid_step(24, 1180. / 269., 35., false), 12.);
        assert_eq!(grid_step(30, 1180. / 269., 35., false), 15.);
        assert_eq!(grid_step(24, 18., 35., false), 2.);
        assert_eq!(grid_step(24, 1., 35., false), 48.);
    }

    #[test]
    fn graph_allows_centiframe_grid_with_stable_zero() {
        assert_eq!(grid_step(10, 728. / 2., 35., true), 0.25);
        assert_eq!(grid_step(10, 728. / 2., 35., false), 1.);
        assert_eq!(grid_values([-0.75, 0.75], 0.5).collect::<Vec<_>>(), [-0.5, 0., 0.5]);
    }
}

pub(crate) fn allocate(ui: &mut Ui) -> Rect {
    ui.allocate_exact_size(ui.available_size().max(Vec2::ZERO), Sense::hover()).0
}

pub(crate) fn toggle(ui: &mut Ui, name: &str, label: &str, value: bool) -> bool {
    ui.selectable_label(value, label).on_hover_text(name).clicked()
}
