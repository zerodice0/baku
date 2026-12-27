use super::*;
use crate::native_script_ops::fs::Jail;
use std::{cell::Cell, collections::{HashMap, VecDeque}, path::{Path, PathBuf}};

const BODY: i64 = 1;
const LEFT: i64 = 2;
const RIGHT: i64 = 4;
const BITS: i64 = BODY | LEFT | RIGHT;

fn clear(flags: &mut [i64]) { for f in flags { *f &= !BITS; } }
fn commit(e: &mut NativeEngine, rows: &[Strip], flags: &[i64]) -> Rna<bool> {
    let updates = rows.iter().zip(flags).filter_map(|(row, &flag)| (row.flag != flag).then_some((row.h, flag))).collect::<Vec<_>>();
    e.vse_strip_flag_updates(&updates)?;
    Ok(!updates.is_empty())
}

struct Neighbors {
    start: HashMap<(i64, i32), Vec<usize>>,
    end: HashMap<(i64, i32), Vec<usize>>,
}
impl Neighbors {
    fn new(rows: &[Strip]) -> Self {
        let mut start: HashMap<_, Vec<_>> = HashMap::new();
        let mut end: HashMap<_, Vec<_>> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            start.entry((r.ch, r.range[0])).or_default().push(i);
            end.entry((r.ch, r.range[1])).or_default().push(i);
        }
        Self { start, end }
    }
    fn at(&self, r: &Strip) -> [Option<&Vec<usize>>;2] {
        [self.end.get(&(r.ch, r.range[0])), self.start.get(&(r.ch, r.range[1]))]
    }
}

pub(super) fn adjacent<const MODE: u8>(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let rows = strips(e,t)?;
    let mut flags: Vec<_> = rows.iter().map(|r| r.flag).collect();
    if MODE == 3 {
        let Some(point) = event_point(t, false) else { return Ok(if t.invoked() { FINISHED } else { "PASS_THROUGH" }); };
        let view = View::get(e,t)?;
        let [Some((i, _)), _] = timeline_pick(e, t, &rows, view, point)? else { return Ok(FINISHED); };
        if !operator_bool(p,"extend",false)? { clear(&mut flags); }
        flags[i] |= BODY;
    }
    let links = Neighbors::new(&rows);
    if MODE <= 1 {
        let mut next = flags.clone();
        let add = MODE == 0;
        for (i,r) in rows.iter().enumerate().filter(|(i,_)| (flags[*i] & BODY != 0) == add) {
            for nearby in links.at(r).into_iter().flatten() {
                if let Some(&j) = nearby.iter().find(|&&j| j != i && (flags[j] & BODY != 0) != add) {
                    if add { next[j] |= BODY; } else { next[j] &= !BODY; }
                }
            }
        }
        return Ok(if commit(e,&rows,&next)? { FINISHED } else { CANCELLED });
    }
    let mut queue: VecDeque<_> = flags.iter().enumerate().filter_map(|(i,f)| (f & BODY != 0).then_some(i)).collect();
    while let Some(i) = queue.pop_front() {
        for nearby in links.at(&rows[i]).into_iter().flatten() {
            for &j in nearby {
                if flags[j] & BODY == 0 { flags[j] |= BODY; queue.push_back(j); }
            }
        }
    }
    commit(e,&rows,&flags)?;
    Ok(FINISHED)
}

pub(super) fn side(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let side = choice(p,"side","BOTH", &["LEFT","RIGHT","BOTH","MOUSE","NO_CHANGE"])?;
    let rows = strips(e,t)?;
    let mut limits: HashMap<i64,i32> = HashMap::new();
    for r in rows.iter().filter(|r| r.flag & BODY != 0 && r.ch < 128) {
        limits.entry(r.ch).and_modify(|at| *at = if side == "LEFT" { (*at).max(r.range[0]) } else { (*at).min(r.range[0]) }).or_insert(r.range[0]);
    }
    if limits.is_empty() { return Ok(CANCELLED); }
    let flags = rows.iter().map(|r| {
        if limits.get(&r.ch).is_some_and(|at| match side {
            "LEFT" => r.range[0] < *at,
            "RIGHT" => r.range[0] > *at,
            "BOTH" => true,
            _ => false,
        }) {
            r.flag & !(LEFT | RIGHT) | BODY
        } else { r.flag }
    }).collect::<Vec<_>>();
    commit(e,&rows,&flags)?;
    Ok(FINISHED)
}

fn copy_selected_handles(e:&NativeEngine,rows:&[Strip],flags:&mut [i64],source:usize) -> Rna<()> {
    let bits=flags[source]&BITS;
    let links=Neighbors::new(rows);
    let clear_side=|i|links.at(&rows[i]).into_iter().zip([LEFT,RIGHT]).all(|(adjacent,side)|
        bits&side==0 || adjacent.is_none_or(|adjacent|adjacent.iter().all(|&j|j!=i)));
    if !clear_side(source) {return Ok(());}
    for (i,(row,flag)) in rows.iter().zip(flags).enumerate() {
        if i==source || row.flag&BODY==0 || !clear_side(i) {continue;}
        let has_input=match row.ty {
            16=>e.value(row.h)?.ptr("input1")!=0, // Compositor.
            8..=15 | 25..=27 | 29 | 40 | 42=>true,
            _=>false,
        };
        if !has_input {*flag=(*flag&!BITS)|bits;}
    }
    Ok(())
}

fn propagate(e: &NativeEngine, rows: &[Strip], flags: &mut [i64], indices: &HashMap<u64,usize>, i: usize) -> Rna<()> {
    let a = &rows[i];
    let mask = flags[i] & BITS;
    for c in e.value(a.h)?.list("connections") {
        let Some(&j) = indices.get(&c.ptr("strip_ref")) else { continue; };
        let b = &rows[j];
        let bits = (mask & BODY) | (mask & LEFT) * i64::from(a.range[0] == b.range[0]) | (mask & RIGHT) * i64::from(a.range[1] == b.range[1]);
        flags[j] = flags[j] & !BITS | bits;
    }
    Ok(())
}

pub(in crate::native_script_ops::ops) struct PreviewShape {
    corners: [[f64; 2]; 4],
    pub origin: [f64; 2],
    pub size: [f64; 2],
}

fn preview_rows(e: &NativeEngine, t: &Targets, rows: &[Strip]) -> Rna<Vec<usize>> {
    let frame = e.value(scene(e, t)?)?.int("r.cfra") as i32;
    let limit = t.area_space(e).and_then(|(_, h)| e.value(h).ok())
        .map_or(0, |space| space.int("chanshown"));
    let mut muted = [false; 129];
    for channel in e.value(parent(e, t)?)?.list("channels") {
        if let Some(slot) = muted.get_mut(channel.int("index") as usize) {
            *slot = channel.int("flag") & 2 != 0;
        }
    }
    let mut stack = Vec::new();
    let mut replace = [usize::MAX; 129];
    let mut channels = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if row.ty == 4 || row.flag & 32 != 0 || !row.range.contains(&frame)
            || limit > 0 && row.ch > limit || muted.get(row.ch as usize).copied().unwrap_or(false)
        {
            continue;
        }
        let value = e.value(row.h)?;
        let inputs = [value.ptr("input1"), value.ptr("input2")];
        if value.int("blend_mode") == 0 && let Some(slot) = replace.get_mut(row.ch as usize) {
            *slot = (*slot).min(i);
        }
        channels.insert(row.h.old(), row.ch);
        stack.push((i, inputs));
    }
    for i in (0..128).rev() { replace[i] = replace[i].min(replace[i + 1]); }
    let mut effects = HashMap::<u64, (usize, bool)>::new();
    for &(i, inputs) in &stack {
        for input in inputs {
            if let Some(&channel) = channels.get(&input) {
                let entry = effects.entry(input).or_insert((usize::MAX, false));
                if channel >= rows[i].ch { entry.0 = entry.0.min(i); }
                else { entry.1 = true; }
            }
        }
    }
    Ok(stack.into_iter().filter_map(|(i, inputs)| {
        let row = &rows[i];
        let cover = replace.get((row.ch + 1) as usize).copied().unwrap_or(usize::MAX);
        let (under, consumed) = effects.get(&row.h.old()).copied().unwrap_or((usize::MAX, false));
        (under < cover || cover == usize::MAX && (!consumed || inputs != [0; 2])).then_some(i)
    }).collect())
}

fn preview_quad(e: &NativeEngine, t: &Targets, strip: &Strip, jail: Option<&Jail>) -> Rna<PreviewShape> {
    let sc = e.value(scene(e, t)?)?;
    let v = e.value(strip.h)?;
    let canvas=[sc.int("r.xsch").max(1) as usize,sc.int("r.ysch").max(1) as usize];
    let size=timeline::dimensions(e,t,strip.h)?;
    let [w,h]=std::array::from_fn(|i|if size[i]>0.{size[i]}else{canvas[i] as f64});
    let data=v.follow("data");
    let crop=data.and_then(|d|d.follow("crop")).filter(|_|strip.ty!=41);
    let [l,r,b,top]=["left","right","bottom","top"].map(|key|crop.map_or(0.,|c|c.int(key) as f64));
    let mut rect=[-w*0.5+l,w*0.5-r,-h*0.5+b,h*0.5-top];
    let mut size=[w,h];
    if strip.ty == 41 && let Some(style) = v.follow("effectdata") {
        let blend = e.file_path();
        let resolve = |path: &Path| -> anyhow::Result<PathBuf> {
            let jail = jail.ok_or_else(|| anyhow::anyhow!("external fonts require a file jail for preview geometry"))?;
            jail.resolve("read", &path.to_string_lossy(), false).map_err(anyhow::Error::msg)
        };
        size = crate::handlers::render::vse::text::preview_size(style, canvas, Path::new(&blend), &resolve)
            .map_err(files::err)?;
        let [w, h] = size;
        let x = -w * 0.5 * style.int("anchor_x").clamp(0, 2) as f64;
        let y = h * 0.5 * (style.int("anchor_y").clamp(0, 2) - 2) as f64;
        rect = [x, x + w, y, y + h];
    }
    let tr=data.and_then(|d|d.follow("transform"));
    let [x,y,sx,sy,angle]=tr.map_or([0.,0.,1.,1.,0.],|v|["xofs","yofs","scale_x","scale_y","rotation"].map(|k|f64::from(v.float(k))));
    let [ox,oy]=tr.map_or([0.5;2],|v|v.floats::<2>("origin")).map(f64::from);
    let [cx,cy]=[(ox-0.5)*size[0],(oy-0.5)*size[1]];
    let (sin,cos)=angle.sin_cos();
    let fn_x=if v.int("flag")&(1<<11)!=0{-1.}else{1.}*f64::from(sc.float("r.xasp")/sc.float("r.yasp").max(f32::EPSILON));
    let fn_y=if v.int("flag")&(1<<12)!=0{-1.}else{1.};
    let [l,r,b,top]=rect;
    let corners=[[r,top],[r,b],[l,b],[l,top]].map(|[a,b]|{
        let [a,b]=[(a-cx)*sx,(b-cy)*sy];
        [(cos*a-sin*b+cx+x)*fn_x,(sin*a+cos*b+cy+y)*fn_y]
    });
    Ok(PreviewShape { corners, origin: [(cx + x) * fn_x, (cy + y) * fn_y], size })
}

fn quad_rect(corners:&[[f64;2];4])->[f64;4]{
    corners.iter().fold([f64::INFINITY,f64::NEG_INFINITY,f64::INFINITY,f64::NEG_INFINITY],|r,&[x,y]|[r[0].min(x),r[1].max(x),r[2].min(y),r[3].max(y)])
}

fn in_quad(corners:&[[f64;2];4],[x,y]:[f64;2])->bool{
    let mut sign=0.;
    for ([a,b],[c,d]) in corners.iter().copied().zip(corners.iter().copied().cycle().skip(1)){
        let cross=(c-a)*(y-b)-(d-b)*(x-a);
        if cross==0.{continue;}
        if sign*cross<0.{return false;}
        sign=cross;
    }
    sign!=0.
}

pub(super) fn preview_rect(e: &NativeEngine, t: &Targets, strip: &Strip, jail: &Jail) -> Rna<[f64; 4]> {
    Ok(quad_rect(&preview_quad(e, t, strip, Some(jail))?.corners))
}

pub(in crate::native_script_ops::ops) fn selected_preview_origins(
    e: &NativeEngine,
    t: &Targets,
    jail: Option<&Jail>,
) -> Rna<Vec<(Handle, [f64; 2])>> {
    Ok(selected_preview_shapes(e, t, jail)?.into_iter().map(|(strip, shape)| (strip, shape.origin)).collect())
}

pub(in crate::native_script_ops::ops) fn selected_preview_shapes(
    e: &NativeEngine,
    t: &Targets,
    jail: Option<&Jail>,
) -> Rna<Vec<(Handle, PreviewShape)>> {
    let rows = strips(e, t)?;
    preview_rows(e, t, &rows)?.into_iter().filter(|&i| rows[i].selected())
        .map(|i| Ok((rows[i].h, preview_quad(e, t, &rows[i], jail)?)))
        .collect()
}

/// What the preview draws over the image: quads and origins of the selected strips visible at
/// the current frame, the edited text's caret, and the overlay frame settings. Coordinates are
/// canvas pixels from the canvas center, y up.
pub(super) fn preview_overlay(e: &NativeEngine, t: &Targets, jail: &Jail) -> Rna<Value> {
    let rows = strips(e, t)?;
    let active = active(e, t)?;
    let mut quads = Vec::new();
    let mut text = Value::Null;
    for i in preview_rows(e, t, &rows)? {
        let row = &rows[i];
        if !row.selected() && Some(row.h) != active {
            continue;
        }
        let shape = preview_quad(e, t, row, Some(jail))?;
        if row.selected() {
            quads.push(json!([shape.corners, Some(row.h) == active, shape.origin]));
        }
        if Some(row.h) == active && row.ty == 41 && row.flag & 64 != 0 {
            text = text_caret(e, t, row.h, &shape, jail)?;
        }
    }
    let sc = e.value(scene(e, t)?)?;
    let ed = e.value(editor(e, t)?)?;
    let flag = ed.int("overlay_frame_flag");
    let offset = if flag & 2 != 0 { ed.int("overlay_frame_abs") - sc.int("r.cfra") } else { ed.int("overlay_frame_ofs") };
    let rect = ["xmin", "xmax", "ymin", "ymax"].map(|side| ed.float(&format!("overlay_frame_rect.{side}")));
    Ok(json!({"quads": quads, "text": text, "frame": {"show": flag & 1 != 0, "offset": offset, "rect": rect}}))
}

fn text_caret(e: &NativeEngine, t: &Targets, h: Handle, shape: &PreviewShape, jail: &Jail) -> Rna<Value> {
    let sc = e.value(scene(e, t)?)?;
    let canvas = [sc.int("r.xsch").max(1) as usize, sc.int("r.ysch").max(1) as usize];
    let Some(style) = e.value(h)?.follow("effectdata") else { return Ok(Value::Null); };
    let len = style.string("text_ptr").chars().count();
    let cursor = (style.int("cursor_offset").max(0) as usize).min(len);
    let selection = [style.int("selection_start_offset"), style.int("selection_end_offset")];
    let selection = if selection[0] < 0 { [cursor; 2] } else { selection.map(|at| (at.max(0) as usize).min(len)) };
    let blend = e.file_path();
    let resolve = |path: &Path| -> anyhow::Result<PathBuf> {
        jail.resolve("read", &path.to_string_lossy(), false).map_err(anyhow::Error::msg)
    };
    let (caret, spans) = crate::handlers::render::vse::text::caret(style, canvas, cursor, selection, Path::new(&blend), &resolve)
        .map_err(files::err)?;
    // Corners are (right, top), (right, bottom), (left, bottom), (left, top).
    let [_, br, bl, tl] = shape.corners;
    let at = |[s, t]: [f64; 2]| std::array::from_fn::<f64, 2, _>(|i| bl[i] + s * (br[i] - bl[i]) + t * (tl[i] - bl[i]));
    let spans: Vec<_> = spans.into_iter()
        .map(|[x0, y0, x1, y1]| [[x0, y0], [x0, y1], [x1, y1], [x1, y0]].map(at)).collect();
    Ok(json!({"caret": caret.map(at), "selection": spans}))
}

type Hits = [Option<(usize, i64)>; 2];

fn preview_pick(
    e: &NativeEngine, t: &Targets, rows: &[Strip], view: View, mouse: [f64; 2],
    center: bool, extend: bool, jail: Option<&Jail>,
) -> Rna<Hits> {
    thread_local! {
        static LAST_MOUSE: Cell<([f64; 2], u64)> = const { Cell::new(([-1.; 2], 0)) };
    }
    let region = region(e, t, None)?.old();
    let (last, last_region) = LAST_MOUSE.replace((mouse, region));
    let cycle = extend || last_region == region && ((last[0] - mouse[0]).abs() + (last[1] - mouse[1]).abs() <= 2.);
    let active = active(e, t)?;
    let point = view.to_view(mouse);
    let mut hits = Vec::new();
    for i in preview_rows(e, t, rows)? {
        let row = &rows[i];
        let shape = preview_quad(e, t, row, jail)?;
        let selected = row.selected() && Some(row.h) == active;
        let score = if center {
            let dist = ((point[0] - shape.origin[0]) / view.per_pixel[0])
                .hypot((point[1] - shape.origin[1]) / view.per_pixel[1]);
            if dist > 75. { continue; }
            dist + if cycle && selected { 3. } else { 0. }
        } else {
            if !in_quad(&shape.corners, point) { continue; }
            0.
        };
        hits.push((i, score, selected));
    }
    hits.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| rows[b.0].ch.cmp(&rows[a.0].ch)));
    let hit = if center { hits.first() }
        else if let Some(i) = hits.iter().position(|v| v.2) {
            if cycle { hits.get(i + 1).or_else(|| hits.first()) } else { hits.get(i) }
        } else { hits.first() };
    Ok([hit.map(|&(i, _, _)| (i, 0)), None])
}

fn timeline_pick(e: &NativeEngine, t: &Targets, rows: &[Strip], view: View, point: [f64; 2]) -> Rna<Hits> {
    let [x, y] = view.to_view(point);
    let region = e.value(region(e, t, None)?)?;
    if y > f64::from(region.float("v2d.cur.ymax")) - 23. * view.per_pixel[1] {
        return Ok([None; 2]);
    }
    let mut closest = [None, None];
    let mut count = 0;
    for (i, row) in rows.iter().enumerate() {
        let [left, right, bottom, top] = row.rect();
        if !(bottom..=top).contains(&y) { continue; }
        let width = (view.per_pixel[0] * 15.).min((right - left) * 0.25);
        let padding = width / 3.;
        if x < left - padding || x > right + padding { continue; }
        let value = e.value(row.h)?;
        let side = if row.locked || value.ptr("input1") != 0 || value.ptr("input2") != 0 { 0 }
            else if x <= left + width + padding { LEFT }
            else if x >= right - width - padding { RIGHT }
            else { 0 };
        let distance = (left + width - x).max(x - (right - width)).max(0.);
        let candidate = Some((i, side, distance));
        count += 1;
        if closest[0].is_none_or(|(_, _, d)| distance < d) {
            closest[1] = std::mem::replace(&mut closest[0], candidate);
        } else if closest[1].is_none_or(|(_, _, d)| distance < d) {
            closest[1] = candidate;
        }
    }
    let [a, b] = closest.map(|hit| hit.map(|(i, side, _)| (i, side)));
    let adjacent = count == 2 && a.zip(b).is_some_and(|((i, p), (j, q))| match (p, q) {
        (LEFT, RIGHT) => rows[i].range[0] == rows[j].range[1],
        (RIGHT, LEFT) => rows[i].range[1] == rows[j].range[0],
        _ => false,
    });
    Ok([a, b.filter(|_| adjacent)])
}

fn retiming_overlay(e:&NativeEngine,t:&Targets,view:View)->bool {
    !view.preview&&t.area_space(e).and_then(|(_,h)|e.value(h).ok())
        .is_some_and(|s|s.int("flag")&(1<<13)!=0&&s.int("timeline_overlay.flag")&(1<<4)!=0)
}

fn retiming_center(view:View,row:&Strip)->f64 {row.ch as f64+0.05+9.*view.per_pixel[1]}

fn retiming_pick(e:&NativeEngine,t:&Targets,rows:&[Strip],view:View,mouse:[f64;2])->Rna<Option<(Handle,i32,bool)>>{
    let [x,y]=mouse.map(|v| v as i32);
    let project = |axis: usize, value: f64| ((value - view.base[axis]) / view.per_pixel[axis]) as i32;
    let (pixel_size, scale) = e.document().ids("USER").next().map_or((1., 1.), |prefs| {
        let pixels = prefs.float("pixelsize");
        let scale = prefs.float("scale_factor");
        (if pixels > 0. { pixels } else { 1. }, if scale > 0. { scale } else { 1. })
    });
    let threshold = (16. * scale) as u32;
    let rate=fps(e.value(scene(e,t)?)?);
    let mut owner=None;
    let error=|frame| x.abs_diff(project(0, f64::from(frame)));
    for r in rows.iter().filter(|r|r.flag&(1<<19)!=0) {
        let bottom = f64::from(project(1, r.ch as f64 + 0.05)) + 4.;
        let top = bottom + f64::from(10. * pixel_size);
        if y < bottom as i32 || y > top as i32
            || x < project(0, f64::from(r.range[0])) || x > project(0, f64::from(r.range[1])) {
            continue;
        }
        owner=Some(r);
        if let Some((frame,selected))=e.vse_retiming_frames(r.h)?.into_iter().filter(|&(f,_)|
            error(f) < threshold * if r.range[0] == f || r.range[1] == f { 2 } else { 1 }
        ).min_by_key(|&(f,_)|error(f)) {
            return Ok(Some((r.h,frame,selected)));
        }
    }
    let Some(r) = owner else { return Ok(None); };
    let s=e.value(r.h)?;
    let start=s.float("start") as i32;
    let end=start.saturating_add(content_length(s,rate));
    let [left,right] = [r.range[0].max(start),r.range[1].min(end)];
    let frame = if error(left) < error(right) { left } else { right };
    Ok((error(frame) < threshold * 2).then_some((r.h,frame,false)))
}

fn select_retiming(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,rows:&[Strip],h:Handle,frame:i32,selected:bool)->Rna<&'static str>{
    let owner=parent(e,t)?;
    let has_selection=rows.iter().filter(|r|r.flag&(1<<19)!=0).any(|r|e.vse_selected_retime_frames(r.h).is_ok_and(|v|!v.is_empty()));
    if !has_selection {
        let updates=rows.iter().filter(|r|r.flag&BITS!=0).map(|r|(r.h,r.flag&!BITS)).collect::<Vec<_>>();
        e.vse_strip_flag_updates(&updates)?;
    }
    let current=e.vse_retiming_frames(h)?;
    let row=rows.iter().find(|r|r.h==h).ok_or_else(||ShimError::missing("retiming strip"))?;
    if current.is_empty()||row.range.iter().any(|&edge|!current.iter().any(|&(f,_)|f==edge)) {
        e.vse_retime(h,"realize",0,0.)?;
    }
    let links=e.value(h)?.list("connections").map(|c|c.ptr("strip_ref")).collect::<Vec<_>>();
    let linked=operator_bool(p,"linked_time",false)?;
    let toggle=operator_bool(p,"toggle",false)?;
    let clear=if linked{!operator_bool(p,"extend",false)?}else{operator_bool(p,"deselect_all",false)?};
    let keys=e.vse_retiming_frames(h)?.into_iter().filter_map(|(f,_)|(f==frame||linked&&f>=frame).then_some(f)).collect::<Vec<_>>();
    let mut updates=Vec::new();
    for f in keys {
        updates.push((h,f,!toggle||!selected||linked||clear));
        if !toggle||linked {
            for other in rows.iter().filter(|s|links.contains(&s.h.old())){
                if e.vse_retiming_frames(other.h)?.iter().any(|&(at,_)|at==f) {updates.push((other.h,f,true));}
            }
        }
    }
    e.vse_retiming_selection(owner,clear,&updates)?;
    Ok(if operator_bool(p,"wait_to_deselect_others",false)?&&!toggle&&!linked{"RUNNING_MODAL"}else{FINISHED})
}

pub(super) fn select(run: &mut Run<'_>, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    select_impl::<false>(run.engine, p, t, Some(&run.jail))
}

pub(super) fn select_handle(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    select_impl::<true>(e, p, t, None)
}

fn select_impl<const HANDLE: bool>(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, jail: Option<&Jail>) -> Rna<&'static str> {
    let view = View::get(e,t)?;
    let ed = editor(e,t)?;
    let rows = strips(e,t)?;
    let mouse = [operator_int(p,"mouse_x",0)? as f64,operator_int(p,"mouse_y",0)? as f64];
    let mouse = if p.contains_key("mouse_x") || p.contains_key("mouse_y") { mouse } else { event_point(t,false).unwrap_or(mouse) };
    if retiming_overlay(e,t,view)&&let Some((h,frame,selected))=retiming_pick(e,t,&rows,view,mouse)? {
        if HANDLE {return Ok("CANCELLED|PASS_THROUGH");}
        return select_retiming(e,p,t,&rows,h,frame,selected);
    }
    let extend = operator_bool(p,"extend",false)?;
    let deselect = operator_bool(p,"deselect",false)?;
    let toggle = operator_bool(p,"toggle",false)?;
    let ignore = operator_bool(p,"ignore_connections",false)?;
    let hits = if view.preview {
        if HANDLE { return Ok("CANCELLED|PASS_THROUGH"); }
        preview_pick(e, t, &rows, view, mouse, operator_bool(p, "center", false)?, extend || toggle, jail)?
    } else {
        timeline_pick(e, t, &rows, view, mouse)?
    };
    let hit = hits[0];
    let already = hit.is_some() && hits.into_iter().flatten()
        .all(|(i, bit)| rows[i].flag & if bit == 0 { BODY } else { bit } != 0);
    if HANDLE && (already || hit.is_none_or(|(_, h)| h == 0)) { return Ok("CANCELLED|PASS_THROUGH"); }
    if !view.preview {e.vse_retiming_selection(parent(e,t)?,true,&[])?;}
    let mut flags: Vec<_> = rows.iter().map(|r| r.flag).collect();
    let linked_time = operator_bool(p,"linked_time",false)?;
    if operator_bool(p,"side_of_frame",false)? && (!linked_time || hit.is_none()) {
        if !extend && !toggle { clear(&mut flags); }
        let frame = e.value(scene(e,t)?)?.int("r.cfra") as i32;
        let click = view.to_view(mouse)[0];
        for (r,f) in rows.iter().zip(&mut flags) {
            if if click < f64::from(frame) { r.range[1] <= frame } else { r.range[0] >= frame } { *f |= BODY; }
        }
        commit(e,&rows,&flags)?;
        return Ok(FINISHED);
    }
    let deselect_all = operator_bool(p,"deselect_all",false)?;
    let Some((i,h))=hit else {
        if deselect_all { clear(&mut flags); }
        return Ok(if commit(e,&rows,&flags)? { FINISHED } else { CANCELLED });
    };
    let active = rows[i].h;
    if !HANDLE && !toggle && !ignore && already && operator_bool(p,"wait_to_deselect_others",false)? { return Ok("RUNNING_MODAL"); }
    if HANDLE || deselect_all || (!extend && !deselect && !toggle) { clear(&mut flags); }
    for (j, side) in hits.into_iter().flatten() {
        let bit = if side == 0 { BODY } else { side };
        if deselect || toggle && rows[j].flag & bit != 0 {
            flags[j] &= !bit;
            if side == 0 || flags[j] & (LEFT|RIGHT) == 0 { flags[j] &= !BITS; }
        } else { flags[j] |= BODY | side; }
    }
    if linked_time {
        let r = &rows[i];
        for (j,b) in rows.iter().enumerate().filter(|(j,_)|*j!=i) {
            let mask = if h == 0 && r.range == b.range { BODY } else if h != 0 {
                let edge = r.range[usize::from(h == RIGHT)];
                (if b.range[0] == edge { LEFT } else { 0 }) | (if b.range[1] == edge { RIGHT } else { 0 })
            } else {0};
            if mask != 0 { if deselect {flags[j]&=!mask;} else {flags[j]|=BODY|mask;} }
        }
    }
    if operator_bool(p,"linked_handle",false)? {
        let links = Neighbors::new(&rows);
        for (side, adjacent) in links.at(&rows[i]).into_iter().enumerate() {
            let mask = if side == 0 { LEFT } else { RIGHT };
            if (h == 0 || h == mask) && let Some(j) = adjacent.and_then(|a|a.first()) {
                flags[i] |= mask; flags[*j] |= BODY | ((LEFT|RIGHT) ^ mask);
            }
        }
    }
    if !ignore {
        if h!=0 && rows[i].flag&BODY!=0 && hits[1].is_none() && rows.iter().enumerate().any(|(j,r)|j!=i&&r.flag&BODY!=0) {
            copy_selected_handles(e,&rows,&mut flags,i)?;
        }
        let indices=rows.iter().enumerate().map(|(i,r)|(r.h.old(),i)).collect();
        for (j, _) in hits.into_iter().flatten() {
            propagate(e,&rows,&mut flags,&indices,j)?;
        }
    }
    commit(e,&rows,&flags)?;
    e.set_ptr(ed,"active_strip",Some(active))?;
    Ok(if HANDLE {"FINISHED|PASS_THROUGH"} else {FINISHED})
}

fn intersection(a:[f64;4],b:[f64;4])->bool {a[0]<=b[1] && b[0]<=a[1] && a[2]<=b[3] && b[2]<=a[3]}
fn inside(poly:&[[f64;2]],[x,y]:[f64;2])->bool {
    let mut hit = false;
    for (&[x0,y0],&[x1,y1]) in poly.iter().zip(poly.iter().cycle().skip(1)) {
        if (y0>y)!=(y1>y) && x < (x1-x0)*(y-y0)/(y1-y0)+x0 { hit=!hit; }
    }
    hit
}
fn lasso_intersects(poly:&[[f64;2]],r:[f64;4])->bool {
    let corner=[[r[0],r[2]],[r[0],r[3]],[r[1],r[3]],[r[1],r[2]]];
    if corner.into_iter().any(|p|inside(poly,p)) || poly.iter().any(|&[x,y]|(r[0]..=r[1]).contains(&x)&&(r[2]..=r[3]).contains(&y)) { return true; }
    let cross=|a:[f64;2],b:[f64;2],c:[f64;2]|(b[0]-a[0])*(c[1]-a[1])-(b[1]-a[1])*(c[0]-a[0]);
    poly.iter().zip(poly.iter().cycle().skip(1)).any(|(&a,&b)| {
        corner.iter().zip(corner.iter().cycle().skip(1)).any(|(&c,&d)| {
            intersection([a[0].min(b[0]),a[0].max(b[0]),a[1].min(b[1]),a[1].max(b[1])],[c[0].min(d[0]),c[0].max(d[0]),c[1].min(d[1]),c[1].max(d[1])]) && cross(a,b,c)*cross(a,b,d)<=0. && cross(c,d,a)*cross(c,d,b)<=0.
        })
    })
}

pub(super) fn gesture<const MODE: u8>(run: &mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let e = &mut *run.engine;
    let view=View::get(e,t)?;
    let rows=strips(e,t)?;
    let op=choice(p,"mode","SET",&["SET","ADD","SUB"])?;
    let mut flags:Vec<_>=rows.iter().map(|r|r.flag).collect();
    let poly=if MODE==2 {
        let points=p.get("path").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        if points.is_empty() {return Ok("PASS_THROUGH");}
        points.iter().filter_map(|q| vec2(q.get("loc").unwrap_or(q))).map(|p|view.to_view(p)).collect::<Vec<_>>()
    }else{Vec::new()};
    let rect=if MODE==0{box_rect(view,p)?}else{[0.;4]};
    if MODE==0 && view.preview && !preview_only(e,t) {return Ok(CANCELLED);}
    if MODE==0&&retiming_overlay(e,t,view) && rows.iter().any(|r|r.flag&(1<<19)!=0 &&
        e.vse_selected_retime_frames(r.h).is_ok_and(|keys|!keys.is_empty()))
    {
        let mut changes=Vec::new();
        for r in rows.iter().filter(|r|r.flag&(1<<19)!=0 && (rect[2]..=rect[3]).contains(&retiming_center(view,r))) {
            if r.range.into_iter().any(|f|(rect[0]..=rect[1]).contains(&f64::from(f))) {
                e.vse_retime(r.h,"realize",0,0.)?;
            }
            changes.extend(e.vse_retiming_frames(r.h)?.into_iter().filter_map(|(f,_)|
                ((r.range[0]..=r.range[1]).contains(&f)&&(rect[0]..=rect[1]).contains(&f64::from(f))).then_some((r.h,f,op!="SUB"))
            ));
        }
        let changed=e.vse_retiming_selection(parent(e,t)?,op=="SET",&changes)?;
        return Ok(if changed{FINISHED}else{CANCELLED});
    }
    let mut circles=Vec::new();
    if MODE==1 {
        if let Some(path)=t.member_value("event").and_then(|event|event.get("path")).and_then(Value::as_array){
            circles.extend(path.iter().filter_map(|v|Some(view.to_view([v["x"].as_f64()?,v["y"].as_f64()?]))));
        }
        if circles.is_empty(){
            circles.push(view.to_view([operator_int(p,"x",0)? as f64,operator_int(p,"y",0)? as f64]));
        }
    }
    let radius=operator_int(p,"radius",25)?.max(1) as f64;
    let handles=MODE==0 && operator_bool(p,"include_handles",false)? && !view.preview;
    let do_conn=MODE!=2 && !view.preview && !operator_bool(p,"ignore_connections",false)?;
    let ids=if do_conn {rows.iter().enumerate().map(|(i,r)|(r.h.old(),i)).collect()}else{HashMap::new()};
    if op=="SET" {clear(&mut flags);}
    let mut hit=false;
    let preview = if view.preview { Some(preview_rows(e, t, &rows)?) } else { None };
    let mut visible = preview.iter().flatten().copied().peekable();
    for (i,r) in rows.iter().enumerate() {
        let shape = if view.preview {
            if visible.next_if_eq(&i).is_none() { continue; }
            Some(preview_quad(e, t, r, Some(&run.jail))?)
        } else { None };
        let b = shape.as_ref().map_or_else(|| r.rect(), |s| quad_rect(&s.corners));
        let found=match MODE {
            0=>if let Some(q)=shape.as_ref().map(|s|s.corners){
                q.into_iter().any(|[x,y]|(rect[0]..=rect[1]).contains(&x)&&(rect[2]..=rect[3]).contains(&y))
                    ||[[rect[0],rect[2]],[rect[0],rect[3]],[rect[1],rect[2]],[rect[1],rect[3]]].into_iter().any(|p|in_quad(&q,p))
            }else{intersection(rect,b)},
            1 => circles.iter().any(|circle|if let Some(shape) = &shape {
                (circle[0] - shape.origin[0]).hypot(circle[1] - shape.origin[1]) <= (radius * view.per_pixel[0]).floor()
            } else {
                let point = [circle[0].clamp(b[0], b[1]), circle[1].clamp(b[2], b[3])];
                (0..2).map(|k|((circle[k]-point[k])/(radius*view.per_pixel[k])).powi(2)).sum::<f64>()<=1.
            }),
            _ if view.preview => shape.is_some_and(|shape| inside(&poly, shape.origin)),
            _=>lasso_intersects(&poly,b),
        };
        if !found {continue;}
        hit=true;
        if handles {
            let width=(view.per_pixel[0]*32.).min((b[1]-b[0])*0.5);
            let m=(if rect[0]<b[0]+width{LEFT}else{0})|(if rect[1]>b[1]-width{RIGHT}else{0});
            if m!=0 {if op=="SUB" {flags[i]&=!m;if flags[i]&(LEFT|RIGHT)==0{flags[i]&=!BODY;}}else{flags[i]|=BODY|m;}}
        } else {
            if MODE==0 && !view.preview {flags[i]&=!(LEFT|RIGHT);}
            if op=="SUB" {flags[i]&=!BODY;} else {flags[i]|=BODY;}
        }
        if do_conn {propagate(e,&rows,&mut flags,&ids,i)?;}
    }
    let changed=commit(e,&rows,&flags)?;
    Ok(if MODE==1 || (MODE==0 && (changed || view.preview)) || hit{FINISHED}else{CANCELLED})
}
