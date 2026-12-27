use crate::editor::{Cx, Editor, Space};
use crate::timeline::*;
use egui::{Align2, Color32, FontId, PointerButton, Pos2, Rect, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use serde_json::{Value, json};

const CHANNELS: f32 = 200.;
const GRAPH_CHANNELS: f32 = 211.;
const QUERY: &str = r#"
const area = C.window.screen.areas[params.area], space = area.spaces.active, mode = space.mode;
const graph = params.space === 'graph', nla = params.space === 'nla', shapes = mode === 'SHAPEKEY';
const filters = space.dopesheet, active = C.active_object, out = [], seen = new Set();
const asArray = v => Array.from(v ?? []);
const v2 = v => v === undefined || v === null ? null : Array.from(v);
const flag = o => [o.select ?? false, o.mute ?? false, o.lock ?? false, o.hide ?? false, o.is_solo ?? false];
const path = (list, key) => `${list}[${JSON.stringify(key)}]`;
const add = (name, ref, kind, flags, data, indent) => out.push([name, ref, kind, flags, data, indent]);
const addCurve=(f,ref,indent)=>{const row=curve(f,ref,indent);if(row)out.push(row);};
function curve(f, ref, indent, map, name, loadKeys=true) {
    const label = f.data_path ?? '';
    if (!map && filters?.filter_text && !label.toLowerCase().includes(filters.filter_text.toLowerCase())) return;
    if (!map && filters?.show_only_errors && f.is_valid) return;
    const [sx,tx,sy,ty] = map ?? [1,0,1,0];
    const reverse = sx < 0;
    const xy = p => { const v=v2(p); return [sx*v[0]+tx,sy*(v[1]+ty)]; };
    const points=loadKeys ? asArray(f.keyframe_points) : [];
    const keys = points.map((k,i) => {
        const ease=reverse ? points[i-1]??k : k;
        const direction=reverse ? ({EASE_IN:'EASE_OUT',EASE_OUT:'EASE_IN'}[ease.easing]??ease.easing) : ease.easing;
        return [xy(k.co),xy(reverse?k.handle_right:k.handle_left),xy(reverse?k.handle_left:k.handle_right),
            [reverse?k.select_right_handle:k.select_left_handle,k.select_control_point,reverse?k.select_left_handle:k.select_right_handle],
            k.type,ease.interpolation,reverse?k.handle_right_type:k.handle_left_type,reverse?k.handle_left_type:k.handle_right_type,
            direction,ease.amplitude*Math.abs(sy),ease.back,ease.period];
    });
    const data=keys.length || !loadKeys ? keys : asArray(f.sampled_points).map(k => [xy(k.co),null,null,[],'KEYFRAME','LINEAR']);
    if (reverse) data.reverse();
    return [name ?? `${label} (${f.array_index})`,ref,graph && f.extrapolation === 'LINEAR' ? 'linear' : 'curve',
        flag(f),data,indent,null,null,null,null,v2(f.color)];
}
if (!graph && !nla && (mode==='ACTION' && !space.action || shapes && !active?.data?.shape_keys)) return [[],[]];
const native = area.studio_animation_rows;
if (native) {
const selected = new Set(asArray(C.selected_objects).map(o=>o.__h));
const rows=native.map(([record,depth,f,transform,kind,expanded,summary,discrete],i)=>{
    const ref=`C.window.screen.areas[${params.area}].studio_animation_rows[${i}]`;
    if(f) {
        return curve(f,ref+'[2]',depth,transform,record===f?undefined:record.name,!graph);
    }
    if(kind==='Action'){
        const a=record.action, range=a?.frame_range;
        return [a?.name??'<No Action>','','action',[],range?[[a.name,range[0],range[1],'ACTION',false,false,'','NOTHING',false]]:[],
            depth,null,null,null,null,null,'ACTION'];
    }
    if(nla && record.strips){
        const p=ref+'[0]';
        const strips=asArray(record.strips).map((s,j)=>[s.name,s.frame_start,s.frame_end,s.type,s.select,s.mute,`${p}.strips[${j}]`,s.extrapolation,s.active]);
        return [record.name,p,'track',flag(record),strips,depth];
    }
    const object=record.__type==='Object';
    const title=kind || record.name_display || record.name || record.action?.name || record.bl_rna?.name || 'Data';
    const keys=discrete.map(([frame,selected,type])=>[[frame,0],null,null,[false,selected,false],
        ['KEYFRAME','EXTREME','BREAKDOWN','JITTER','MOVING_HOLD','GENERATED'][type]??'KEYFRAME','CONSTANT']);
    const flags=flag(record);
    if (object) {
        flags[0]=selected.has(record.__h);
        if (nla) flags[1]=record.animation_data?.use_nla===false;
    }
    if (mode==='MASK') {flags[2]=record.hide_select===true;flags[3]=record.hide===true;}
    const icon=object ? ({CAMERA:'OUTLINER_OB_CAMERA',MESH:'OUTLINER_OB_MESH',ARMATURE:'OUTLINER_OB_ARMATURE',
        CURVE:'OUTLINER_OB_CURVE',LIGHT:'OUTLINER_OB_LIGHT',EMPTY:'OUTLINER_OB_EMPTY'}[record.type]??'OBJECT_DATA')
        : record.__type==='AnimData' || record.__type==='Action' ? 'ACTION':null;
    return [title,object&&nla&&record.animation_data?path('D.objects',record.name):'',
        kind==='Summary'?'summary':keys.length?'discrete':object?'object':'group',
        flags,keys,depth,expanded,summary,null,null,null,icon];
});
if (mode==='TIMELINE' && !rows.some(row=>row?.[2]==='summary')) {
    rows.unshift(['Summary','','summary',[],[],0,filters?.show_expanded_summary??true]);
}
const src=`C.window.screen.areas[${params.area}].studio_graph_curves`;
const activeCurve=graph ? C._studio_animation_context(area,"active_editable_fcurve")[0]?.__h : undefined;
const curves=graph ? area.studio_graph_curves.map(([f,transform,evaluator],i)=>{
    const row=curve(f,`${src}[${i}][0]`,0,transform);
    row[8]=evaluator;row[9]=transform;row[12]=f.__h===activeCurve;
    return row;
}) : [];
return [rows,curves];
}
function owner(o, ref) {
    if (!o || seen.has(o)) return;
    seen.add(o);
    const ad = o.animation_data;
    if (!ad) return;
    if (nla) {
        const tracks = asArray(ad.nla_tracks);
        if (!ad.action && !tracks.length) return;
        add(o.name ?? 'Data',ref,'object',[false,ad.use_nla===false],[],0);
        if (ad.action && (filters?.show_missing_nla ?? true)) {
            const range = ad.action.frame_range;
            const strips = range ? [[ad.action.name, range[0], range[1], 'ACTION', false, false, '', 'NOTHING', false]] : [];
            add(ad.action.name, '', 'action', [], strips, 1,ad.action);
        }
        for (let i=tracks.length-1; i>=0; i--) {
            const t = tracks[i], p = `${ref}.animation_data.nla_tracks[${i}]`;
            const strips = asArray(t.strips).map((s,j) => [s.name,s.frame_start,s.frame_end,s.type,s.select,s.mute,`${p}.strips[${j}]`,s.extrapolation,s.active]);
            add(t.name,p,'track',flag(t),strips,1,t);
        }
        return;
    }
    const drivers = graph && mode === 'DRIVERS';
    const a = space.action && mode === 'ACTION' ? space.action : ad.action;
    if (!drivers && !a) return;
    const indent = mode === 'ACTION' || shapes ? 0 : 1;
    if (indent && mode !== 'TIMELINE') add(o.name ?? 'Data', '', 'group', [], [], 0,o);
    if (drivers) {
        asArray(ad.drivers).forEach((f,i) => addCurve(f, `${ref}.animation_data.drivers[${i}]`, indent));
        return;
    }
    const ar = path('D.actions', a.name), slot = ad.action_slot_handle;
    asArray(a.layers).forEach((layer,l) => asArray(layer.strips).forEach((strip,s) => {
        asArray(strip.channelbags).forEach((bag,b) => {
            if (slot && bag.slot?.handle !== slot && bag.slot_handle !== slot) return;
            const base = `${ar}.layers[${l}].strips[${s}].channelbags[${b}].fcurves`;
            let group;
            asArray(bag.fcurves).forEach((f,i) => {
                if (f.group && f.group !== group && mode !== 'TIMELINE') add(f.group.name,'','group',[],[],indent,f.group);
                group = f.group;
                addCurve(f, `${base}[${i}]`, indent + (group && mode !== 'TIMELINE' ? 1 : 0));
            });
        });
    }));
}
function drawings(o) {
    if (o.type !== 'GREASEPENCIL') return;
    const gp = o.data, base = path('D.grease_pencils',gp.name);
    add(o.name,'','group',[],[],0);
    asArray(gp.layers).forEach((l,i) => {
        const keys = asArray(l.frames).map(f => [[f.frame_number,0],null,null,[false,f.select,false],f.keyframe_type,'CONSTANT']);
        add(l.name,`${base}.layers[${i}]`,'drawing',flag(l),keys.sort((a,b)=>a[0][0]-b[0][0]),1);
    });
}
if (mode === 'MASK') {
    for (const m of D.masks) asArray(m.layers).forEach((layer,i) => {
        const keys = asArray(layer.shape_key_frames).map(s => [[s[0],0],null,null,[false,s[1],false],'KEYFRAME','CONSTANT']);
        keys.sort((a,b)=>a[0][0]-b[0][0]);
        add(layer.name,`${path('D.masks',m.name)}.layers[${i}]`,'mask',[false,false,layer.hide_select,layer.hide,false],keys,0);
    });
} else if (shapes) {
    const keys = active?.data?.shape_keys;
    if (keys) owner(keys,path('D.shape_keys',keys.name));
} else if (mode === 'ACTION') {
    if (active) owner(active,path('D.objects',active.name));
} else {
    const onlySelected = filters?.show_only_selected || (mode === 'TIMELINE' && C.scene.show_keys_from_selected_only);
    const objects = asArray(onlySelected ? C.selected_objects : C.view_layer.objects);
    if (!nla && mode !== 'GPENCIL') {
        owner(C.scene,path('D.scenes',C.scene.name));
        if (C.scene.world) owner(C.scene.world,path('D.worlds',C.scene.world.name));
    }
    for (const o of objects) {
        if (!filters?.show_hidden && o.hide_viewport) continue;
        if (mode === 'GPENCIL') { drawings(o); continue; }
        const ref = path('D.objects',o.name);
        owner(o,ref);
        if (!nla && o.data) {
            owner(o.data,ref+'.data');
            owner(o.data.shape_keys,ref+'.data.shape_keys');
            for (const m of asArray(o.data.materials)) if (m) {
                const ref = path('D.materials',m.name);
                owner(m,ref);
                owner(m.node_tree,ref+'.node_tree');
            }
        }
    }
}
return [out,graph ? out.filter(row=>row[2]==='curve'||row[2]==='linear') : []];
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Interpolation { Constant, Linear, Bezier, Sine, Quad, Cubic, Quart, Quint, Expo, Circ, Back, Bounce, Elastic }

impl Interpolation {
    fn parse(s: &str) -> Self {
        match s {
            "CONSTANT" => Self::Constant, "LINEAR" => Self::Linear, "SINE" => Self::Sine,
            "QUAD" => Self::Quad, "CUBIC" => Self::Cubic, "QUART" => Self::Quart,
            "QUINT" => Self::Quint, "EXPO" => Self::Expo, "CIRC" => Self::Circ,
            "BACK" => Self::Back, "BOUNCE" => Self::Bounce, "ELASTIC" => Self::Elastic, _ => Self::Bezier,
        }
    }
}

struct Key {
    points: [[f32; 2]; 3],
    selected: [bool; 3],
    kind: String,
    interpolation: Interpolation,
    interpolation_name: String,
    handles: [String; 2],
    amplitude: f32,
    back: f32,
}

impl Key {
    fn parse(v: &Value) -> Option<Self> {
        let center = pair(&v[0])?;
        let s = |i: usize| v[i].as_str().unwrap_or("").to_owned();
        let n = |i: usize| v[i].as_f64().unwrap_or(0.) as f32;
        let key = Self { points: [pair(&v[1]).unwrap_or(center),center,pair(&v[2]).unwrap_or(center)],
            selected: [0,1,2].map(|i| v[3][i].as_bool().unwrap_or(false)), kind:s(4),
            interpolation:Interpolation::parse(v[5].as_str().unwrap_or("")), interpolation_name:s(5),
            handles:[s(6),s(7)],amplitude:n(9),back:n(10) };
        Some(key)
    }
    fn time(&self) -> f32 { self.points[1][0] }
    fn selected(&self) -> bool { self.selected.contains(&true) }
    fn moved(&self, offset: [f32; 2], side: Option<HandleSide>) -> [[f32; 2]; 3] {
        std::array::from_fn(|i| {
            let p = self.points[i];
            let moves=side.map_or(self.selected[1]||self.selected[i],|side|side.part()==i&&self.selected[i]);
            if moves { [p[0]+offset[0],p[1]+offset[1]] } else { p }
        })
    }
    fn info(&self) -> String {
        format!("Frame {:.3} · Value {:.3}\n{} · {}\nHandles: {} / {}", self.points[1][0], self.points[1][1], self.kind,
            self.interpolation_name, self.handles[0], self.handles[1])
    }
}

struct Strip {
    name:String, interval:[f32;2], kind:String, selected:bool, mute:bool, path:String, active:bool,
    hold_before:bool, hold_after:bool,
}

impl Strip {
    fn color(&self)->Color32 {
        let (idle,selected)=match self.kind.as_str() {
            "TRANSITION"=>(0x1c2630,0x2e75db),
            "META"=>(0x332642,0x692196),
            "SOUND"=>(0x2b3d3d,0x1f7a7a),
            _=>(0x0d0d0d,0xff8c00),
        };
        let rgb=if self.selected {selected} else {idle};
        Color32::from_rgb((rgb>>16) as u8,(rgb>>8) as u8,rgb as u8)
    }

    fn draw_interval(&self,previous:bool,next:Option<&Self>)->[f32;2] {
        [
            if self.hold_before&&!previous {f32::NEG_INFINITY} else {self.interval[0]},
            if self.hold_after {next.map_or(f32::INFINITY,|n|n.interval[0].max(self.interval[1]))} else {self.interval[1]},
        ]
    }
}

struct Row {
    name: String, path: String, kind: String, flags: [bool; 5], depth: usize,
    keys: Vec<Key>, strips: Vec<Strip>, color: Color32, expanded:Option<bool>, aggregate:Vec<(f32,bool,u8,u8)>,
    evaluator:Option<ba_blend::rig::FCurve>, transform:[f32;4], icon:Option<String>, active:bool,
}

impl Row {
    fn parse(v: &Value, index: usize) -> Self {
        let s = |i: usize| v[i].as_str().unwrap_or("").to_owned();
        let kind = s(2);
        let blocks = matches!(kind.as_str(), "track" | "action");
        let strips = if blocks { items(&v[4]).filter_map(|v| Some(Strip {
            name:v[0].as_str()?.to_owned(),interval:[v[1].as_f64()? as f32,v[2].as_f64()? as f32],kind:v[3].as_str()?.to_owned(),
            selected:v[4].as_bool().unwrap_or(false),mute:v[5].as_bool().unwrap_or(false),path:v[6].as_str()?.to_owned(),
            hold_before:v[7]=="HOLD",hold_after:matches!(v[7].as_str(),Some("HOLD"|"HOLD_FORWARD")),active:v[8]==true,
        })).collect() } else { Vec::new() };
        let keys = if blocks { Vec::new() } else { items(&v[4]).filter_map(Key::parse).collect() };
        let color=<[f32;3] as serde::Deserialize>::deserialize(&v[10]).ok()
            .filter(|v|v.iter().any(|&c|c>0.))
            .map_or_else(||egui::ecolor::Hsva::new((index as f32 * 0.618_034).fract(),0.55,0.88,1.).into(),|rgb|{
                let [r,g,b]=rgb.map(|c|(c.clamp(0.,1.)*255.).round() as u8);
                Color32::from_rgb(r,g,b)
            });
        Self {name:s(0),path:s(1),kind,flags:std::array::from_fn(|i|v[3][i].as_bool().unwrap_or(false)),
            depth:v[5].as_u64().unwrap_or(0) as usize, keys, strips, color,expanded:v[6].as_bool(),
            aggregate:items(&v[7]).filter_map(|k|Some((k[0].as_f64()? as f32,k[1].as_bool()?,
                k[2].as_u64().unwrap_or(0) as u8,k[3].as_u64().unwrap_or(0) as u8))).collect(),
            evaluator:v.get(8).and_then(|v|serde::Deserialize::deserialize(v).ok()),
            transform:v.get(9).and_then(|v|serde::Deserialize::deserialize(v).ok()).unwrap_or([1.,0.,1.,0.]),
            icon:v[11].as_str().map(str::to_owned),active:v[12]==true}
    }

    fn graph_handle(&self,key:usize,part:usize,selected_only:bool) -> bool {
        let item=&self.keys[key];
        let owner=if part==0 {key.saturating_sub(1)} else {key};
        !self.flags[2] && (!selected_only || item.selected()) && item.points[part]!=item.points[1]
            && self.keys[owner].interpolation_name=="BEZIER"
    }

    fn graph_stroke(&self) -> Stroke {
        let color=if self.flags[1] {self.color.gamma_multiply(0.45)} else {self.color};
        Stroke::new(if self.active && !self.flags[2] {2.5} else {1.},color)
    }
}

#[derive(Clone, Copy)]
enum GraphItem { Segment(usize,usize), Key(usize,usize), Edge(usize,bool), Modified(usize) }

impl GraphItem {
    fn row(self)->usize {
        match self{Self::Segment(r,_)|Self::Key(r,_)|Self::Edge(r,_)|Self::Modified(r)=>r}
    }
}

#[derive(Default)]
struct Model {
    rows: Vec<Row>, curves: Vec<Row>, index: Spatial, graph: Vec<GraphItem>, moving: Vec<usize>,
    strips: Vec<(usize,usize)>, strip_index: Spatial, summary: Vec<(f32,bool,u8,u8)>,
}

impl Model {
    fn new(data: &Value, graph: bool, extrapolate:bool) -> Self {
        let parse=|rows:&Value|items(rows).enumerate().map(|(i,v)|Row::parse(v,i)).collect::<Vec<_>>();
        let mut m = Self { rows:parse(&data[0]), curves:parse(&data[1]), ..Self::default() };
        let mut bounds = Vec::new();
        let mut strip_bounds = Vec::new();
        for (r,row) in m.rows.iter().enumerate() {
            for (k, strip) in row.strips.iter().enumerate() {
                let x=strip.draw_interval(k>0,row.strips.get(k+1));
                strip_bounds.push((m.strips.len(),Bounds {x,y:[r as f32,r as f32]}));
                m.strips.push((r,k));
            }
            if !graph {
                m.summary.extend(row.keys.iter().map(|k| (k.time(),k.selected(),0,0)));
            }
        }
        for (r,row) in m.curves.iter().enumerate() {
            if row.flags[3] { continue; }
            let mut add = |item, b, moving| {
                let i = m.graph.len();
                bounds.push((i,b));
                if moving && !row.flags[2] { m.moving.push(i); }
                m.graph.push(item);
            };
            let modified=row.evaluator.as_ref().is_some_and(|f|f.flag&64==0&&
                (f.cycles.is_some()||f.modifiers.iter().any(|m|m.flag&9==0)));
            for (k,key) in row.keys.iter().enumerate() {
                add(GraphItem::Key(r,k), hull(&key.points), key.selected());
                if !modified&&let Some(next) = row.keys.get(k+1) {
                    add(GraphItem::Segment(r,k), segment_bounds(key,next), key.selected() || next.selected());
                }
            }
            if modified {
                add(GraphItem::Modified(r),modified_bounds(row,extrapolate),row.keys.iter().any(Key::selected));
            }else if extrapolate&&let (Some(first),Some(last)) = (row.keys.first(),row.keys.last()) {
                let edge = |key: &Key, right: bool| {
                    let [x,y] = key.points[1];
                    let inf = f32::INFINITY;
                    let x = if right { [x,inf] } else { [-inf,x] };
                    Bounds {x,y:if row.kind == "linear" && row.keys.len()>1 { [-inf,inf] } else { [y,y] }}
                };
                add(GraphItem::Edge(r,false),edge(first,false),first.selected());
                add(GraphItem::Edge(r,true),edge(last,true),last.selected());
            }
        }
        m.index = Spatial::new(bounds);
        m.strip_index = Spatial::new(strip_bounds);
        m.summary.sort_unstable_by(|a,b| a.0.total_cmp(&b.0));
        m.summary.dedup_by(|b,a| { if a.0 == b.0 { a.1 |= b.1; true } else { false } });
        m
    }
}

#[derive(Clone, Copy)]
enum HandleSide { Left, Right }

impl HandleSide {
    fn part(self)->usize {match self{Self::Left=>0,Self::Right=>2}}
    fn name(self)->&'static str {match self{Self::Left=>"LEFT",Self::Right=>"RIGHT"}}
}

#[derive(Clone, Copy)]
enum Drag {
    Keys, SelectMove(Pos2), MarkerlessScrub, Box,
    Handle {side:HandleSide,select:Option<Pos2>,start:Option<Pos2>},
}

pub struct Animation {
    space: Space,
    view: View,
    meta: Meta,
    meta_rev: Option<u64>,
    model: Model,
    model_rev: Option<u64>,
    model_area: Option<usize>,
    drag: Option<(Drag,Pos2)>,
    lasso: Vec<Pos2>,
    time_drag: Option<(TimeMode,ModalDrag)>,
    box_gesture: Option<crate::timeline::BoxGesture>,
    channel_box: Option<Pos2>,
    focus_search: bool,
    channel_search: String,
    sidebar_tab: String,
    error: Option<String>,
}

impl Animation {
    pub fn new(space: Space) -> Self {
        Self { space, view:View::default(), meta:Meta::default(), meta_rev:None, model:Model::default(),
            model_rev:None, model_area:None, drag:None, lasso:Vec::new(), time_drag:None, box_gesture:None,channel_box:None,
            focus_search:false, channel_search:String::new(), sidebar_tab:String::new(), error:None }
    }

    fn refresh(&mut self, cx: &mut Cx<'_>) {
        if self.model_area != Some(cx.area) {
            self.model_area = Some(cx.area);
            self.meta_rev = None;
            self.model_rev = None;
            self.view = View::default();
            self.lasso.clear();
            self.time_drag=None;
            self.box_gesture=None;
            self.channel_box=None;
            self.channel_search.clear();
            self.sidebar_tab.clear();
        }
        self.error = self.meta.read(cx.client,cx.area,&mut self.meta_rev);
        if self.meta.playing && self.model_rev.is_some() { return; }
        let revision = cx.client.revision();
        if self.model_rev == Some(revision) { return; }
        let space = match self.space { Space::Graph=>"graph", Space::Nla=>"nla", _=>"action" };
        let key = format!("timeline/{space}/rows/{}",cx.area);
        match cx.client.panel_query_versioned(&key,QUERY,json!({"area":cx.area,"space":space}),crate::client::PanelReadScope::MeshSelectionInvariant) {
            Some((r,Ok(v))) if Some(r) != self.model_rev => {
                self.model = Model::new(v,self.space==Space::Graph,self.meta.show_extrapolation);
                if self.space==Space::Graph && self.view.y.is_none() {
                    let [mut low,mut high] = [f32::INFINITY,f32::NEG_INFINITY];
                    for y in self.model.curves.iter().filter(|r| !r.flags[3]).flat_map(|r|r.keys.iter().map(|k|k.points[1][1])) {
                        low = low.min(y); high = high.max(y);
                    }
                    if low.is_finite() && high.is_finite() {
                        let pad = ((high-low)*0.12).max(0.01);
                        self.view.y = Some([low-pad,high+pad]);
                    }
                }
                self.model_rev=Some(r);
            }
            Some((_,Err(e))) => self.error=Some(e.clone()),
            _=>{}
        }
    }

    fn channel_search(&mut self, ui: &mut Ui, cx: &mut Cx<'_>, rect: Rect) {
        let id = ui.id().with(("animation-channel-filter", cx.area));
        if !ui.memory(|m| m.has_focus(id)) && self.channel_search != self.meta.channel_filter {
            self.channel_search.clone_from(&self.meta.channel_filter);
        }
        let input = Rect::from_min_max(rect.left_top() + vec2(2., 2.), rect.right_bottom() - vec2(24., 2.));
        let icon = Rect::from_center_size(input.left_center() + vec2(10., 0.), vec2(16., 16.));
        let text = Rect::from_min_max(input.min + vec2(20., 0.), input.max);
        let p = ui.painter().with_clip_rect(rect);
        p.rect_filled(input, 3., Color32::from_gray(24));
        p.rect_stroke(input, 3., Stroke::new(1., Color32::from_gray(78)), StrokeKind::Inside);
        if let Some(search) = crate::layout_data::icons::image(ui, "VIEWZOOM") { search.paint_at(ui, icon); }
        let owner = format!("C.window.screen.areas[{}].spaces.active.dopesheet", cx.area);
        if self.focus_search {
            ui.memory_mut(|m| m.request_focus(id));
            self.focus_search = false;
        }
        if text.is_positive() && ui.put(text, egui::TextEdit::singleline(&mut self.channel_search)
            .id(id).frame(egui::Frame::NONE).margin(egui::Margin::same(0)).hint_text("Search")
            .font(FontId::proportional(11.))).changed()
        {
            cx.client.set(&owner, "filter_text", json!(&self.channel_search));
        }
        let invert = Rect::from_min_max(pos2(input.right(), input.top()), pos2(rect.right() - 2., input.bottom()));
        let pressed = ui.put(invert, egui::Button::new(crate::layout_data::icons::rich(ui, "ARROW_LEFTRIGHT", ""))
            .selected(self.meta.channel_filter_invert)).on_hover_text("Invert the search filter");
        if pressed.clicked() {
            cx.client.set(&owner, "use_filter_invert", json!(!self.meta.channel_filter_invert));
        }
    }

    fn channel(&self, ui: &mut Ui, cx: &mut Cx<'_>, canvas: &Canvas, i: usize, row: &Row) {
        let nla=self.space==Space::Nla;
        let graph=self.space==Space::Graph;
        let y=canvas.row(i);
        let backdrop=match row.kind.as_str(){
            "summary"=>Some([77,39,39]),
            "object"=>Some(if row.flags[0]{[25,78,128]}else{[50;3]}),
            "action" if nla=>Some([77,59,23]),
            "track" if nla=>Some([38;3]),
            "group" if row.icon.as_deref()==Some("ACTION")=>Some([15,44,77]),
            _=>None,
        };
        if let Some([r,g,b])=backdrop{
            let label_area=Rect::from_min_max(pos2(canvas.label.left(),y),pos2(canvas.label.right(),y+canvas.row_height));
            ui.painter().with_clip_rect(canvas.label.intersect(ui.clip_rect()))
                .rect_filled(label_area,0.,Color32::from_rgb(r,g,b));
            if !graph && (!nla || row.kind=="action") && self.meta.mode!="TIMELINE" {
                let stripe=Rect::from_min_max(pos2(canvas.body.left(),y),pos2(canvas.body.right(),y+canvas.row_height));
                canvas.painter(ui).rect_filled(stripe,0.,Color32::from_rgba_unmultiplied(r,g,b,if row.kind=="summary"{102}else{77}));
            }
        } else if !graph {
            canvas.row_stripe(ui,i,row.flags[0]);
        }
        if canvas.label.width() < 5. { return; }
        let mut label = canvas.row_label(ui,i);
        let [_,mute,lock,hide,solo] = row.flags;
        if !row.path.is_empty() {
            let lock_icon = if lock { "LOCKED" } else { "UNLOCKED" };
            let mute_icon = if mute { "CHECKBOX_DEHLT" } else { "CHECKBOX_HLT" };
            let hide_icon = if hide { "HIDE_ON" } else { "HIDE_OFF" };
            let props: &[(&str,&str,&str,bool)] = match row.kind.as_str() {
                "object" if nla=>&[("use_nla",mute_icon,"Evaluate NLA",!mute)],
                "track"=>&[("is_solo",if solo{"SOLO_ON"}else{"SOLO_OFF"},"Solo Track",solo),("lock",lock_icon,"Lock Track",lock),
                    ("mute",mute_icon,"Mute Track",mute)],
                "drawing"=>&[("lock",lock_icon,"Lock Layer",lock),("hide",hide_icon,"Hide Layer",hide)],
                "mask"=>&[("hide_select",lock_icon,"Restrict Selection",lock),("hide",hide_icon,"Hide Layer",hide)],
                _=>&[("lock",lock_icon,"Lock Curve",lock),("mute",mute_icon,"Mute Curve",mute),("hide",hide_icon,"Hide Curve",hide)],
            };
            for &(prop,icon,tip,value) in props {
                if crate::layout_data::icons::image(&label, icon)
                    .is_some_and(|image| label.add(image.sense(egui::Sense::click()).alt_text(tip)).on_hover_text(tip).clicked())
                {
                    if prop=="use_nla" {cx.client.set(&format!("{}.animation_data",row.path),prop,json!(!value));}
                    else {cx.client.set(&row.path,prop,json!(!value));}
                }
            }
        }
        let mut remaining = label.available_rect_before_wrap();
        remaining.min.x=(remaining.min.x+row.depth as f32*11.).min(remaining.max.x);
        if let Some(expanded)=row.expanded {
            let mut arrow=remaining;arrow.max.x=(arrow.min.x+15.).min(arrow.max.x);
            let toggle=label.interact(arrow,label.id().with("expand"),egui::Sense::click());
            if let Some(image) = crate::layout_data::icons::image(&label, if expanded {"DOWNARROW_HLT"} else {"RIGHTARROW"}) {
                image.paint_at(&label, Rect::from_center_size(arrow.center(), vec2(12., 12.)));
            }
            if toggle.clicked(){
                if row.kind=="summary" {
                    let owner=format!("C.window.screen.areas[{}].spaces.active.dopesheet",cx.area);
                    cx.client.set(&owner,"show_expanded_summary",json!(!expanded));
                } else {
                    cx.client.edit("Expand Animation Channel","C.window.screen.areas[params.area].studio_animation_expand(params.row,params.on)",
                        json!({"area":cx.area,"row":i,"on":!expanded}));
                }
            }
            remaining.min.x=arrow.max.x;
        }
        if let Some(icon)=row.icon.as_deref().and_then(|name|crate::layout_data::icons::image(&label,name)) {
            let rect=Rect::from_center_size(remaining.left_center()+vec2(8.,0.),Vec2::splat(16.));
            icon.paint_at(&label,rect);
            remaining.min.x=(remaining.min.x+17.).min(remaining.max.x);
        }
        let rename=label.id().with(("rename",cx.area,i));
        if remaining.width() > 2. && let Some(mut text)=ui.data(|data|data.get_temp::<String>(rename)) {
            let edit=label.put(remaining,egui::TextEdit::singleline(&mut text));
            let (enter,cancel)=label.input(|input|(input.key_pressed(egui::Key::Enter),input.key_pressed(egui::Key::Escape)));
            if enter||cancel||edit.lost_focus() {
                if !cancel&&text!=row.name {cx.client.set(&row.path,"name",json!(text));}
                ui.data_mut(|data|data.remove::<String>(rename));
            }else{
                edit.request_focus();
                ui.data_mut(|data|data.insert_temp(rename,text));
            }
        }else if remaining.width() > 2. {
            let text_rect = remaining.shrink2(vec2(1.,0.));
            let click = label.interact(text_rect,label.id().with("name"),egui::Sense::click()).on_hover_text(&row.name);
            match self.space{
                Space::Nla=>{click.clone().context_menu(|ui|entries(ui,cx,"NLA_MT_channel_context_menu","CHANNELS"));}
                Space::DopeSheet=>{click.clone().context_menu(|ui|entries(ui,cx,"DOPESHEET_MT_channel_context_menu","CHANNELS"));}
                _=>{}
            }
            let color = if matches!(row.kind.as_str(),"curve"|"linear") {row.color}
                else if row.kind=="object" && row.flags[0] || nla && row.kind=="track" && row.flags[0] {SELECTED}
                else {ui.visuals().text_color()};
            label.painter().text(text_rect.left_center(),Align2::LEFT_CENTER,
                &row.name,FontId::proportional(11.),if mute || hide { color.gamma_multiply(0.55) } else { color });
            let mods = ui.input(|i|i.modifiers);
            let pt = self.meta.channel_pixel(i,self.space==Space::Nla);
            if click.double_clicked() {
                if row.path.is_empty()||matches!(row.kind.as_str(),"curve"|"linear") {
                    invoke(cx,"anim.channel_select_keys",json!({"extend":mods.shift}),"CHANNELS",event(pt,mods));
                }else{
                    ui.data_mut(|data|data.insert_temp(rename,row.name.clone()));
                }
            }else if click.clicked() {
                if self.space == Space::Nla {
                    invoke(cx,"nla.channels_click",json!({"extend":mods.shift||mods.ctrl}),"CHANNELS",event(pt,mods));
                }else{
                    invoke(cx,"anim.channels_click",json!({"extend":mods.ctrl&&!mods.shift,
                        "extend_range":mods.shift&&!mods.ctrl,"children_only":mods.shift&&mods.ctrl}),"CHANNELS",event(pt,mods));
                }
            }
        }
    }

    /// Box selection and view picking that start anywhere in the channel list.
    fn channel_gestures(&mut self,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas,nla:bool) {
        let (pressed,released,at,mods,cancel,pick)=ui.input(|i|(i.pointer.button_pressed(PointerButton::Primary),
            i.pointer.button_released(PointerButton::Primary),i.pointer.latest_pos(),i.modifiers,
            i.key_pressed(egui::Key::Escape),i.modifiers.alt&&i.pointer.button_pressed(PointerButton::Middle)));
        if cancel{self.channel_box=None;}
        let Some(at)=at else{return;};
        let inside=c.label.contains(at);
        let pixel=|p:Pos2|self.meta.channel_row_pixel(((p.y-c.row(0))/c.row_height).max(0.),nla);
        if pick&&inside{
            invoke(cx,"anim.channel_view_pick",json!({}),"CHANNELS",event(pixel(at),mods));
        }
        if pressed&&inside{self.channel_box=Some(at);}
        let Some(start)=self.channel_box else{return;};
        let dragged=(at-start).length_sq()>36.;
        if released{
            self.channel_box=None;
            if dragged{
                let [_,a]=pixel(start);let [_,b]=pixel(at);
                op(cx,"anim.channels_select_box",json!({"xmin":0,"xmax":c.label.width().round() as i32,"ymin":a.min(b),"ymax":a.max(b),
                    "extend":mods.shift,"deselect":mods.ctrl}),"CHANNELS");
            }
        }else if dragged{
            ui.painter().with_clip_rect(c.label).rect_stroke(Rect::from_two_pos(start,at),0.,Stroke::new(1.,PLAYHEAD),StrokeKind::Inside);
        }
    }

    fn graph_item(&self, canvas: &Canvas, p: &egui::Painter, item: GraphItem, offset: [f32;2],
        side:Option<HandleSide>,evaluator:Option<&dyn Fn(f32)->f32>,interval:Option<[f32;2]>)
    {
        let r=item.row();
        let row = &self.model.curves[r];
        let stroke=row.graph_stroke();
        match item {
            GraphItem::Key(_,k) => {
                let key = &row.keys[k];
                let [left,mid,right] = key.moved(offset,side).map(|p|canvas.point(p));
                if self.meta.show_handles {
                    for (i,pos) in [(0,left),(2,right)] {
                        if !row.graph_handle(k,i,self.meta.selected_handles) {continue;}
                        let fill=if key.selected[i]{Color32::from_rgb(255,133,0)}else{Color32::BLACK};
                        let line=graph_handle_color(&key.handles[i/2],key.selected[1]||key.selected[i]);
                        p.line_segment([mid,pos],Stroke::new(1.,line));
                        p.circle_stroke(pos,2.5,Stroke::new(1.5,fill));
                    }
                }
                key_shape(p,mid,if key.selected[1] { SELECTED } else { stroke.color },&key.kind,0);
            }
            other=>if let Some(value)=evaluator {
                let range=match other {
                    GraphItem::Segment(_,k)=>{
                        let a=row.keys[k].moved(offset,side)[1][0];
                        let b=row.keys[k+1].moved(offset,side)[1][0];
                        [a.min(b),a.max(b)]
                    }
                    GraphItem::Edge(_,right)=>if self.meta.show_extrapolation {
                        let Some([a,b])=interval else{return;};
                        if right{[b,f32::INFINITY]}else{[f32::NEG_INFINITY,a]}
                    }else{return;},
                    GraphItem::Modified(_)=>if self.meta.show_extrapolation {canvas.bounds.x}
                        else{interval.unwrap_or(canvas.bounds.x)},
                    GraphItem::Key(..)=>unreachable!(),
                };
                draw_evaluated(p,canvas,range,value,stroke);
            },
        }
    }

    fn draw_graph(&self, ui: &Ui, canvas: &Canvas, offset: [f32;2], side:Option<HandleSide>) {
        let p = canvas.painter(ui);
        canvas.graph_values(ui, self.meta.grid_pixels, self.meta.graph_cursor);
        let dragging = offset != [0.,0.];
        let margin_x=(canvas.bounds.x[1]-canvas.bounds.x[0])*6./canvas.body.width().max(1.);
        let margin_y=(canvas.bounds.y[1]-canvas.bounds.y[0])*6./canvas.body.height().max(1.);
        let visible=Bounds {x:[canvas.bounds.x[0]-margin_x,canvas.bounds.x[1]+margin_x],y:[canvas.bounds.y[0]-margin_y,canvas.bounds.y[1]+margin_y]};
        let mut paint:Vec<_>=self.model.index.visible(visible).collect();
        if dragging {
            let previous=Bounds {x:[visible.x[0]-offset[0],visible.x[1]-offset[0]],y:[visible.y[0]-offset[1],visible.y[1]-offset[1]]};
            paint.extend(self.model.index.visible(previous).filter(|&i|
                self.model.moving.binary_search(&i).is_ok()&&!self.graph_bounds(self.model.graph[i]).overlaps(visible)));
        }
        paint.sort_unstable();
        for items in paint.chunk_by(|&a,&b|self.model.graph[a].row()==self.model.graph[b].row()) {
            let row=&self.model.curves[self.model.graph[items[0]].row()];
            let [tx,bx,sy,by]=row.transform;
            let moved=dragging&&items.iter().any(|i|self.model.moving.binary_search(i).is_ok());
            let mut preview=moved.then(||row.evaluator.clone()).flatten();
            if let Some(curve)=&mut preview {
                let reverse=tx<0.;
                let last=curve.keyframes.len().saturating_sub(1);
                let to_native=|[x,y]:[f32;2]|[(x-bx)/tx,y/sy-by];
                for (i,k) in curve.keyframes.iter_mut().enumerate() {
                    let index=if reverse{last-i}else{i};
                    if let Some(key)=row.keys.get(index).filter(|k|k.selected()){
                        let [left,mid,right]=key.moved(offset,side).map(to_native);
                        [k.frame,k.value]=mid;k.co=mid;
                        [k.handle_left,k.handle_right]=if reverse{[right,left]}else{[left,right]};
                    }
                }
                curve.keyframes.sort_by(|a,b|a.frame.total_cmp(&b.frame));
            }
            let curve=preview.as_ref().or(row.evaluator.as_ref());
            let evaluate=curve.and_then(|f|ba_anim::fcurve::prepare(f).ok());
            let value=|x|evaluate.as_ref().and_then(|v|v((x-bx)/tx).ok()).map_or(f32::NAN,|v|sy*(v+by));
            let interval=curve.and_then(|v|Some([tx*v.keys().first()?.frame+bx,tx*v.keys().last()?.frame+bx]))
                .map(|[a,b]|[a.min(b),a.max(b)]);
            if let Some(curve)=preview.as_ref().filter(|_|evaluate.is_some())
                && let Some([first,last])=interval
            {
                let stroke=row.graph_stroke();
                let at=|key:&ba_blend::rig::Keyframe|tx*key.frame+bx;
                let keys=curve.keys();
                for pair in keys.windows(2){
                    let (a,b)=(at(&pair[0]),at(&pair[1]));
                    draw_evaluated(&p,canvas,[a.min(b),a.max(b)],&value,stroke);
                }
                if self.meta.show_extrapolation {
                    draw_evaluated(&p,canvas,[f32::NEG_INFINITY,first],&value,stroke);
                    draw_evaluated(&p,canvas,[last,f32::INFINITY],&value,stroke);
                }
                for &i in items {
                    if matches!(self.model.graph[i],GraphItem::Key(..)){
                        self.graph_item(canvas,&p,self.model.graph[i],offset,side,None,interval);
                    }
                }
            }else{
                for &i in items {
                    let delta=if moved&&self.model.moving.binary_search(&i).is_ok(){offset}else{[0.;2]};
                    self.graph_item(canvas,&p,self.model.graph[i],delta,side,evaluate.as_ref().map(|_|&value as &dyn Fn(f32)->f32),interval);
                }
            }
        }
    }

    fn graph_bounds(&self, item: GraphItem) -> Bounds {
        match item {
            GraphItem::Modified(r)=>modified_bounds(&self.model.curves[r],self.meta.show_extrapolation),
            GraphItem::Key(r,k)=>hull(&self.model.curves[r].keys[k].points),
            GraphItem::Segment(r,k)=>segment_bounds(&self.model.curves[r].keys[k],&self.model.curves[r].keys[k+1]),
            GraphItem::Edge(r,right)=>{
                let row=&self.model.curves[r]; let key=if right {row.keys.last().unwrap()} else {row.keys.first().unwrap()};
                let [x,y]=key.points[1]; let inf=f32::INFINITY;
                Bounds{x:if right {[x,inf]}else{[-inf,x]},y:if row.kind=="linear"&&row.keys.len()>1 {[-inf,inf]}else{[y,y]}}
            }
        }
    }

    fn graph_hit(&self, c: &Canvas, at: Pos2) -> Option<(&Row,&Key,usize)> {
        let b=Bounds{x:[c.time(at.x-9.),c.time(at.x+9.)],y:[c.value(at.y+9.),c.value(at.y-9.)]};
        let mut hit=None;
        let mut dist=9.0_f32.powi(2);
        for i in self.model.index.visible(b) {
            let GraphItem::Key(r,k)=self.model.graph[i] else {continue};
            let row=&self.model.curves[r]; let key=&row.keys[k];
            for part in [1,0,2] {
                if part!=1 && (!self.meta.show_handles || !row.graph_handle(k,part,self.meta.selected_handles)) {continue;}
                let d=c.point(key.points[part]).distance_sq(at);
                if d<dist {dist=d;hit=Some((row,key,part));}
            }
        }
        hit
    }

    fn action_hit(&self,c:&Canvas,at:Pos2)->Option<(&Row,&Key)> {
        let row=self.model.rows.get(c.row_at(at.y))?;
        let f=c.time(at.x);
        let i=row.keys.partition_point(|k|k.time()<f);
        [row.keys.get(i),i.checked_sub(1).and_then(|i|row.keys.get(i))].into_iter().flatten()
            .min_by(|a,b|(a.time()-f).abs().total_cmp(&(b.time()-f).abs()))
            .filter(|k|(c.x(k.time())-at.x).abs()<8.).map(|k|(row,k))
    }

    fn draw_keys(&self,ui:&Ui,c:&Canvas,offset:f32,timeline:bool) {
        let p=c.painter(ui);
        if timeline {
            let summary = self.model.rows.first().filter(|r| r.kind == "summary")
                .filter(|r|!r.aggregate.is_empty())
                .map_or(self.model.summary.as_slice(), |r| &r.aggregate);
            let lo=summary.partition_point(|p|p.0<c.bounds.x[0]);
            let hi=summary.partition_point(|p|p.0<=c.bounds.x[1]);
            for &(f,selected,_,_) in &summary[lo..hi] {
                let color=if selected {SELECTED}else{ui.visuals().text_color()};
                p.vline(c.x(f),c.body.bottom()-15. ..=c.body.bottom(),Stroke::new(1.5,color));
            }
            return;
        }
        for r in c.rows(self.model.rows.len()) {
            let row=&self.model.rows[r];
            let lo=row.keys.partition_point(|k|k.time()<c.bounds.x[0]-offset.abs());
            let hi=row.keys.partition_point(|k|k.time()<=c.bounds.x[1]+offset.abs());
            let y=c.row(r)+c.row_height*0.5;
            let from=row.aggregate.partition_point(|k|k.0<c.bounds.x[0]-offset.abs());
            let to=row.aggregate.partition_point(|k|k.0<=c.bounds.x[1]+offset.abs());
            for &(frame,selected,kind,handle) in &row.aggregate[from..to] {
                let at=pos2(c.x(frame+if selected{offset}else{0.}),y);
                let kind=["KEYFRAME","EXTREME","BREAKDOWN","JITTER","MOVING_HOLD","GENERATED"]
                    .get(kind as usize).copied().unwrap_or("KEYFRAME");
                key_shape(&p,at,action_key_color(kind,selected),kind,if self.meta.show_key_interpolation{handle}else{0});
            }
            for key in &row.keys[lo..hi] {
                let selected=key.selected();
                let time=key.time()+if selected&&!row.flags[2]{offset}else{0.};
                let color=action_key_color(&key.kind,selected);
                let handle=if self.meta.show_key_interpolation {
                    key.handles.iter().map(|h|match h.as_str(){
                        "AUTO_CLAMPED"=>1,"AUTO"=>2,"VECTOR"=>3,"ALIGNED"=>4,"FREE"=>5,_=>0,
                    }).max().unwrap_or(0)
                }else{0};
                key_shape(&p,pos2(c.x(time),y),if row.flags[1] {color.gamma_multiply(0.5)}else{color},&key.kind,handle);
            }
        }
    }

    fn draw_nla(&self,ui:&Ui,c:&Canvas,offset:Vec2) {
        let p=c.painter(ui);
        let rows=c.rows(self.model.rows.len());
        let lo=rows.start as f32; let hi=rows.end as f32;
        let bounds=Bounds{x:[c.bounds.x[0]-offset.x.abs(),c.bounds.x[1]+offset.x.abs()],y:[lo-offset.y.abs(),hi+offset.y.abs()]};
        for i in self.model.strip_index.visible(bounds) {
            let (r,k)=self.model.strips[i];
            let row=&self.model.rows[r]; let strip=&row.strips[k];
            let shift=if strip.selected&&!row.flags[2] {offset.x}else{0.};
            let y=c.row(r)-if strip.selected&&!row.flags[2]{offset.y*c.row_height}else{0.};
            let rect=Rect::from_min_max(pos2(c.x(strip.interval[0]+shift),y+2.),pos2(c.x(strip.interval[1]+shift),y+c.row_height-1.));
            let base=strip.color();
            let [r,g,b,_]=base.to_array();
            let [left,right]=strip.draw_interval(k>0,row.strips.get(k+1));
            for (left,right,alpha) in [(left,strip.interval[0],38),(strip.interval[1],right,76)] {
                let x1=c.x((left+shift).max(c.bounds.x[0]));
                let x2=c.x((right+shift).min(c.bounds.x[1]));
                if x1<x2 { p.rect_filled(Rect::from_min_max(pos2(x1,rect.top()),pos2(x2,rect.bottom())),
                    0.,Color32::from_rgba_unmultiplied(r,g,b,alpha)); }
            }
            if !rect.intersects(c.body) {continue;}
            let fill=if row.flags[1]||strip.mute {base.gamma_multiply(0.45)}else{base};
            p.rect_filled(rect,1.,fill);
            p.rect_stroke(rect,1.,Stroke::new(1.,if strip.active{Color32::WHITE}else{Color32::BLACK}),StrokeKind::Inside);
            if rect.width()>18. {
                p.with_clip_rect(rect.intersect(c.body)).text(rect.left_center()+vec2(5.,0.),Align2::LEFT_CENTER,&strip.name,FontId::proportional(11.),Color32::WHITE);
            }
        }
    }

    fn discrete_move(&self,cx:&mut Cx<'_>,select:Option<[i32;2]>,delta:i32) {
        if delta==0{return;}
        cx.client.edit("Move Drawing or Mask Frames",r#"
const window=C.window,area=window.screen.areas[params.area],region=Array.from(area.regions).find(r=>r.type==='WINDOW');
return C.temp_override({window,area,region},()=>{
    if (params.select) {
        const [mouse_x,mouse_y]=params.select;
        const res=Array.from(bpy.ops.action.clickselect('EXEC_DEFAULT',{mouse_x,mouse_y,deselect_all:true}));
        if(!res.includes('FINISHED')&&!res.includes('RUNNING_MODAL')) return;
    }
    area.studio_animation_shift(params.delta);
});
"#,json!({"area":cx.area,"select":select,"delta":delta}));
    }

    fn pointer(&mut self,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas,graph:bool,nla:bool,timeline:bool) {
        let r=&c.response;
        let (mods,cancel,origin)=ui.input(|i|(i.modifiers,i.key_pressed(egui::Key::Escape),i.pointer.press_origin()));
        if cancel {self.drag=None;self.lasso.clear();}
        let pointer=r.interact_pointer_pos();
        let hit=c.body.contains(pointer.unwrap_or(c.body.min));
        if !timeline&&!nla&&!cancel {
            if mods.ctrl&&!mods.alt&&r.drag_started_by(PointerButton::Secondary)&&let Some(start)=origin{
                self.lasso.clear();
                self.lasso.push(start);
            }
            if !self.lasso.is_empty(){
                if let Some(at)=pointer&&self.lasso.last()!=Some(&at){self.lasso.push(at);}
                if r.drag_stopped_by(PointerButton::Secondary){
                    if self.lasso.len()>=3{
                        let path=self.lasso.iter().map(|&p|json!({"loc":self.native_pointer(c,p,graph,false)})).collect::<Vec<_>>();
                        op(cx,if graph{"graph.select_lasso"}else{"action.select_lasso"},
                            json!({"path":path,"mode":if mods.shift{"SUB"}else{"ADD"}}),"WINDOW");
                    }
                    self.lasso.clear();
                }else{
                    let painter=c.painter(ui);
                    for line in self.lasso.windows(2){painter.line_segment([line[0],line[1]],Stroke::new(1.,PLAYHEAD));}
                }
            }else if graph&&!mods.alt{
                if mods.ctrl&&r.clicked_by(PointerButton::Secondary)&&let Some(at)=pointer{
                    op(cx,"graph.click_insert",json!({"frame":c.time(at.x),"value":c.value(at.y),"extend":mods.shift}),"WINDOW");
                }else if mods.shift&&!mods.ctrl&&r.hovered()
                    &&let Some(at)=ui.input(|i|if i.pointer.button_pressed(PointerButton::Secondary){i.pointer.hover_pos()}else{None})
                {
                    op(cx,"graph.cursor_set",json!({"frame":c.time(at.x),"value":c.value(at.y)}),"WINDOW");
                }
            }
        }
        if nla && !mods.ctrl && !mods.alt && r.is_pointer_button_down_on()
            && ui.input(|i|i.pointer.button_pressed(PointerButton::Primary)) && let Some(at)=origin
        {
            let [x,y]=self.native_pointer(c,at,false,true);
            op(cx,"nla.click_select",json!({"mouse_x":x,"mouse_y":y,"extend":mods.shift,
                "wait_to_deselect_others":false,"deselect_all":!mods.shift}),"WINDOW");
        }
        if r.drag_started_by(PointerButton::Primary) && let Some(o)=origin {
            let selection=|selected,point|if selected{Drag::Keys}else{Drag::SelectMove(point)};
            let drag=if graph {
                self.graph_hit(c,o).filter(|(r,_,_)|!r.flags[2]).map_or(Drag::Box,|(_,k,i)|{
                    let point=c.point(k.points[i]);
                    if i==1 {selection(k.selected[1],point)}
                    else {Drag::Handle{side:if i==0{HandleSide::Left}else{HandleSide::Right},
                        select:(!k.selected[i]).then_some(point),start:None}}
                })
            }else if nla {
                if self.nla_hit(c,o).is_some_and(|(r,s)|!r.flags[2]&&!s.path.is_empty()){Drag::Keys}else{Drag::Box}
            }else if timeline {Drag::MarkerlessScrub}
            else {self.action_hit(c,o).filter(|(r,_)|!r.flags[2]).map_or(Drag::Box,|(_,k)|
                selection(k.selected(),pos2(c.x(k.time()),c.row(c.row_at(o.y))+c.row_height*0.5)))};
            let invoked=pointer.unwrap_or(o);
            self.drag=if nla && matches!(drag,Drag::Box) && self.nla_hit(c,invoked).is_some() {
                // The tweak box yields to strip transforms when its CLICK_DRAG location hits a strip.
                None
            }else{Some((drag,if nla{invoked}else{o}))};
        }
        if let Some((Drag::Handle{start:anchor @ None,..},origin))=&mut self.drag {
            *anchor=first_drag_motion(ui,*origin);
        }
        if r.clicked_by(PointerButton::Primary) && hit && let Some(at)=pointer {
            let frame=c.time(at.x);
            if timeline { self.meta.seek(cx,frame,false); }
            else if mods.ctrl&&!mods.alt {
                let id=if graph{"graph.select_leftright"}else if nla{"nla.select_leftright"}else{"action.select_leftright"};
                op(cx,id,json!({"mode":if frame<self.meta.frame.floor(){"LEFT"}else{"RIGHT"},"extend":mods.shift}),"WINDOW");
            } else if !nla {
                let id=if graph{"graph.clickselect"}else{"action.clickselect"};
                let [x,y]=self.native_pointer(c,at,graph,nla);
                op(cx,id,json!({"mouse_x":x,"mouse_y":y,"extend":mods.shift,"wait_to_deselect_others":false,
                    "deselect_all":!mods.shift}),"WINDOW");
            }
        }
        if r.drag_stopped_by(PointerButton::Primary) && let (Some((target,start)),Some(at))=(self.drag.take(),pointer) {
            let delta=[c.time(at.x)-c.time(start.x),c.value(at.y)-c.value(start.y)];
            match target {
                Drag::Keys|Drag::SelectMove(_) => {
                    if matches!(self.meta.mode.as_str(),"GPENCIL"|"MASK") {
                        let pixel=if let Drag::SelectMove(point)=target{Some(self.native_pointer(c,point,false,false))}else{None};
                        self.discrete_move(cx,pixel,delta[0].round() as i32);
                        return;
                    }
                    let (id,kw)=if graph||nla {
                        let y=if graph {delta[1]}else{((start.y-at.y)/c.row_height).round()};
                        ("transform.translate",json!({"value":[delta[0],y,0.]}))
                    }else{("transform.transform",json!({"mode":"TIME_TRANSLATE","value":[delta[0],0.,0.,0.]}))};
                    if let Drag::SelectMove(point)=target {
                        let [x,y]=self.native_pointer(c,point,graph,nla);
                        let select=if graph{"graph.clickselect"}else if nla{"nla.click_select"}else{"action.clickselect"};
                        gesture(cx,"Move Animation Selection","WINDOW",(select,json!({"mouse_x":x,"mouse_y":y,"extend":mods.shift})),(id,kw),json!({}));
                    }else{op(cx,id,kw,"WINDOW");}
                }
                Drag::Handle{side,select,start:Some(anchor)}=>{
                    let delta=[c.time(at.x)-c.time(anchor.x),c.value(at.y)-c.value(anchor.y),0.];
                    let mut members=event(self.native_pointer(c,at,true,false),mods);
                    members["event"]["graph_tweak_handle"]=json!(side.name());
                    let args=json!({"value":delta});
                    if let Some(point)=select {
                        let [x,y]=self.native_pointer(c,point,true,false);
                        gesture(cx,"Move Graph Handle","WINDOW",("graph.clickselect",json!({"mouse_x":x,"mouse_y":y,"extend":mods.shift})),
                            ("transform.translate",args),members);
                    }else{
                        cx.client.op_in("transform.translate",args,crate::client::OpContext{
                            area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members,
                        });
                    }
                }
                Drag::Handle{start:None,..}=>{}
                Drag::MarkerlessScrub => self.meta.seek(cx,c.time(at.x),false),
                Drag::Box => {
                    let a=self.native_pointer(c,start,graph,nla); let b=self.native_pointer(c,at,graph,nla);
                    let id=if graph{"graph.select_box"}else if nla{"nla.select_box"}else{"action.select_box"};
                    op(cx,id,json!({"xmin":a[0].min(b[0]),"xmax":a[0].max(b[0]),"ymin":a[1].min(b[1]),"ymax":a[1].max(b[1]),
                        "wait_for_input":false,"mode":if mods.shift{"ADD"}else if (nla && mods.ctrl)||(!nla && mods.alt){"SUB"}else{"SET"}}),"WINDOW");
                }
            }
        }
    }

    fn time_modal(&mut self,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas,graph:bool,nla:bool)->bool {
        use crate::keymap::ModalResult;
        let Some((mode,drag))=self.time_drag.as_mut() else{return false;};
        let mode=*mode;
        let input=drag.sample(ui,c.body.center());
        let initial=c.time(input.origin.x);
        let current=c.time(input.pointer.x);
        let pivot=self.meta.frame.floor();
        let (mut x,mut y)=(current-initial,
            if graph {c.value(input.pointer.y)-c.value(input.origin.y)}
            else if nla {(input.origin.y-input.pointer.y)/c.row_height*self.meta.channel_height(true)}
            else{0.});
        if mode==TimeMode::Scale {
            let distance=initial-pivot;
            x=if distance.abs()<f32::EPSILON{1.}else{(current-pivot)/distance};
            y=0.;
        }else if input.axis==Some(1)&&(nla||graph) {
            x=0.;
        }else if input.axis==Some(0) {
            y=0.;
        }
        if let Some(number)=input.number{
            if input.axis==Some(1)&&(graph||nla)&&mode!=TimeMode::Scale{y=number;}else{x=number;y=0.;}
        }else if input.snap {
            x=if mode==TimeMode::Scale{(x*10.).round()/10.}else{x.round()};
        }
        match input.result {
            ModalResult::Cancel=>self.time_drag=None,
            ModalResult::Confirm=>{
                self.time_drag=None;
                let mut args=json!({"mode":if nla&&mode==TimeMode::Translate{"TRANSLATION"}else{mode.id()},
                    "value":[x,y,0.,0.]});
                if mode==TimeMode::Extend{args["mirror"]=json!(initial<pivot);}
                if mode==TimeMode::Slide {
                    let [a,b]=[input.origin,pos2(c.x(initial+x),input.pointer.y)].map(|p|self.native_pointer(c,p,false,false));
                    let mut members=event(a,egui::Modifiers::NONE);
                    members["event"]["end_mouse_region_x"]=json!(b[0]);
                    members["event"]["end_mouse_region_y"]=json!(b[1]);
                    cx.client.op_in("transform.transform",args,crate::client::OpContext{
                        area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members});
                }else{op(cx,"transform.transform",args,"WINDOW");}
            }
            ModalResult::Pending=>{
                if matches!(mode,TimeMode::Scale|TimeMode::Extend){
                    c.painter(ui).vline(c.x(pivot),c.body.y_range(),Stroke::new(1.,SELECTED));
                }
                c.painter(ui).text(c.body.left_top()+vec2(8.,8.),Align2::LEFT_TOP,
                    format!("{}: {x:.3}",mode.label()),FontId::monospace(12.),SELECTED);
            }
        }
        true
    }

    fn native_pointer(&self,c:&Canvas,p:Pos2,graph:bool,nla:bool)->[i32;2] {
        let fallback=[(p.x-c.body.left()).round() as i32,(c.body.bottom()-p.y).round() as i32];
        let row=((p.y-c.row(0))/c.row_height).max(0.);
        let y=if graph {c.value(p.y)}else {self.meta.animation_row_value(row,nla)};
        self.meta.native_pixel(c.time(p.x),y,fallback)
    }

    fn nla_hit(&self,c:&Canvas,p:Pos2)->Option<(&Row,&Strip)> {
        let row=self.model.rows.get(c.row_at(p.y))?;
        let time=c.time(p.x);
        row.strips.iter().rev().find(|s|time>=s.interval[0]&&time<s.interval[1]).map(|s|(row,s))
    }
}

impl Editor for Animation {
    fn space(&self)->Space {self.space}
    fn begin_editor_transform(&mut self,id:&str,args:&Value,region:&'static str,origin:Option<Pos2>,release:Option<PointerButton>)->bool {
        use crate::timeline::BoxGesture;
        if region!="WINDOW"{return false;}
        if id=="anim.previewrange_set" || matches!(id,"action.select_box"|"graph.select_box"|"nla.select_box") {
            self.drag=None;
            self.lasso.clear();
            self.box_gesture=Some(match id {
                "action.select_box"=>BoxGesture::selection("action.select_box",args),
                "graph.select_box"=>BoxGesture::selection("graph.select_box",args),
                "nla.select_box"=>BoxGesture::selection("nla.select_box",args),
                _=>BoxGesture::preview_range(),
            });
            return true;
        }
        if self.meta.mode=="TIMELINE"{return false;}
        let Some(mode)=TimeMode::parse(id,args)else{return false;};
        let supported=match self.space {
            Space::DopeSheet=>true,
            Space::Graph=>mode==TimeMode::Extend,
            Space::Nla=>mode!=TimeMode::Slide,
            _=>false,
        };
        if !supported{return false;}
        self.drag=None;
        self.lasso.clear();
        self.time_drag=Some((mode,ModalDrag::new(origin,release)));
        true
    }
    fn transform_active(&self)->bool {self.time_drag.is_some()||self.box_gesture.is_some()}
    fn focus_filter(&mut self)->bool {
        self.focus_search = self.meta.channels;
        self.focus_search
    }
    fn body(&mut self,ui:&mut Ui,cx:&mut Cx<'_>) {
        self.refresh(cx);
        if let Some(e)=&self.error {ui.colored_label(ui.visuals().error_fg_color,e);}
        let graph=self.space==Space::Graph;let nla=self.space==Space::Nla;let timeline=self.meta.mode=="TIMELINE";
        if !timeline && self.meta.footer {
            playback_footer(ui, cx, self.meta.footer_top);
        }
        let rect=allocate(ui);
        let side_width=if !timeline&&self.meta.sidebar {280_f32.min(rect.width())}else{0.};
        let timeline_rect=Rect::from_min_max(rect.min,pos2(rect.right()-side_width,rect.bottom()));
        if side_width>0. {
            let bounds=Rect::from_min_max(pos2(timeline_rect.right(),rect.top()),rect.max);
            cx.register_region("UI",bounds);
            ui.scope_builder(egui::UiBuilder::new().max_rect(bounds),|ui|{
                ui.set_clip_rect(ui.clip_rect().intersect(bounds));
                if graph && self.sidebar_tab.is_empty() { self.sidebar_tab="View".to_owned(); }
                crate::layout_data::sidebar(ui,cx,crate::layout_data::Request::region("UI"),&mut self.sidebar_tab);
            });
        }
        let width=if self.meta.channels {if graph {GRAPH_CHANNELS} else {CHANNELS}} else {0.};
        let kind=if nla {CanvasKind::Nla} else if !graph {CanvasKind::Animation}
            else if self.meta.mode=="DRIVERS" {CanvasKind::Drivers} else {CanvasKind::Graph};
        let c=self.view.canvas(ui,timeline_rect,&self.meta,width,self.model.rows.len(),self.meta.channel_height(nla),kind);
        cx.register_region("WINDOW",c.window_rect());
        if width>0. {
            cx.register_region("CHANNELS",Rect::from_min_max(c.rect.min,pos2(c.label.right(),c.rect.bottom())));
            let search = Rect::from_min_max(c.rect.min,c.label.right_top());
            let has_context=!matches!(self.meta.mode.as_str(),"ACTION"|"SHAPEKEY") || !self.model.rows.is_empty();
            if has_context && search.width()>48. && search.height()>6. {self.channel_search(ui,cx,search);}
        }
        if ui.input(|i|i.modifiers.is_none()&&i.pointer.button_pressed(PointerButton::Extra1))
            &&let Some(at)=ui.input(|i|i.pointer.hover_pos())
        {
            if width>0.&&c.label.contains(at){op(cx,"anim.channels_view_selected",json!({}),"CHANNELS");}
            else if c.body.contains(at){
                op(cx,if graph{"graph.view_selected"}else if nla{"nla.view_selected"}else{"action.view_selected"},json!({}),"WINDOW");
            }
        }
        if width>0. {self.channel_gestures(ui,cx,&c,nla);}
        if !timeline || width>0. {
            for i in c.rows(self.model.rows.len()) {
                if !graph || width>0. {self.channel(ui,cx,&c,i,&self.model.rows[i]);}
            }
        }
        let brush=c.response.interact_pointer_pos();
        let at=self.drag.zip(brush);
        let (offset,side)=at.and_then(|((drag,start),end)|match drag{
            Drag::Keys=>Some((start,end,None)),
            Drag::Handle{side,select:None,start:Some(anchor)}=>Some((anchor,end,Some(side))),
            _=>None,
        }).map_or(([0.;2],None),|(start,end,side)|
            ([c.time(end.x)-c.time(start.x),c.value(end.y)-c.value(start.y)],side));
        if graph {self.draw_graph(ui,&c,offset,side);}
        else if nla {
            let rows=at.filter(|((drag,_),_)|matches!(drag,Drag::Keys)).map_or(0.,|((_,a),b)|((a.y-b.y)/c.row_height).round());
            self.draw_nla(ui,&c,vec2(offset[0],rows));
        }
        else {self.draw_keys(ui,&c,offset[0],timeline&&width==0.);}
        if let Some(((Drag::SelectMove(key),a),b))=at {
            let moved=key+vec2(b.x-a.x,if graph||nla{b.y-a.y}else{0.});
            key_shape(&c.painter(ui),moved,SELECTED,"KEYFRAME",0);
        }
        if let Some(((Drag::Handle{select:Some(handle),start:Some(anchor),..},_),end))=at {
            c.painter(ui).circle_stroke(handle+(end-anchor),2.5,Stroke::new(1.5,SELECTED));
        }
        if let Some(((Drag::Box,a),b))=at {
            c.painter(ui).rect_stroke(Rect::from_two_pos(a,b),0.,Stroke::new(1.,PLAYHEAD),StrokeKind::Inside);
        }
        if let Some(((Drag::MarkerlessScrub,_),b))=at {
            c.painter(ui).vline(c.x(c.time(b.x).round()),c.body.y_range(),Stroke::new(1.,PLAYHEAD));
        }
        if c.response.hovered() && let Some(at)=ui.input(|i|i.pointer.hover_pos()) {
            let tooltip=if graph {self.graph_hit(&c,at).map(|(_,k,_)|k.info())}
                else if nla {self.nla_hit(&c,at).map(|(_,s)|format!("{} · {}\n{:.2} – {:.2}",s.name,s.kind,s.interval[0],s.interval[1]))}
                else {self.action_hit(&c,at).map(|(_,k,)|k.info())};
            if let Some(info)=tooltip {c.response.clone().on_hover_text(info);}
        }
        let mut gesture=self.box_gesture.take();
        let boxed=crate::timeline::BoxGesture::draw(&mut gesture,ui,cx,&c,|p|self.native_pointer(&c,p,graph,nla));
        self.box_gesture=gesture;
        if boxed||self.time_modal(ui,cx,&c,graph,nla){c.playhead(ui,&self.meta,self.meta.frame);return;}
        self.pointer(ui,cx,&c,graph,nla,timeline);
        self.view.transport_canvas(ui,cx,&c,&self.meta,false);
        if ui.input(|i|i.modifiers.is_none()){
            c.response.clone().context_menu(|ui| entries(ui,cx,match self.space {Space::Graph=>"GRAPH_MT_context_menu",Space::Nla=>"NLA_MT_context_menu",_=>"DOPESHEET_MT_context_menu"},"WINDOW"));
        }
    }
}

fn hull(points:&[[f32;2]])->Bounds {
    points.iter().fold(Bounds{x:[f32::INFINITY,f32::NEG_INFINITY],y:[f32::INFINITY,f32::NEG_INFINITY]},|b,&[x,y]|
        Bounds{x:[b.x[0].min(x),b.x[1].max(x)],y:[b.y[0].min(y),b.y[1].max(y)]})
}

fn segment_bounds(a:&Key,b:&Key)->Bounds {
    let x=[a.time(),b.time()];
    let a0=a.points[1][1];let b0=b.points[1][1];
    let y=match a.interpolation {
        Interpolation::Bezier=>hull(&[a.points[1],a.points[2],b.points[0],b.points[1]]).y,
        Interpolation::Back|Interpolation::Elastic=>{
            let d=(b0-a0).abs()*(1.+a.back.abs())+a.amplitude.abs();[a0.min(b0)-d,a0.max(b0)+d]
        }
        _=>[a0.min(b0),a0.max(b0)],
    };
    Bounds{x,y}
}

fn action_key_color(kind:&str,selected:bool)->Color32 {
    let (idle,active)=match kind {
        "EXTREME"=>(0xe8b3cc,0xf28080),
        "BREAKDOWN"=>(0xb3dbe8,0x54bfed),
        "JITTER"=>(0x94e575,0x61c042),
        "MOVING_HOLD"=>(0x808080,0xffaf23),
        "GENERATED"=>(0x585858,0xa28962),
        _=>(0xbfbfbf,0xffbe33),
    };
    let rgb=if selected {active} else {idle};
    Color32::from_rgb((rgb>>16) as u8,(rgb>>8) as u8,rgb as u8)
}

fn key_shape(p:&egui::Painter,at:Pos2,color:Color32,kind:&str,handle:u8) {
    let stroke=Stroke::new(1.,Color32::BLACK);
    let r=4.5*match kind {"BREAKDOWN"=>0.85,"MOVING_HOLD"=>0.925,"EXTREME"=>1.2,"JITTER"=>0.8,"GENERATED"=>0.75,_=>1.};
    match handle {
        1|2=> {
            p.circle(at,r,color,stroke);
            if handle==2 {p.circle_filled(at,1.,stroke.color);}
        }
        3=>{p.rect(Rect::from_center_size(at,Vec2::splat(r*1.5)),0.,color,stroke,StrokeKind::Inside);}
        4=>{
            let x=r*0.72;
            p.add(egui::Shape::convex_polygon(vec![at+vec2(-x,-r+x),at+vec2(0.,-r),at+vec2(x,-r+x),
                at+vec2(x,r-x),at+vec2(0.,r),at+vec2(-x,r-x)],color,stroke));
        }
        _=>{p.add(egui::Shape::convex_polygon(vec![at+vec2(-r,0.),at+vec2(0.,-r),at+vec2(r,0.),at+vec2(0.,r)],color,stroke));}
    }
}

fn graph_handle_color(kind:&str,selected:bool) -> Color32 {
    let pair=match kind {
        "AUTO"=>[[116,13,0],[255,25,0]],
        "VECTOR"=>[[35,35,116],[68,68,255]],
        "ALIGNED"=>[[21,112,0],[114,255,87]],
        "AUTO_CLAMPED"=>[[128,48,96],[240,144,160]],
        _=>[[116,89,0],[255,195,0]],
    };
    let [r,g,b]=pair[usize::from(selected)];
    Color32::from_rgb(r,g,b)
}

fn draw_evaluated(p:&egui::Painter,c:&Canvas,[a,b]:[f32;2],value:&dyn Fn(f32)->f32,stroke:Stroke) {
    let lo=a.max(c.bounds.x[0]);
    let hi=b.min(c.bounds.x[1]);
    if lo>=hi{return;}
    let count=((c.x(hi)-c.x(lo)).abs()*0.5).ceil().max(1.) as usize;
    let mut points=Vec::with_capacity(count+3);
    let mut add=|x,y:f32|{
        if y.is_finite(){points.push(c.point([x,y]));}
        else if points.len()>1{p.add(egui::Shape::line(std::mem::take(&mut points),stroke));}
        else{points.clear();}
    };
    add(lo,value(lo));
    if lo==a {add(lo,value(lo.next_up()));}
    for i in 1..count {let x=lo+(hi-lo)*i as f32/count as f32;add(x,value(x));}
    if hi==b {add(hi,value(hi.next_down()));}
    add(hi,value(hi));
    if points.len()>1{p.add(egui::Shape::line(points,stroke));}
}

fn modified_bounds(row:&Row,extrapolate:bool)->Bounds {
    let inf=f32::INFINITY;
    let x=if extrapolate{[-inf,inf]}else{
        row.keys.first().zip(row.keys.last()).map_or([-inf,inf],|(a,b)|[a.time(),b.time()])
    };
    Bounds {x,y:[-inf,inf]}
}

