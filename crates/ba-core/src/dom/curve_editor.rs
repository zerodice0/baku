use super::{Handle, Key, Kind, LegacyEditSpline, NativeEngine, Result, ShimError};
use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq)]
struct Visit(f32, usize);
impl Eq for Visit {}
impl Ord for Visit {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.total_cmp(&self.0).then_with(|| other.1.cmp(&self.1))
    }
}
impl PartialOrd for Visit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

fn shortest(spline: &mut LegacyEditSpline, src: usize, dst: usize) {
    let [u,v] = spline.size;
    let n = spline.points.len();
    if v <= 1 {
        let (mut first,mut last) = if src < dst {(src,dst)} else {(dst,src)};
        if spline.flags[0] & 1 != 0 {
            let len = |a:usize,b:usize| {
                let mut i = a;
                let mut sum = 0.;
                while i != b {
                    let next = (i+1)%n;
                    sum += spline.points[i].co.distance(spline.points[next].co);
                    i = next;
                }
                sum
            };
            if len(first,last) > len(last,first) { std::mem::swap(&mut first,&mut last); }
        }
        loop {
            spline.points[first].select(true);
            if first == last { break; }
            first = (first+1)%n;
        }
        return;
    }
    let mut frontier = std::collections::BinaryHeap::new();
    let mut cost = vec![f32::INFINITY;n];
    let mut prev = vec![usize::MAX;n];
    frontier.push(Visit(0.,src));
    cost[src] = 0.;
    prev[src] = src;
    let step = |i: usize, max: usize, cyc: bool, direction: isize| {
        let j = i as isize + direction;
        if cyc { Some(j.rem_euclid(max as isize) as usize) }
        else { usize::try_from(j).ok().filter(|&j| j < max) }
    };
    while let Some(Visit(dist,at)) = frontier.pop() {
        if at == dst { break; }
        if dist != cost[at] { continue; }
        let (x,y) = (at%u, at/u);
        for direction in [-1,1] {
            let neighbors = [step(x,u,spline.flags[0]&1!=0,direction).map(|x| y*u+x),
                step(y,v,spline.flags[1]&1!=0,direction).map(|y| y*u+x)];
            for next in neighbors.into_iter().flatten() {
                let new_cost = dist + spline.points[at].co.distance(spline.points[next].co);
                if new_cost < cost[next] {
                    cost[next] = new_cost;
                    prev[next] = at;
                    frontier.push(Visit(new_cost,next));
                }
            }
        }
    }
    if prev[dst] != usize::MAX {
        let mut at = dst;
        while at != src { spline.points[at].select(true); at = prev[at]; }
    }
}

impl NativeEngine {
    pub fn legacy_curve_set_active_point(&mut self, data: Handle, spline: i64, point: i64) -> Result<()> {
        self.writable(data)?;
        self.edit(|e| { e.int(data.key,"actnu",spline)?; e.int(data.key,"actvert",point) })
    }

    pub fn legacy_curve_pick_path(&mut self, data: Handle, spline: Handle, index: usize, destination: usize, select: bool, path: bool) -> Result<&'static str> {
        let mut value = self.legacy_edit_spline(spline)?;
        if destination >= value.points.len() { return Ok("CANCELLED"); }
        let raw = self.value(data)?;
        let active_spline = raw.int("actnu");
        let active_point = raw.int("actvert");
        if path {
            let Ok(source) = usize::try_from(active_point) else { return Ok("PASS_THROUGH"); };
            if index as i64 != active_spline { return Err(ShimError::value("Control point belongs to another spline")); }
            if source == destination || source >= value.points.len() { return Ok("CANCELLED"); }
            shortest(&mut value,source,destination);
        } else {
            for point in value.points.iter_mut().filter(|p| !p.hidden) { point.select(select); }
        }
        self.transaction(|e| {
            e.legacy_write_edit_spline(data,Some(spline),&value,false)?;
            if path { e.legacy_curve_set_active_point(data,index as i64,destination as i64)?; }
            else if !select && index as i64 == active_spline && value.points.get(active_point as usize).is_some_and(|p| !p.selected()) {
                e.legacy_curve_set_active_point(data,-1,-1)?;
            }
            Ok("FINISHED")
        })
    }

    pub fn unlink_text_font(&mut self, text: Handle, property: &str) -> Result<bool> {
        if self.value(text)?.ty() != "Curve" || !matches!(property,"font"|"font_bold"|"font_italic"|"font_bold_italic") { return Ok(false); }
        if self.ptr(text,property)?.is_none() { return Ok(false); }
        let builtin = self.document().ids("VF").find(|font| ["filepath","name"].iter().any(|field| matches!(font.string(field),"<builtin>"|".Bfont"))).map(|v| v.old());
        self.transaction(|e| {
            let font = if let Some(old) = builtin { e.handle(Key::id(old))? }
                else { let font = e.create(Kind::Font,"Bfont Regular")?; e.set_font_filepath(font,"<builtin>")?; font };
            e.set_ptr(text,property,Some(font))?;
            Ok(true)
        })
    }

    pub fn legacy_font_copy(&mut self,characters:&[super::LegacyFontChar]) {
        if !characters.is_empty(){self.editor_clipboard.font_text=Some(characters.into());}
    }

    pub fn legacy_font_paste(&self)->Option<std::sync::Arc<[super::LegacyFontChar]>> {
        self.editor_clipboard.font_text.clone()
    }

    pub fn legacy_font_clear_clipboard(&mut self) {
        self.editor_clipboard.font_text=None;
    }

    pub fn legacy_font_arm_accent(&mut self) {
        self.editor_clipboard.font_accent=true;
    }

    pub fn legacy_font_take_accent(&mut self)->bool {
        std::mem::take(&mut self.editor_clipboard.font_accent)
    }

    pub fn legacy_font_move_cursor(&self,data:Handle,index:usize,step:i32,line_end:bool)->Result<Option<usize>> {
        Ok(ba_blend::font::text_cursor_move(self.value(data)?,index,step,line_end,self.doc.path.parent()))
    }

    pub fn legacy_font_pick_selection(&mut self, object: Handle, data: Handle, points: &[[f32;2]]) -> Result<bool> {
        let path_scale=if let Some(path)=self.ptr(data,"textoncurve")? {
            let object_inverse=glam::Mat4::from_cols_array(&self.object_world_matrix(object)?).inverse();
            let path_world=glam::Mat4::from_cols_array(&self.object_world_matrix(path)?);
            (object_inverse*path_world).x_axis.truncate().length()
        } else {1.};
        let Some(offsets)=ba_blend::font::text_selection(self.value(data)?,points,path_scale,self.doc.path.parent()) else {return Ok(false);};
        let Some((&start,rest))=offsets.split_first() else {return Ok(false);};
        let mut font = self.legacy_font_edit(data)?;
        if let Some(ch)=font.chars.get(font.cursor.saturating_sub(1)) {font.current=*ch;}
        font.anchor=start;
        font.cursor=start;
        for (i,&offset) in rest.iter().enumerate() {
            if let Some(ch)=font.chars.get(font.cursor.saturating_sub(1)) {font.current=*ch;}
            if i==0 && start!=0 {font.anchor=offset;}
            font.cursor=offset;
        }
        self.transaction(|e| {
            e.legacy_write_font_edit(data,&font,false)?;
            if font.current.material > 0 {
                e.set_active_material_slot(object,font.current.material.saturating_sub(1) as usize)?;
            }
            Ok(true)
        })
    }
}
