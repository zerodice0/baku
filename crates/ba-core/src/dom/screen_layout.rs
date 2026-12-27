use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError, unique_name};
use ba_blend::Value;
use std::collections::{BTreeMap, BTreeSet};

const VERTS: [&str; 4] = ["v1", "v2", "v3", "v4"];
const AREA_RECT: [&str; 4] = ["totrct.xmin", "totrct.ymin", "totrct.xmax", "totrct.ymax"];
const REGION_RECT: [&str; 4] = ["winrct.xmin", "winrct.ymin", "winrct.xmax", "winrct.ymax"];
const MINIMUM: [i32; 2] = [29, 26];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub lo: [i32; 2],
    pub hi: [i32; 2],
}
impl ScreenRect {
    pub fn contains(self, p: [i32; 2]) -> bool { (0..2).all(|i| (self.lo[i]..=self.hi[i]).contains(&p[i])) }
    fn intersects_seam(self, other: Self, axis: usize) -> bool {
        (self.hi[axis] == other.lo[axis] || self.lo[axis] == other.hi[axis])
            && self.hi[1-axis].min(other.hi[1-axis]) > self.lo[1-axis].max(other.lo[1-axis])
    }
    fn corners(self) -> [[i32; 2]; 4] {
        let (lo, hi) = (self.lo, self.hi);
        [lo, [lo[0], hi[1]], hi, [hi[0], lo[1]]]
    }
    fn size(self, i: usize) -> i32 { self.hi[i] - self.lo[i] }
}

fn point(v: Value<'_>) -> [i32; 2] { [v.int("vec.x") as i32, v.int("vec.y") as i32] }
fn raw_rect(area: Value<'_>) -> Option<ScreenRect> {
    Some(ScreenRect { lo: point(area.follow("v1")?), hi: point(area.follow("v3")?) })
}
fn list_reset(e: &mut Edit<'_>, key: Key, list: &str) -> Result<()> {
    e.field(key, list)?.fill(0);
    Ok(())
}
fn clone_record(e: &mut Edit<'_>, source: Key, ty: &str, owner: u64) -> Result<Key> {
    let data = e.bytes(source)?.to_vec();
    let copy = e.add(owner, ty, 1)?;
    e.bytes_mut(copy)?.copy_from_slice(&data);
    Ok(copy)
}
fn free_optional(e: &mut Edit<'_>, copy: Key, original: Value<'_>, fields: &[&str]) -> Result<()> {
    for field in fields {
        if original.field(field).is_some() { e.field(copy, field)?.fill(0); }
    }
    Ok(())
}

fn copy_owned_record(e:&mut Edit<'_>,owner:u64,original:Value<'_>,dst:Key,field:&str,clear:&[&str])->Result<()> {
    let Some(record)=original.follow(field).filter(|v|original.local_block_meta(v.old()).is_some()) else {return Ok(());};
    let copy=clone_record(e,Key::data(owner,record.old()),record.ty(),dst.owner)?;
    free_optional(e,copy,record,clear)?;
    e.ptr(dst,field,copy.old)
}

fn copy_regions(e: &mut Edit<'_>, owner: u64, src: Value<'_>, dst: Key) -> Result<()> {
    list_reset(e, dst, "regionbase")?;
    for region in src.list("regionbase") {
        let r = clone_record(e, Key::data(owner, region.old()), "ARegion", dst.owner)?;
        free_optional(e, r, region, &["next", "prev", "runtime", "panels", "panels_category_active", "ui_lists", "ui_previews", "view_states", "textbox_states", "v2d.tab_offset", "v2d.smooth", "v2d.smooth_timer"])?;
        if let Some(data) = region.follow("regiondata") {
            if data.ty() == "RegionView3D" {
                let copy = clone_record(e, Key::data(owner, data.old()), data.ty(), dst.owner)?;
                free_optional(e, copy, data, &["localvd", "clipbb", "render_engine", "sms", "smooth_timer", "viewmat", "viewinv", "winmat", "persmat", "persinv"])?;
                copy_owned_record(e,owner,data,copy,"localvd",&["localvd","clipbb","render_engine","sms","smooth_timer"])?;
                copy_owned_record(e,owner,data,copy,"clipbb",&[])?;
                e.ptr(r, "regiondata", copy.old)?;
            } else {
                e.ptr(r, "regiondata", 0)?;
                copy_owned_record(e,owner,region,r,"regiondata", &["runtime"])?;
            }
        }
        e.push(dst, "regionbase", r)?;
    }
    Ok(())
}
fn copy_area(e: &mut Edit<'_>, owner: u64, area: Value<'_>, screen: Key) -> Result<Key> {
    let copy = clone_record(e, Key::data(owner, area.old()), "ScrArea", screen.owner)?;
    free_optional(e, copy, area, &["next", "prev", "full", "global", "regionbase", "spacedata", "actionzones", "handlers", "runtime"])?;
    e.push(screen, "areabase", copy)?;
    copy_editor_data(e,owner,area,copy)?;
    Ok(copy)
}

fn copy_editor_data(e:&mut Edit<'_>,owner:u64,area:Value<'_>,copy:Key)->Result<()> {
    list_reset(e,copy,"spacedata")?;
    copy_regions(e, owner, area, copy)?;
    for space in area.list("spacedata") {
        let dst = clone_record(e, Key::data(owner, space.old()), space.ty(), copy.owner)?;
        free_optional(e, dst, space, &["next", "prev", "runtime", "localvd"])?;
        if space.field("regionbase").is_some() { copy_regions(e, owner, space, dst)?; }
        match space.ty() {
            "View3D"=>copy_owned_record(e,owner,space,dst,"localvd",&["next","prev","localvd","regionbase","runtime"])?,
            "SpaceFile"=>{
                for field in ["params","asset_params"] {copy_owned_record(e,owner,space,dst,field,&[])?;}
                free_optional(e,dst,space,&["folder_histories","folders_prev","folders_next","op","files","layout"])?;
            }
            "SpaceIpo"|"SpaceNla"=>{
                copy_owned_record(e,owner,space,dst,"ads",&["chanbase"])?;
            }
            "SpaceNode"=>{
                list_reset(e,dst,"treepath")?;
                for node in space.list("treepath") {
                    let item=clone_record(e,Key::data(owner,node.old()),node.ty(),dst.owner)?;
                    free_optional(e,item,node,&["next","prev"])?;
                    e.push(dst,"treepath",item)?;
                }
            }
            _=>{},
        }
        e.push(copy, "spacedata", dst)?;
    }
    Ok(())
}

fn remove_regions(e:&mut Edit<'_>,parent:Value<'_>,owner:u64)->Result<()> {
    for r in parent.list("regionbase") {
        if let Some(data)=r.follow("regiondata") {
            if let Some(local)=data.follow("localvd") {e.delete(Key::data(owner,local.old()))?;}
            if let Some(bounds)=data.follow("clipbb") {e.delete(Key::data(owner,bounds.old()))?;}
            e.delete(Key::data(owner,data.old()))?;
        }
        e.delete(Key::data(owner,r.old()))?;
    }
    Ok(())
}
fn remove_space(e:&mut Edit<'_>,space:Value<'_>,owner:u64)->Result<()> {
    remove_regions(e,space,owner)?;
    for field in ["localvd","params","asset_params","ads"] {
        if let Some(child)=space.follow(field).filter(|v|space.local_block_meta(v.old()).is_some()) {e.delete(Key::data(owner,child.old()))?;}
    }
    for node in space.list("treepath") {e.delete(Key::data(owner,node.old()))?;}
    e.delete(Key::data(owner,space.old()))
}
fn remove_editor_data(e:&mut Edit<'_>,area:Value<'_>,owner:u64)->Result<()> {
    remove_regions(e,area,owner)?;
    for space in area.list("spacedata") {remove_space(e,space,owner)?;}
    Ok(())
}

fn write_rect(e: &mut Edit<'_>, key: Key, paths: [&str; 4], rect: ScreenRect) -> Result<()> {
    for (path,val) in paths.into_iter().zip([rect.lo[0],rect.lo[1],rect.hi[0],rect.hi[1]]) {
        e.int(key,path,i64::from(val))?;
    }
    e.int(key,"winx",i64::from((rect.size(0)+1).max(0)))?;
    e.int(key,"winy",i64::from((rect.size(1)+1).max(0)))
}

fn layout_regions<'a>(e: &mut Edit<'a>, regions: impl IntoIterator<Item=(Key, Value<'a>)>, rect: ScreenRect, area:Value<'a>) -> Result<()> {
    layout_regions_aligned(e, regions.into_iter().map(|(k,r)|(k,r,r.int("alignment"))), rect, area.floats("quadview_ratio"))
}
fn layout_regions_aligned<'a>(e: &mut Edit<'a>, regions: impl IntoIterator<Item=(Key, Value<'a>,i64)>, mut rect: ScreenRect, ratio:[f32;2]) -> Result<()> {
    let mut quad = 0;
    let mut prev = rect;
    let mut prev_hidden = false;
    for (key,r,align) in regions {
        let alignment = align & 15;
        let hidden = r.int("flag") & 1 != 0 || align & 128 != 0 && prev_hidden;
        let typ = r.int("regiontype");
        let base = if align & 32 != 0 { &mut prev } else { &mut rect };
        let mut sub = *base;
        if hidden {
            sub.hi = [sub.lo[0]-1, sub.lo[1]-1];
        } else {
            let to_axis = match alignment { 1|2 => Some(1), 3|4 => Some(0), _ => None };
            if let Some(axis) = to_axis {
                let (field,win) = if axis == 0 { ("sizex","winx") } else { ("sizey","winy") };
                let preferred = r.int(field) as i32;
                let saved = r.int(win) as i32;
                let size = if preferred > 0 { preferred } else if saved > 0 { saved } else if matches!(typ,1|11|12|15|16) { MINIMUM[1] } else { MINIMUM[axis] };
                let size = size.min((base.size(axis)+1).max(0));
                if matches!(alignment,1|4) {
                    sub.lo[axis] = sub.hi[axis] - size + 1;
                    if r.int("overlap") == 0 { base.hi[axis] = sub.lo[axis] - 1; }
                } else {
                    sub.hi[axis] = sub.lo[axis] + size - 1;
                    if r.int("overlap") == 0 { base.lo[axis] = sub.hi[axis] + 1; }
                }
            } else if alignment == 8 {
                let mid = std::array::from_fn::<_,2,_>(|i|sub.lo[i]+(sub.size(i) as f32*if ratio[i]>0. {ratio[i]}else{0.5}) as i32);
                if quad & 2 == 0 { sub.hi[0] = mid[0]; } else { sub.lo[0] = mid[0]+1; }
                if quad & 1 == 0 { sub.hi[1] = mid[1]; } else { sub.lo[1] = mid[1]+1; }
                quad += 1;
            } else if alignment == 7 {
                sub = ScreenRect { lo: [r.int(REGION_RECT[0]) as i32,r.int(REGION_RECT[1]) as i32],
                    hi: [r.int(REGION_RECT[2]) as i32,r.int(REGION_RECT[3]) as i32] };
            }
        }
        write_rect(e,key,REGION_RECT,sub)?;
        if typ == 0 && let Some(view) = r.follow("regiondata").filter(|data| data.ty() == "RegionView3D")
            && key.old == r.old() {
            let rv = Key::data(key.owner,view.old());
            free_optional(e,rv,view,&["viewmat","viewinv","winmat","persmat","persinv"])?;
        }
        prev = sub;
        prev_hidden = hidden;
    }
    Ok(())
}

fn read_link(e:&Edit<'_>,key:Key,field:&str)->Result<u64> {
    let header=e.file.header();
    let structure=e.file.dna().find(if field.starts_with("spacedata") {"ScrArea"}else{"SpaceLink"})
        .ok_or_else(||ShimError::missing("screen layout DNA"))?;
    let offset=e.file.dna().field(structure,field.split('.').next().unwrap_or(field))
        .ok_or_else(||ShimError::missing(field))?.offset
        + usize::from(field.ends_with(".last"))*header.pointer_size;
    let bytes=&e.bytes(key)?[offset..offset+header.pointer_size];
    Ok(if header.pointer_size==4 {
        u64::from(header.endian.u32(bytes.try_into().expect("four-byte pointer")))
    }else{header.endian.u64(bytes.try_into().expect("eight-byte pointer"))})
}

fn copied_regions<'a>(e: &Edit<'a>, copy: Key, original: Value<'a>) -> Result<Vec<(Key,Value<'a>)>> {
    let header = e.file.header();
    let decode = |bytes: &[u8]| if header.pointer_size == 4 {
        u64::from(header.endian.u32(bytes.try_into().expect("four-byte SDNA pointer")))
    } else {
        header.endian.u64(bytes.try_into().expect("eight-byte SDNA pointer"))
    };
    let offset = original.field("regionbase").ok_or_else(|| ShimError::missing("area regionbase"))?.offset();
    let bytes = e.bytes(copy)?;
    let mut next = decode(&bytes[offset..offset+header.pointer_size]);
    let mut regions = Vec::new();
    for region in original.list("regionbase") {
        let key = Key::data(copy.owner,next);
        next = decode(&e.bytes(key)?[..header.pointer_size]);
        regions.push((key,region));
    }
    Ok(regions)
}

struct Grid {
    vertices: BTreeMap<[i32;2],Key>,
    edges: BTreeMap<(u64,u64),Key>,
    used_vertices: BTreeSet<u64>,
    used_edges: BTreeSet<(u64,u64)>,
    duplicate_vertices: Vec<Key>,
    duplicate_edges: Vec<Key>,
}
impl Grid {
    fn existing(screen: Value<'_>, owner: u64) -> Self {
        let mut grid=Self::empty();
        for v in screen.list("vertbase") {
            if let Some(old)=grid.vertices.insert(point(v),Key::data(owner,v.old())) {grid.duplicate_vertices.push(old);}
        }
        for ed in screen.list("edgebase") {
            let (a,b)=(ed.ptr("v1"),ed.ptr("v2"));
            if let Some(old)=grid.edges.insert((a.min(b),a.max(b)),Key::data(owner,ed.old())) {grid.duplicate_edges.push(old);}
        }
        grid
    }
    fn empty() -> Self { Self { vertices:BTreeMap::new(),edges:BTreeMap::new(),used_vertices:BTreeSet::new(),used_edges:BTreeSet::new(),duplicate_vertices:Vec::new(),duplicate_edges:Vec::new() } }
    fn assign(&mut self, e: &mut Edit<'_>, screen: Key, area: Key, rect: ScreenRect) -> Result<()> {
        let mut list = [0;4];
        for ((p, field),addr) in rect.corners().into_iter().zip(VERTS).zip(&mut list) {
            let key = if let Some(&key) = self.vertices.get(&p) { key } else {
                let key = e.add(screen.owner,"ScrVert",1)?;
                e.int(key,"vec.x",i64::from(p[0]))?;
                e.int(key,"vec.y",i64::from(p[1]))?;
                e.push(screen,"vertbase",key)?;
                self.vertices.insert(p,key);
                key
            };
            if e.value(area).is_err() || e.value(area)?.ptr(field) != key.old { e.ptr(area,field,key.old)?; }
            *addr = key.old;
            self.used_vertices.insert(key.old);
        }
        for (&a,&b) in list.iter().zip(list.iter().cycle().skip(1)) {
            let edge = (a.min(b),a.max(b));
            if self.used_edges.insert(edge) && !self.edges.contains_key(&edge) {
                let key = e.add(screen.owner,"ScrEdge",1)?;
                e.ptr(key,"v1",edge.0)?;
                e.ptr(key,"v2",edge.1)?;
                e.push(screen,"edgebase",key)?;
            }
        }
        Ok(())
    }
    fn remove_unused(self, e: &mut Edit<'_>, screen: Key) -> Result<()> {
        for key in self.duplicate_edges {e.unlink(screen,"edgebase",key)?;e.delete(key)?;}
        for (edge,key) in self.edges {
            if !self.used_edges.contains(&edge) { e.unlink(screen,"edgebase",key)?; e.delete(key)?; }
        }
        for key in self.duplicate_vertices {e.unlink(screen,"vertbase",key)?;e.delete(key)?;}
        for (_,key) in self.vertices {
            if !self.used_vertices.contains(&key.old) { e.unlink(screen,"vertbase",key)?; e.delete(key)?; }
        }
        Ok(())
    }
}

fn select_layout(e:&mut Edit<'_>,window:Handle,workspace:Key,layout:u64,screen:u64)->Result<()> {
    let w=e.value(window.key)?;
    let hook=w.follow("workspace_hook").ok_or_else(||ShimError::missing("window workspace hook"))?;
    let winid=w.int("winid");
    if let Some(old)=hook.follow("act_layout").and_then(|l|l.follow("screen")).filter(|v|v.old()!=screen) {
        e.int(Key::id(old.old()),"winid",0)?;
    }
    let h=Key::data(window.owner(),hook.old());
    e.ptr(h,"active",workspace.old)?;
    e.ptr(h,"act_layout",layout)?;
    e.int(Key::id(screen),"winid",winid)?;
    if let Some(global)=e.file.ids("GLOB").next() {e.ptr(Key::id(global.old()),"curscreen",screen)?;}
    let prior=e.value(workspace)?.list("hook_layout_relations")
        .find(|r|r.ptr("parent")==hook.old()||r.int("parentid")==winid);
    let rel=if let Some(r)=prior {Key::data(workspace.old,r.old())}else{
        let r=e.add(workspace.old,"WorkSpaceDataRelation",1)?;
        e.push(workspace,"hook_layout_relations",r)?;
        r
    };
    e.ptr(rel,"parent",hook.old())?;
    e.int(rel,"parentid",winid)?;
    e.ptr(rel,"value",layout)
}

fn selectable_layout(layout:Value<'_>)->bool {
    layout.follow("screen").is_some_and(|s|s.int("winid")==0&&s.int("temp")==0&&s.int("state")==0)
}

fn window_bounds(rects: impl Iterator<Item=ScreenRect>) -> ScreenRect {
    rects.fold(ScreenRect { lo:[i32::MAX;2], hi:[i32::MIN;2] }, |mut acc,r| {
        for i in 0..2 { acc.lo[i]=acc.lo[i].min(r.lo[i]); acc.hi[i]=acc.hi[i].max(r.hi[i]); }
        acc
    })
}
fn inset(mut rect: ScreenRect, bounds: ScreenRect, one: bool) -> ScreenRect {
    if !one {
        for i in 0..2 { rect.lo[i] += i32::from(rect.lo[i] > bounds.lo[i]); rect.hi[i] -= 1; }
    }
    rect
}

impl NativeEngine {
    pub fn screen_open_window(&mut self, source: Handle, area: Option<Handle>, duplicate: bool) -> Result<Handle> {
        let w = self.value(source)?;
        let screen = self.screen_active(Some(source)).ok_or_else(|| ShimError::missing("window's screen"))?;
        let workspace = self.screen_workspace(Some(source)).ok_or_else(|| ShimError::missing("window's workspace"))?;
        let owner = source.owner();
        let wm = Key::id(owner);
        let input = self.value(screen)?;
        let requested = area.and_then(|h| self.value(h).ok());
        let single = if duplicate { None } else {
            requested.or_else(|| input.list("areabase").max_by_key(|a| a.int("winx") * a.int("winy")))
        };
        if !duplicate && single.is_none() { return Err(ShimError::missing("window editor")); }
        let name = unique_name(self.document(), Kind::Screen, input.id_name())?;
        let (pos, size) = if let Some(a) = requested {
            ([w.int("posx") + a.int("totrct.xmin"), w.int("posy") + a.int("totrct.ymin")], [a.int("winx"), a.int("winy")])
        } else if duplicate {
            ([w.int("posx") + 10, w.int("posy")], [w.int("sizex"), w.int("sizey")])
        } else {
            let size = [w.int("sizex") * 95 / 100, w.int("sizey") * 9 / 10];
            ([w.int("posx") + (w.int("sizex") - size[0]) / 2, w.int("posy") + (w.int("sizey") - size[1]) / 2], size)
        };
        let parent = if duplicate { w.ptr("parent") } else { let p = w.ptr("parent"); if p == 0 { source.old() } else { p } };
        let winid = self.value(self.handle(wm)?)?.list("windows").map(|w| w.int("winid")).max().unwrap_or(0) + 1;
        let fresh = requested.is_none() && !duplicate;
        let single = single.map(|a| Key::data(screen.old(), a.old()));
        let (win,new_area) = self.edit(|e| {
            let w = e.value(source.key)?;
            let input = e.value(screen.key)?;
            let out = e.add_id(Kind::Screen, &name)?;
            e.int(out, "winid", winid)?;
            for field in ["flag", "redraws_flag"] { e.int(out, field, input.int(field))?; }
            let mut grid = Grid::empty();
            let mut new_area = None;
            if let Some(area) = single {
                let area = e.value(area)?;
                let rect = ScreenRect { lo: [0, 0], hi: [size[0].max(2) as i32 - 1, size[1].max(2) as i32 - 1] };
                if fresh {
                    let scene=w.follow("scene").ok_or_else(|| ShimError::missing("window scene"))?;
                    let key=e.add(out.old,"ScrArea",1)?;
                    let ty=area.int("spacetype").clamp(1,24);
                    let header=area.list("regionbase").find(|r|r.int("regiontype")==1).map_or(1,|r|r.int("alignment")&15);
                    let space=super::screen_spaces::create(e,key,ty as usize,scene,if header==2 {2} else {1})?;
                    e.int(key,"spacetype",ty)?;
                    e.push(key,"spacedata",space)?;
                    e.push(out,"areabase",key)?;
                    grid.assign(e,out,key,rect)?;
                    new_area=Some(key);
                } else {
                    let copy = copy_area(e, screen.old(), area, out)?;
                    grid.assign(e, out, copy, rect)?;
                    layout_regions(e, copied_regions(e,copy,area)?, rect, area)?;
                }
            } else {
                for area in input.list("areabase") {
                    let Some(rect) = raw_rect(area) else { continue; };
                    let copy = copy_area(e, screen.old(), area, out)?;
                    grid.assign(e, out, copy, rect)?;
                }
            }
            let layout = e.add(workspace.old(), "WorkSpaceLayout", 1)?;
            e.string(layout, "name", &name)?;
            e.ptr(layout, "screen", out.old)?;
            e.push(workspace.key, "layouts", layout)?;
            let hook = e.add(owner, "WorkSpaceInstanceHook", 1)?;
            e.ptr(hook, "active", workspace.old())?;
            e.ptr(hook, "act_layout", layout.old)?;
            let relation = e.add(workspace.old(), "WorkSpaceDataRelation", 1)?;
            e.ptr(relation, "parent", hook.old)?;
            e.int(relation, "parentid", winid)?;
            e.ptr(relation, "value", layout.old)?;
            e.push(workspace.key, "hook_layout_relations", relation)?;
            let win = e.add(owner, "wmWindow", 1)?;
            e.ptr(win, "parent", parent)?;
            e.ptr(win, "scene", w.ptr("scene"))?;
            e.ptr(win, "workspace_hook", hook.old)?;
            let stereo = match w.follow("stereo3d_format") {
                Some(format) => clone_record(e, Key::data(owner, format.old()), "Stereo3dFormat", owner)?,
                None => e.add(owner, "Stereo3dFormat", 1)?,
            };
            e.ptr(win, "stereo3d_format", stereo.old)?;
            e.int(win, "winid", winid)?;
            for (field, value) in [("posx", pos[0]), ("posy", pos[1]), ("sizex", size[0]), ("sizey", size[1])] {
                e.int(win, field, value.clamp(i64::from(i16::MIN), i64::from(i16::MAX)))?;
            }
            e.string(win, "view_layer_name", w.string("view_layer_name"))?;
            e.push(wm, "windows", win)?;
            Ok((win,new_area))
        })?;
        if let Some(area) = new_area { self.screen_arrange_regions(self.handle(area)?)?; }
        self.handle(win)
    }

    pub fn screen_open_editor_window(&mut self, source: Handle, space: &str) -> Result<(Handle, Handle)> {
        self.transaction(|e| {
            let scene = e.ptr(source,"scene")?.ok_or_else(|| ShimError::missing("window scene"))?;
            let window = e.screen_open_window(source,None,false)?;
            let screen = e.screen_active(Some(window)).ok_or_else(|| ShimError::missing("new window screen"))?;
            let area = e.value(screen)?.list("areabase").next().ok_or_else(|| ShimError::missing("new window area"))?;
            let area = e.handle(Key::data(screen.old(),area.old()))?;
            e.screen_set_space(area,scene,space,false,false)?;
            e.edit_view_state(|tx| tx.int(screen.key,"temp",1))?;
            Ok((window,area))
        })
    }

    pub fn screen_close_window(&mut self, window: Handle) -> Result<bool> {
        let owner = window.owner();
        let wm = Key::id(owner);
        let windows = self.value(self.handle(wm)?)?;
        let current = self.value(window)?;
        if current.ptr("parent") == 0 && !windows.list("windows").any(|w| {
            w.old() != window.old() && w.ptr("parent") == 0
                && w.follow("workspace_hook").and_then(|hook| hook.follow("act_layout"))
                    .and_then(|layout| layout.follow("screen")).is_some_and(|screen| screen.int("temp") == 0)
        }) { return Ok(false); }
        let mut remove = BTreeSet::from([window.old()]);
        loop {
            let old = remove.len();
            for w in windows.list("windows") {
                if remove.contains(&w.ptr("parent")) { remove.insert(w.old()); }
            }
            if remove.len() == old { break; }
        }
        self.edit(|e| {
            let windows = e.value(wm)?;
            for workspace in e.file.ids("WS") {
                let ws = Key::id(workspace.old());
                for r in workspace.list("hook_layout_relations") {
                    if windows.list("windows").any(|w| remove.contains(&w.old()) && r.int("parentid") == w.int("winid")) {
                        let r = Key::data(workspace.old(), r.old());
                        e.unlink(ws, "hook_layout_relations", r)?;
                        e.delete(r)?;
                    }
                }
            }
            let global = e.file.ids("GLOB").next();
            let remaining_screen = windows.list("windows").find(|w| !remove.contains(&w.old()))
                .and_then(|w|w.follow("workspace_hook")).and_then(|h|h.follow("act_layout")).map_or(0,|l|l.ptr("screen"));
            for w in windows.list("windows").filter(|w| remove.contains(&w.old())) {
                let key = Key::data(owner, w.old());
                if let Some(h) = w.follow("workspace_hook") {
                    if let Some(workspace) = h.follow("active") && let Some(layout) = h.follow("act_layout")
                        && let Some(screen) = layout.follow("screen")
                    {
                        let screen_key = Key::id(screen.old());
                        if let Some(global) = global.filter(|v| v.ptr("curscreen")==screen.old()) {
                            e.ptr(Key::id(global.old()),"curscreen",remaining_screen)?;
                        }
                        if screen.int("temp") != 0 || w.ptr("parent") != 0 && screen.list("areabase").take(2).count() == 1 {
                            let layout_key = Key::data(workspace.old(), layout.old());
                            e.unlink(Key::id(workspace.old()), "layouts", layout_key)?;
                            e.delete(layout_key)?;
                            e.delete(screen_key)?;
                        } else { e.int(screen_key, "winid", 0)?; }
                    }
                    e.delete(Key::data(owner, h.old()))?;
                }
                if let Some(stereo) = w.follow("stereo3d_format") { e.delete(Key::data(owner, stereo.old()))?; }
                e.unlink(wm, "windows", key)?;
                e.delete(key)?;
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn screen_windows(&self, manager: Handle) -> Result<Vec<Handle>> {
        let manager_data = self.value(manager)?;
        if manager_data.ty() != "wmWindowManager" { return Err(ShimError::value("expected WindowManager")); }
        manager_data.list("windows").map(|w| self.handle(Key::data(manager.old(), w.old()))).collect()
    }

    /// The top bar and status bar areas a window keeps outside its screen.
    pub fn screen_global_areas(&self, window: Handle) -> Result<Vec<Handle>> {
        let data = self.value(window)?;
        if data.ty() != "wmWindow" { return Err(ShimError::value("expected Window")); }
        data.list("global_area_map.areabase").map(|a| self.handle(Key::data(window.owner(), a.old()))).collect()
    }

    pub fn screen_fullscreen_toggle(&mut self, window: Handle) -> Result<()> {
        let state = self.value(window)?.int("windowstate");
        self.edit_view_state(|e| e.int(window.key, "windowstate", if state == 3 { 0 } else { 3 }))
    }

    pub fn screen_workspace_owner(&mut self, workspace: Handle, name: &str, enable: bool) -> Result<bool> {
        let ws = self.value(workspace)?;
        if ws.ty() != "WorkSpace" { return Err(ShimError::value("expected WorkSpace")); }
        let existing = ws.list("owner_ids").find(|v| v.string("name") == name).map(|v| Key::data(workspace.old(), v.old()));
        match (enable, existing) {
            (true, None) => self.edit(|e| {
                let id = e.add(workspace.old(), "wmOwnerID", 1)?;
                e.string(id, "name", name)?;
                e.push(workspace.key, "owner_ids", id)
            })?,
            (false, Some(id)) => self.edit(|e| {
                e.unlink(workspace.key, "owner_ids", id)?;
                e.delete(id)
            })?,
            (true, Some(_)) => (),
            (false, None) => return Ok(false),
        }
        Ok(true)
    }

    pub fn screen_workspace_tool(&self, workspace: Handle, space: i64, mode: i64, fallback: bool) -> Result<Option<&str>> {
        Ok(self.value(workspace)?.list("tools").find(|r| r.int("space_type") == space && r.int("mode") == mode)
            .map(|t| t.string(if fallback { "idname_fallback" } else { "idname" })))
    }

    pub fn screen_set_workspace_tool(&mut self, workspace: Handle, space: i64, mode: i64, id: &str, fallback: bool) -> Result<()> {
        let tool = self.value(workspace)?.list("tools").find(|r| r.int("space_type") == space && r.int("mode") == mode)
            .map(|r| Key::data(workspace.old(), r.old()));
        self.edit_view_state(|e| {
            let t = if let Some(t) = tool { t } else {
                let t = e.add(workspace.old(), "bToolRef", 1)?;
                e.int(t, "space_type", space)?;
                e.int(t, "mode", mode)?;
                e.push(workspace.key, "tools", t)?;
                t
            };
            e.string(t, if fallback { "idname_fallback" } else { "idname" }, id)
        })
    }

    pub fn screen_window(&self) -> Option<Handle> {
        let manager = self.document().ids("WM").next()?;
        let win = manager.list("windows").next()?;
        self.handle(Key::data(manager.old(),win.old())).ok()
    }

    pub fn screen_window_from_token(&self,token:u64)->Option<Handle> {
        self.items(Kind::WindowManager).into_iter().filter_map(|manager|self.screen_windows(manager).ok())
            .flatten().find(|window|window.token()==token)
    }

    pub fn screen_scene_and_layer(&self,window:Handle)->Result<(Handle,Handle)> {
        let window_record=self.value(window)?;
        let scene=self.ptr(window,"scene")?.ok_or_else(||ShimError::missing("window scene"))?;
        let view_layer=window_record.string("view_layer_name");
        let data=self.value(scene)?;
        let layer=data.list("view_layers").find(|layer|layer.string("name")==view_layer)
            .or_else(||data.list("view_layers").next()).ok_or_else(||ShimError::missing("window scene view layer"))?;
        Ok((scene,self.handle(Key::data(scene.old(),layer.old()))?))
    }

    /// Prepare incidence while the first viewport representation is built.
    pub fn prepare_viewport_position_rows(&self, mesh: u64) {
        if let Some(topology) = self.doc.eval_cache.authored_normal_topology(&self.doc.file, self.doc.plan_rev, mesh) {
            topology.prepare_position_rows();
        }
    }

    pub fn screen_evaluated_view(&self,scene:Handle,layer:Handle)->Result<std::sync::Arc<ba_scene_graph::Snapshot>> {
        if self.active_scene().ok()==Some(scene)&&self.view_layer().ok()==Some(layer){return Ok(self.snapshot());}
        Ok(self.screen_view_document(scene,layer)?.flush_document()?.graph.clone())
    }

    fn screen_view_document(&self,scene:Handle,layer:Handle)->Result<super::Document> {
        // Apply pending frame/binding writes to their original scene before
        // changing the evaluation context in this private copy.
        let mut document=self.doc.with_materialized_studio_edits()?.unwrap_or_else(||self.doc.clone());
        let blend=document.blend();
        let global=blend.ids("GLOB").next().ok_or_else(||ShimError::missing("active scene selector"))?;
        let mut edit=super::Edit::with_next(blend,None,document.next_addr);
        edit.ptr(Key::id(global.old()),"curscene",scene.old())?;
        edit.ptr(Key::id(global.old()),"cur_view_layer",layer.old())?;
        let edit=edit.finish_meta()?;
        document.cache=std::sync::Arc::new(super::DomCache::default());
        document.apply_edit_in_place(edit,true,false)?;
        Ok(document)
    }

    pub fn screen_render_view(&self,window:Handle)->Result<Option<Self>> {
        let (scene,layer)=self.screen_scene_and_layer(window)?;
        if self.active_scene().ok()==Some(scene)&&self.view_layer().ok()==Some(layer){return Ok(None);}
        let mut scoped=Self::from_document(self.screen_view_document(scene,layer)?);
        scoped.set_gpu_enabled(self.gpu_enabled());
        Ok(Some(scoped))
    }

    pub fn screen_active(&self, window: Option<Handle>) -> Option<Handle> {
        let from_window = window.or_else(|| self.screen_window()).and_then(|h| {
            self.value(h).ok()?.follow("workspace_hook")?.follow("act_layout")?.follow("screen")
        });
        let screen = from_window.or_else(|| self.document().ids("GLOB").next()?.follow("curscreen"))?;
        self.handle(Key::id(screen.old())).ok()
    }

    pub fn screen_workspace(&self, window: Option<Handle>) -> Option<Handle> {
        let win = self.value(window.or_else(|| self.screen_window())?).ok()?;
        let space = win.follow("workspace_hook")?.follow("active")?;
        self.handle(Key::id(space.old())).ok()
    }

    pub fn screen_workspace_sequencer_scene(&self, workspace: Handle) -> Result<Option<Handle>> {
        let old = self.value(workspace)?.ptr("sequencer_scene");
        (old != 0).then(|| self.handle(Key::id(old))).transpose()
    }

    pub fn screen_set_workspace_sequencer_scene(&mut self, workspace: Handle, scene: Handle) -> Result<()> {
        self.writable(workspace)?;
        if self.value(workspace)?.ty() != "WorkSpace" || self.value(scene)?.ty() != "Scene" {
            return Err(ShimError::value("expected a Workspace and a Scene"));
        }
        self.edit(|e| e.ptr(workspace.key, "sequencer_scene", scene.old()))
    }

    pub fn screen_area_rect(&self, area: Handle) -> Result<ScreenRect> {
        raw_rect(self.value(area)?).ok_or_else(|| ShimError::invalid("area is missing its screen vertices"))
    }

    pub fn screen_area_at(&self, screen: Handle, p: [i32;2]) -> Option<Handle> {
        self.collection_items(screen,"areas").ok()?.into_iter().find(|&a| self.screen_area_rect(a).is_ok_and(|r| r.contains(p)))
    }

    pub fn screen_region_geometry(&mut self, area: Handle, changed: Handle, alignment: i64, flag: i64) -> Result<()> {
        use super::screen_fields::ScreenField as F;
        self.screen_fields(&[(changed,&[F::Int("alignment",alignment),F::Int("flag",flag)])])?;
        self.screen_arrange_regions(area)
    }

    pub fn screen_cleanup_spaces(&mut self)->Result<usize> {
        self.edit(|e|{
            let mut count=0;
            for screen in e.file.ids("SR").filter(|s|s.ptr("id.lib")==0) {
                for area in screen.list("areabase") {
                    let parent=Key::data(screen.old(),area.old());
                    for space in area.list("spacedata").skip(1) {
                        e.unlink(parent,"spacedata",Key::data(screen.old(),space.old()))?;
                        remove_space(e,space,screen.old())?;
                        count+=1;
                    }
                }
            }
            Ok(count)
        })
    }

    pub fn screen_resize_region(&mut self,area:Handle,region:Handle,delta:i32,axis:usize)->Result<bool> {
        use super::screen_fields::ScreenField as F;
        let r=self.value(region)?;
        let flag=r.int("flag");
        let (size,win)=if axis==0 {("sizex","winx")}else{("sizey","winy")};
        let mut origin=r.int(size);
        if origin==0 {origin=r.int(win);}
        let hidden=flag&1!=0;
        if hidden {origin=0;}
        let available=self.screen_area_rect(area)?.size(axis) as i64;
        let requested=origin+i64::from(delta);
        let collapse=20;
        let flag=if requested<collapse {flag|129}else{flag&!129};
        let next=if requested<collapse || flag&16!=0 {origin}else{requested.clamp(0,(available-20).clamp(0,1000))};
        self.screen_fields(&[(region,&[F::Int(size,next),F::Int("flag",flag)])])?;
        self.screen_arrange_regions(area)?;
        Ok(true)
    }

    pub fn screen_arrange_regions(&mut self, area: Handle) -> Result<()> {
        self.writable(area)?;
        self.edit_view_state(|e| {
            let source = e.value(area.key)?;
            let mut rect = ScreenRect {lo:[source.int(AREA_RECT[0]) as i32,source.int(AREA_RECT[1]) as i32],
                hi:[source.int(AREA_RECT[2]) as i32,source.int(AREA_RECT[3]) as i32]};
            if source.int("winx") == 0 || source.int("winy") == 0 {
                rect = raw_rect(source).ok_or_else(|| ShimError::invalid("area is missing its screen vertices"))?;
                write_rect(e,area.key,AREA_RECT,rect)?;
            }
            layout_regions(e,source.list("regionbase").map(|r|(Key::data(area.owner(),r.old()),r)),rect,source)
        })
    }

    pub fn screen_split_area(&mut self, screen: Handle, area: Handle, axis: usize, factor: f32) -> Result<bool> {
        self.writable(screen)?;
        if area.owner() != screen.old() { return Err(ShimError::value("area is not part of the screen")); }
        let s = self.value(screen)?;
        let a = self.value(area)?;
        let bounds = window_bounds(s.list("areabase").filter_map(raw_rect));
        let rect = self.screen_area_rect(area)?;
        let min = MINIMUM[axis];
        if rect.size(axis) <= 2 * min || a.ptr("global") != 0 { return Ok(false); }
        let border = i32::from(rect.lo[axis] > bounds.lo[axis]) + i32::from(rect.hi[axis] < bounds.hi[axis]);
        let min = (min+border).min(rect.size(axis)/2);
        let split = rect.lo[axis]+((factor*rect.size(axis) as f32).round() as i32).clamp(min,rect.size(axis)-min);
        let (mut a1,mut a2) = (rect,rect);
        a1.hi[axis] = split;
        a2.lo[axis] = split;
        let (old,new) = if factor > 0.5 { (a1,a2) } else { (a2,a1) };
        self.edit(|e| {
            let s = e.value(screen.key)?;
            let original = e.value(area.key)?;
            let copy = copy_area(e,screen.old(),original,screen.key)?;
            let mut grid = Grid::existing(s,screen.old());
            for a in s.list("areabase") {
                let key = Key::data(screen.old(),a.old());
                let r = if key == area.key { old } else { raw_rect(a).ok_or_else(|| ShimError::invalid("area has no screen rectangle"))? };
                grid.assign(e,screen.key,key,r)?;
                let r = inset(r,bounds,false);
                write_rect(e,key,AREA_RECT,r)?;
                layout_regions(e,a.list("regionbase").map(|r|(Key::data(screen.old(),r.old()),r)),r,a)?;
            }
            grid.assign(e,screen.key,copy,new)?;
            let rect = inset(new,bounds,false);
            write_rect(e,copy,AREA_RECT,rect)?;
            let copied = copied_regions(e,copy,original)?;
            layout_regions(e,copied,rect,original)?;
            grid.remove_unused(e,screen.key)
        })?;
        Ok(true)
    }

    pub fn screen_area_neighbors(&self, screen: Handle, p: [i32;2]) -> Result<Option<[Handle;2]>> {
        let areas = self.collection_items(screen,"areas")?;
        let rects = areas.iter().map(|&a| self.screen_area_rect(a)).collect::<Result<Vec<_>>>()?;
        let mut best = None;
        for (i,a) in rects.iter().enumerate() {
            for (j,b) in rects.iter().enumerate().skip(i+1) {
                for axis in 0..2 {
                    if !a.intersects_seam(*b,axis) || p[1-axis] < a.lo[1-axis].max(b.lo[1-axis]) || p[1-axis] > a.hi[1-axis].min(b.hi[1-axis]) { continue; }
                    let s = if a.hi[axis] == b.lo[axis] { a.hi[axis] } else { a.lo[axis] };
                    let d = p[axis].abs_diff(s);
                    if d <= 4 && best.as_ref().is_none_or(|(old,_)| d < *old) { best = Some((d,[areas[i],areas[j]])); }
                }
            }
        }
        Ok(best.map(|(_,pair)|pair))
    }

    pub fn screen_swap_areas(&mut self, a: Handle, b: Handle) -> Result<()> {
        self.writable(a)?;
        self.writable(b)?;
        if a == b || a.owner() != b.owner() { return Err(ShimError::value("swap needs two areas of one screen")); }
        self.edit_view_state(|e| {
            let av = e.value(a.key)?;
            let bv = e.value(b.key)?;
            for (dest,src) in [(a,bv),(b,av)] {
                for list in ["spacedata","regionbase"] {
                    e.ptr(dest.key,&format!("{list}.first"),src.ptr(&format!("{list}.first")))?;
                    e.ptr(dest.key,&format!("{list}.last"),src.ptr(&format!("{list}.last")))?;
                }
                e.int(dest.key,"spacetype",src.int("spacetype"))?;
                let v = e.value(dest.key)?;
                let rect = if v.int("winx") > 0 { ScreenRect {lo:[v.int(AREA_RECT[0]) as i32,v.int(AREA_RECT[1]) as i32],hi:[v.int(AREA_RECT[2]) as i32,v.int(AREA_RECT[3]) as i32]} }
                    else { raw_rect(v).ok_or_else(|| ShimError::invalid("area has no screen rectangle"))? };
                e.floats(dest.key,"quadview_ratio",&src.floats::<2>("quadview_ratio"))?;
                layout_regions(e,src.list("regionbase").map(|r|(Key::data(dest.owner(),r.old()),r)),rect,src)?;
            }
            Ok(())
        })
    }

    pub fn screen_join_areas(&mut self, screen: Handle, keep: Handle, remove: Handle) -> Result<bool> {
        self.writable(screen)?;
        if keep.owner() != screen.old() || remove.owner() != screen.old() { return Err(ShimError::value("join needs areas of the same screen")); }
        let a = self.screen_area_rect(keep)?;
        let b = self.screen_area_rect(remove)?;
        let Some(axis) = (0..2).find(|&i| a.intersects_seam(b,i)) else { return Ok(false); };
        let orth = 1-axis;
        let mut result = a;
        result.lo[axis] = a.lo[axis].min(b.lo[axis]);
        result.hi[axis] = a.hi[axis].max(b.hi[axis]);
        result.lo[orth] = a.lo[orth].max(b.lo[orth]);
        result.hi[orth] = a.hi[orth].min(b.hi[orth]);
        self.edit(|e| {
            let s = e.value(screen.key)?;
            let bounds = window_bounds(s.list("areabase").filter_map(raw_rect));
            let mut grid = Grid::existing(s,screen.old());
            for a in s.list("areabase") {
                if a.old() == remove.old() { continue; }
                let key = Key::data(screen.old(),a.old());
                let rect = if a.old() == keep.old() { result } else { raw_rect(a).ok_or_else(|| ShimError::invalid("area has no screen rectangle"))? };
                grid.assign(e,screen.key,key,rect)?;
            }
            let mut count = s.list("areabase").count()-1;
            for (handle,old) in [(keep,a),(remove,b)] {
                let original = e.value(handle.key)?;
                for low in [true,false] {
                    let mut remainder = old;
                    if low { remainder.hi[orth] = result.lo[orth]; } else { remainder.lo[orth] = result.hi[orth]; }
                    if remainder.size(orth) <= 0 { continue; }
                    let copy = copy_area(e,screen.old(),original,screen.key)?;
                    grid.assign(e,screen.key,copy,remainder)?;
                    let display = inset(remainder,bounds,false);
                    write_rect(e,copy,AREA_RECT,display)?;
                    let regions = copied_regions(e,copy,original)?;
                    layout_regions(e,regions,display,original)?;
                    count += 1;
                }
            }
            e.unlink(screen.key,"areabase",remove.key)?;
            e.delete(remove.key)?;
            e.ptr(screen.key,"active_region",0)?;
            let display = inset(result,bounds,count==1);
            write_rect(e,keep.key,AREA_RECT,display)?;
            let original = e.value(keep.key)?;
            layout_regions(e,original.list("regionbase").map(|r|(Key::data(screen.old(),r.old()),r)),display,original)?;
            grid.remove_unused(e,screen.key)
        })?;
        Ok(true)
    }

    pub fn screen_close_area(&mut self, screen: Handle, area: Handle) -> Result<bool> {
        let rect = self.screen_area_rect(area)?;
        let mut best = None;
        for other in self.collection_items(screen,"areas")? {
            if other == area || self.value(other)?.ptr("global") != 0 { continue; }
            let r = self.screen_area_rect(other)?;
            if let Some(i) = (0..2).find(|&i| rect.intersects_seam(r,i)) {
                let (x,y) = (rect.size(1-i),r.size(1-i));
                let score = x.min(y) as f32 / x.max(y) as f32;
                if best.is_none_or(|(s,_)| score > s) { best = Some((score,other)); }
            }
        }
        match best { Some((_,neighbor)) => self.screen_join_areas(screen,neighbor,area), None => Ok(false) }
    }

    pub fn screen_move_edge(&mut self, screen: Handle, at: [i32;2], delta: i32, snap: bool) -> Result<bool> {
        let Some([a,b]) = self.screen_area_neighbors(screen,at)? else { return Ok(false); };
        let (a,b) = (self.screen_area_rect(a)?,self.screen_area_rect(b)?);
        let axis = usize::from(!a.intersects_seam(b,0));
        let ortho = 1-axis;
        let seam = if a.hi[axis] == b.lo[axis] { a.hi[axis] } else { b.hi[axis] };
        let source = self.value(screen)?;
        let mut lo = a.lo[ortho].min(b.lo[ortho]);
        let mut hi = a.hi[ortho].max(b.hi[ortho]);
        let area_rows: Vec<_> = source.list("areabase").filter_map(|a| Some((a.old(),raw_rect(a)?))).collect();
        let bounds = window_bounds(area_rows.iter().map(|&(_,r)|r));
        loop {
            let old = (lo,hi);
            for &(_,r) in &area_rows {
                if (r.lo[axis] == seam || r.hi[axis] == seam) && r.hi[ortho] >= lo && r.lo[ortho] <= hi {
                    lo = lo.min(r.lo[ortho]); hi = hi.max(r.hi[ortho]);
                }
            }
            if old == (lo,hi) { break; }
        }
        let connected = |r: ScreenRect| r.lo[ortho] >= lo && r.hi[ortho] <= hi;
        let mut limits = [i32::MIN,i32::MAX];
        for &(_,r) in &area_rows {
            if !connected(r) { continue; }
            if r.lo[axis] == seam { limits[1] = limits[1].min(r.hi[axis]-MINIMUM[axis]); }
            if r.hi[axis] == seam { limits[0] = limits[0].max(r.lo[axis]+MINIMUM[axis]); }
        }
        if limits[0] > limits[1] { return Ok(false); }
        let mut dest = seam.saturating_add(delta).clamp(limits[0],limits[1]);
        if snap {
            let lo = limits[0]-MINIMUM[axis]; let hi = limits[1]+MINIMUM[axis];
            let snap = (0..=12).map(|n| lo + ((hi-lo) as f32*n as f32/12.).round() as i32)
                .chain(source.list("vertbase").map(|v|point(v)[axis]).filter(|&p|p!=seam))
                .filter(|p| (limits[0]..=limits[1]).contains(p)).min_by_key(|&p|p.abs_diff(dest));
            if let Some(snap) = snap { dest = snap; }
        }
        if dest == seam { return Ok(true); }
        self.edit_view_state(|e| {
            let screen_value = e.value(screen.key)?;
            for v in screen_value.list("vertbase") {
                let p = point(v);
                if p[axis] == seam && (lo..=hi).contains(&p[ortho]) {
                    e.int(Key::data(screen.old(),v.old()),if axis==0 {"vec.x"} else {"vec.y"},i64::from(dest))?;
                }
            }
            for &(old,mut r) in &area_rows {
                if !connected(r) { continue; }
                if r.lo[axis] != seam && r.hi[axis] != seam { continue; }
                if r.lo[axis] == seam { r.lo[axis] = dest; }
                if r.hi[axis] == seam { r.hi[axis] = dest; }
                let r = inset(r,bounds,false);
                let key = Key::data(screen.old(),old);
                write_rect(e,key,AREA_RECT,r)?;
                let area=e.value(key)?;
                layout_regions(e,area.list("regionbase").map(|r|(Key::data(screen.old(),r.old()),r)),r,area)?;
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn screen_merge_edge(&mut self,screen:Handle,at:[i32;2])->Result<bool> {
        self.writable(screen)?;
        let source=self.value(screen)?;
        let bounds=window_bounds(source.list("areabase").filter_map(raw_rect));
        let edges=source.list("edgebase").filter_map(|edge|Some([
            point(edge.follow("v1")?),point(edge.follow("v2")?),
        ])).collect::<Vec<_>>();
        let Some((axis,seam,mut lo,mut hi))=edges.iter().find_map(|&[a,b]| {
            let axis=usize::from(a[0]!=b[0]);
            let orth=1-axis;
            let (lo,hi)=(a[orth].min(b[orth]),a[orth].max(b[orth]));
            (a[axis]==b[axis] && a[axis]>bounds.lo[axis] && a[axis]<bounds.hi[axis] &&
                a[axis].abs_diff(at[axis])<=4 && (lo..=hi).contains(&at[orth]))
                .then_some((axis,a[axis],lo,hi))
        }) else {return Ok(false);};
        let orth=1-axis;
        loop {
            let prior=(lo,hi);
            for &[a,b] in &edges {
                if a[axis]!=seam || b[axis]!=seam {continue;}
                let (start,end)=(a[orth].min(b[orth]),a[orth].max(b[orth]));
                if start<=hi && end>=lo {lo=lo.min(start);hi=hi.max(end);}
            }
            if prior==(lo,hi) {break;}
        }
        const ALIGN:u32=7;
        let extend=edges.iter().any(|&[a,b]| {
            a[axis]==b[axis] && a[axis]!=seam && a[axis].abs_diff(seam)<ALIGN
                && ((lo..=hi).contains(&a[orth]) || (lo..=hi).contains(&b[orth]))
        });
        if !extend {return Ok(false);}
        self.edit(|e|{
            let s=e.value(screen.key)?;
            let mut grid=Grid::existing(s,screen.old());
            let single=s.list("areabase").count()==1;
            for area in s.list("areabase") {
                let Some(mut rect)=raw_rect(area) else {return Err(ShimError::invalid("area has no screen rectangle"));};
                let original=rect;
                for side in [&mut rect.lo,&mut rect.hi] {
                    if side[axis].abs_diff(seam)<ALIGN {side[axis]=seam;}
                }
                if rect.size(axis)<=0 {return Err(ShimError::invalid("aligned screen edge collapses an area"));}
                let key=Key::data(screen.old(),area.old());
                grid.assign(e,screen.key,key,rect)?;
                if rect!=original {
                    let display=inset(rect,bounds,single);
                    write_rect(e,key,AREA_RECT,display)?;
                    layout_regions(e,area.list("regionbase").map(|r|(Key::data(screen.old(),r.old()),r)),display,area)?;
                }
            }
            grid.remove_unused(e,screen.key)
        })?;
        Ok(true)
    }

    pub fn screen_quad_resize(&mut self,area:Handle,at:[i32;2],snap:bool)->Result<bool> {
        self.writable(area)?;
        let source=self.value(area)?;
        let regions=source.list("regionbase").filter(|r|r.int("alignment")==8).map(|r|ScreenRect {
            lo:[r.int(REGION_RECT[0]) as i32,r.int(REGION_RECT[1]) as i32],
            hi:[r.int(REGION_RECT[2]) as i32,r.int(REGION_RECT[3]) as i32],
        });
        let bounds=window_bounds(regions);
        if (0..2).any(|i|bounds.hi[i]<=bounds.lo[i]) {return Ok(false);}
        let ratio=std::array::from_fn::<_,2,_>(|i| {
            let p=(at[i]-bounds.lo[i]) as f32/(bounds.size(i)+1) as f32;
            let p=if snap {(p*12.).round()/12.}else{p};
            p.clamp([0.1,0.2][i],[0.9,0.8][i])
        });
        self.edit_view_state(|e| {
            let a=e.value(area.key)?;
            let rect=ScreenRect { lo:[a.int(AREA_RECT[0]) as i32,a.int(AREA_RECT[1]) as i32],
                hi:[a.int(AREA_RECT[2]) as i32,a.int(AREA_RECT[3]) as i32] };
            e.floats(area.key,"quadview_ratio",&ratio)?;
            layout_regions_aligned(e,a.list("regionbase").map(|r|(Key::data(area.owner(),r.old()),r,r.int("alignment"))),rect,ratio)
        })?;
        Ok(true)
    }

    pub fn screen_quad_view(&mut self, area:Handle, region:Handle, axes:&[(i64,[f32;4]);3]) -> Result<bool> {
        self.writable(area)?;
        let current=self.value(region)?;
        if current.int("regiontype")!=0 || region.owner()!=area.owner()
            || current.follow("regiondata").is_none_or(|v|v.ty()!="RegionView3D")
        {return Ok(false);}
        let exit=current.int("alignment")==8;
        if !exit && current.ptr("next")!=0 {return Ok(false);}
        self.edit_view_state(|e|{
            let a=e.value(area.key)?;
            let r=e.value(region.key)?;
            let view=r.follow("regiondata").ok_or_else(||ShimError::missing("quad view region data"))?;
            let owner=area.owner();
            let mut next=Vec::new();
            let rect=if a.int("winx")==0 || a.int("winy")==0 {
                raw_rect(a).ok_or_else(|| ShimError::invalid("area is missing its screen vertices"))?
            } else {
                ScreenRect { lo:[a.int(AREA_RECT[0]) as i32,a.int(AREA_RECT[1]) as i32],
                    hi:[a.int(AREA_RECT[2]) as i32,a.int(AREA_RECT[3]) as i32] }
            };
            if exit {
                let keep_region=a.list("regionbase").filter(|r|r.int("alignment")==8)
                    .find(|r|r.follow("regiondata").is_some_and(|v|v.int("viewlock")==0)).unwrap_or(r);
                let keep_view=keep_region.follow("regiondata").ok_or_else(||ShimError::missing("quad user view"))?;
                let keep=Key::data(owner,keep_view.old());
                let mut locks=128;
                for item in a.list("regionbase") {
                    let key=Key::data(owner,item.old());
                    let align=item.int("alignment");
                    if align!=8 {
                        next.push((key,item,align));continue;
                    }
                    if let Some(rv)=item.follow("regiondata") {
                        locks|=rv.int("viewlock");
                        let key=Key::data(owner,rv.old());
                        if key!=keep {
                            if let Some(copy)=rv.follow("localvd") {e.delete(Key::data(owner,copy.old()))?;}
                            e.delete(key)?;
                        }
                    }
                    if key==region.key {
                        e.int(key,"alignment",0)?;
                        e.ptr(key,"regiondata",keep.old)?;
                        next.push((key,keep_region,0));
                    } else {
                        e.unlink(area.key,"regionbase",key)?;
                        e.delete(key)?;
                    }
                }
                e.int(keep,"viewlock_quad",locks)?;
                e.int(keep,"viewlock",0)?;
                e.int(keep,"rflag",keep_view.int("rflag")|16)?;
                free_optional(e,keep,keep_view,&["viewmat","viewinv","winmat","persmat","persinv"])?;
            } else {
                for item in a.list("regionbase") {
                    let key=Key::data(owner,item.old());
                    next.push((key,item,if key==region.key {8}else{item.int("alignment")}));
                }
                e.int(region.key,"alignment",8)?;
                let mut views=[Key::data(owner,view.old());4];
                for dst in &mut views[1..] {
                    let rcopy=clone_record(e,region.key,"ARegion",owner)?;
                    free_optional(e,rcopy,r,&["next","prev","runtime","panels","panels_category_active","ui_lists","ui_previews","view_states","textbox_states","v2d.tab_offset","v2d.smooth","v2d.smooth_timer"])?;
                    let data=clone_record(e,Key::data(owner,view.old()),"RegionView3D",owner)?;
                    free_optional(e,data,view,&["localvd","clipbb","render_engine","sms","smooth_timer","viewmat","viewinv","winmat","persmat","persinv"])?;
                    if let Some(local)=view.follow("localvd") {
                        let copy=clone_record(e,Key::data(owner,local.old()),"RegionView3D",owner)?;
                        free_optional(e,copy,local,&["localvd","clipbb","render_engine","sms","smooth_timer"])?;
                        e.ptr(data,"localvd",copy.old)?;
                    }
                    e.ptr(rcopy,"regiondata",data.old)?;
                    e.push(area.key,"regionbase",rcopy)?;
                    next.push((rcopy,r,8));
                    *dst=data;
                }
                let locks=view.int("viewlock_quad");
                let lock=if locks&128!=0 {locks&127}else{1};
                for (key,(axis,q)) in views.into_iter().zip(axes) {
                    e.int(key,"viewlock",lock)?;
                    e.int(key,"view",*axis)?;
                    e.int(key,"view_axis_roll",0)?;
                    e.int(key,"persp",0)?;
                    e.floats(key,"viewquat",q)?;
                }
            }
            layout_regions_aligned(e,next,rect,a.floats("quadview_ratio"))
        })?;
        Ok(true)
    }

    pub fn screen_local_view(&mut self, area:Handle, space:Handle, layer:Handle, members:&[Handle], restore:bool) -> Result<bool> {
        self.writable(area)?;
        let owner=area.owner();
        let record=self.value(space)?;
        let active=record.int("local_view_uid") as u16;
        if active==0 && members.is_empty() {return Ok(false);}
        let used=self.document().ids("SR").flat_map(|screen|screen.list("areabase"))
            .flat_map(|a|a.list("spacedata")).filter(|v|v.ty()=="View3D")
            .fold(0_u16,|bits,v|bits|v.int("local_view_uid") as u16);
        let bit=if active!=0 {active}else{
            let Some(bit)=(0..u16::BITS).map(|i|1_u16<<i).find(|b|used&b==0) else {return Ok(false);};
            bit
        };
        let chosen: BTreeSet<_>=members.iter().map(|h|h.old()).collect();
        self.edit(|e|{
            let area=e.value(area.key)?;
            let old=e.value(space.key)?;
            if active==0 {
                let copy=clone_record(e,space.key,"View3D",owner)?;
                free_optional(e,copy,old,&["next","prev","regionbase","localvd","runtime"])?;
                e.ptr(space.key,"localvd",copy.old)?;
            } else if let Some(copy)=old.follow("localvd") {
                e.ptr(space.key,"camera",copy.ptr("camera"))?;
                e.ptr(space.key,"localvd",0)?;
                e.delete(Key::data(owner,copy.old()))?;
            }
            e.int(space.key,"local_view_uid",if active==0 {i64::from(bit)}else{0})?;
            for region in area.list("regionbase").filter(|r|r.int("regiontype")==0) {
                let Some(view)=region.follow("regiondata").filter(|v|v.ty()=="RegionView3D") else {continue;};
                let key=Key::data(owner,view.old());
                if active==0 {
                    let copy=clone_record(e,key,"RegionView3D",owner)?;
                    free_optional(e,copy,view,&["localvd","clipbb","render_engine","sms","smooth_timer"])?;
                    e.ptr(key,"localvd",copy.old)?;
                } else if let Some(copy)=view.follow("localvd") {
                    if restore {
                        for field in ["view","view_axis_roll","persp","rflag"] {e.int(key,field,copy.int(field))?;}
                        for field in ["camzoom","camdx","camdy","camroll","dist"] {e.floats(key,field,&[copy.float(field)])?;}
                        e.floats(key,"ofs",&copy.floats::<3>("ofs"))?;
                        e.floats(key,"viewquat",&copy.floats::<4>("viewquat"))?;
                        free_optional(e,key,view,&["viewmat","viewinv","winmat","persmat","persinv"])?;
                    }
                    e.ptr(key,"localvd",0)?;
                    e.delete(Key::data(owner,copy.old()))?;
                }
            }
            for base in e.value(layer.key)?.list("object_bases") {
                let old=base.int("local_view_bits") as u16;
                let value=if active==0 && chosen.contains(&base.ptr("object")) {old|bit}else{old&!bit};
                if old!=value {e.int(Key::data(layer.owner(),base.old()),"local_view_bits",i64::from(value))?;}
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn screen_remove_local_members(&mut self, layer:Handle, bit:u16, members:&[Handle]) -> Result<(bool,bool)> {
        let chosen: BTreeSet<_>=members.iter().map(|h|h.old()).collect();
        self.writable(layer)?;
        self.edit(|e|{
            let mut changed=false;
            let mut remaining=false;
            let view=e.value(layer.key)?;
            for base in view.list("object_bases") {
                let old=base.int("local_view_bits") as u16;
                if old&bit==0 {continue;}
                if chosen.contains(&base.ptr("object")) {
                    let key=Key::data(layer.owner(),base.old());
                    e.int(key,"local_view_bits",i64::from(old&!bit))?;
                    e.int(key,"flag",base.int("flag")&!1)?;
                    if view.ptr("basact")==base.old() {e.ptr(layer.key,"basact",0)?;}
                    changed=true;
                } else {remaining=true;}
            }
            Ok((changed,remaining))
        })
    }

    pub fn screen_full_area(&mut self,window:Handle,area:Option<Handle>,mode:i64,restore:bool)->Result<bool> {
        let w=self.value(window)?;
        let Some(hook)=w.follow("workspace_hook") else {return Ok(false);};
        let Some(ws)=hook.follow("active") else {return Ok(false);};
        let Some(layout)=hook.follow("act_layout") else {return Ok(false);};
        let Some(screen)=layout.follow("screen").filter(|s|s.int("temp")==0) else {return Ok(false);};
        let state=screen.int("state");
        let full=screen.list("areabase").find(|a|a.ptr("full")!=0);
        if let Some(full)=full {
            if state!=mode&&!restore {return Ok(false);}
            let Some(previous)=full.follow("full") else {return Ok(false);};
            let Some(original)=previous.list("areabase").find(|a|a.ptr("full")!=0) else {return Ok(false);};
            let Some(base)=ws.list("layouts").find(|l|l.ptr("screen")==previous.old()) else {return Ok(false);};
            let (ws,layout,overlay,source,base,dest)=(Key::id(ws.old()),layout.old(),screen.old(),full.old(),base.old(),original.old());
            let prior=previous.old();
            let (overlay_handle,prior_handle)=(self.handle(Key::id(overlay))?,self.handle(Key::id(prior))?);
            self.edit(|e|{
                let source=e.value(Key::data(overlay,source))?;
                let target=Key::data(prior,dest);
                let original=e.value(target)?;
                let display=ScreenRect {lo:[original.int(AREA_RECT[0]) as i32,original.int(AREA_RECT[1]) as i32],
                    hi:[original.int(AREA_RECT[2]) as i32,original.int(AREA_RECT[3]) as i32]};
                remove_editor_data(e,original,prior)?;
                copy_editor_data(e,overlay,source,target)?;
                e.int(target,"spacetype",source.int("spacetype"))?;
                e.floats(target,"quadview_ratio",&source.floats::<2>("quadview_ratio"))?;
                e.ptr(target,"full",0)?;
                e.int(Key::id(prior),"state",0)?;
                select_layout(e,window,ws,base,prior)?;
                let regions=copied_regions(e,target,source)?;
                if state==2 {
                    for &(key,r) in &regions {e.int(key,"flag",r.int("flagfullscreen"))?;}
                    for glob in e.value(window.key)?.list("global_areas.areabase").filter_map(|a|a.follow("global")) {
                        e.int(Key::data(window.owner(),glob.old()),"flag",glob.int("flag")&!1)?;
                    }
                    if let Some(space)=source.list("spacedata").next() {
                        let flag=e.value(Key::id(overlay))?.int("fullscreen_flag");
                        let head=read_link(e,target,"spacedata.first")?;
                        let key=Key::data(prior,head);
                        if space.field("gizmo_flag").is_some() {
                            e.int(key,"gizmo_flag",if flag&1!=0 {space.int("gizmo_flag")&!2}else{space.int("gizmo_flag")|2})?;
                        }
                        if space.ty()=="View3D" {
                            let old=space.int("overlay.flag");
                            let new=if flag&2!=0 {old&!(1<<5)}else{old|(1<<5)};
                            e.int(key,"overlay.flag",if flag&4!=0 {new|(1<<11)}else{new&!(1<<11)})?;
                        }
                    }
                } else {layout_regions(e,regions,display,source)?;}
                e.ptr(Key::id(prior),"active_region",0)?;
                let layout=Key::data(ws.old,layout);
                e.unlink(ws,"layouts",layout)?;
                e.delete(layout)?;
                e.delete(Key::id(overlay))
            })?;
            let playing=self.screen_playback(overlay_handle);
            self.screen_set_playback(overlay_handle,None);
            if playing.is_some() {self.screen_set_playback(prior_handle,playing);}
            if state==2 {let area=self.handle(Key::data(prior,dest))?;self.screen_arrange_regions(area)?;}
            return Ok(true);
        }
        if restore||state!=0 {return Ok(false);}
        let Some(first)=screen.list("areabase").next() else {return Ok(false);};
        if mode==1 && screen.list("areabase").nth(1).is_none() {return Ok(false);}
        let source=if let Some(area)=area {
            if area.owner()!=screen.old() || self.value(area)?.ptr("global")!=0 {return Ok(false);}
            area.old()
        }else{first.old()};
        let rect=window_bounds(screen.list("areabase").filter_map(raw_rect));
        let name=unique_name(self.document(),Kind::Screen,&format!("{}-nonnormal",screen.id_name()))?;
        let (prior,ws)=(Key::id(screen.old()),Key::id(ws.old()));
        let old_handle=self.handle(prior)?;
        let (next,dst)=self.edit(|e|{
            let input=e.value(prior)?;
            let area=e.value(Key::data(prior.old,source))?;
            let next=e.add_id(Kind::Screen,&name)?;
            e.int(next,"state",mode)?;
            e.int(prior,"state",mode)?;
            for field in ["flag","redraws_flag"] {e.int(next,field,input.int(field))?;}
            let dst=copy_area(e,prior.old,area,next)?;
            Grid::empty().assign(e,next,dst,rect)?;
            write_rect(e,dst,AREA_RECT,rect)?;
            e.ptr(Key::data(prior.old,source),"full",prior.old)?;
            e.ptr(dst,"full",prior.old)?;
            let regions=copied_regions(e,dst,area)?;
            if mode==2 {
                for &(r,original) in &regions {
                    let flag=original.int("flag");
                    e.int(r,"flagfullscreen",flag)?;
                    if matches!(original.int("regiontype"),1|4|5|9|10|11|12|14) {e.int(r,"flag",flag|1)?;}
                }
                for glob in e.value(window.key)?.list("global_areas.areabase").filter_map(|a|a.follow("global")) {
                    e.int(Key::data(window.owner(),glob.old()),"flag",glob.int("flag")|1)?;
                }
                if let Some(space)=area.list("spacedata").next() {
                    let head=read_link(e,dst,"spacedata.first")?;
                    let key=Key::data(next.old,head);
                    let mut restore_flags=0;
                    if space.field("gizmo_flag").is_some() {
                        let orig=space.int("gizmo_flag");
                        if orig&2==0 {restore_flags|=1;}
                        e.int(key,"gizmo_flag",orig|2)?;
                    }
                    if space.ty()=="View3D" {
                        let old=space.int("overlay.flag");
                        if old&(1<<5)==0 {restore_flags|=2;}
                        if old&(1<<11)!=0 {restore_flags|=4;}
                        e.int(key,"overlay.flag",(old|(1<<5))&!(1<<11))?;
                    }
                    e.int(next,"fullscreen_flag",restore_flags)?;
                }
            } else {layout_regions(e,regions,rect,area)?;}
            let layout=e.add(ws.old,"WorkSpaceLayout",1)?;
            e.string(layout,"name",&name)?;
            e.ptr(layout,"screen",next.old)?;
            e.push(ws,"layouts",layout)?;
            select_layout(e,window,ws,layout.old,next.old)?;
            Ok((next,dst))
        })?;
        let playing=self.screen_playback(old_handle);
        self.screen_set_playback(old_handle,None);
        if playing.is_some() {let next=self.handle(next)?;self.screen_set_playback(next,playing);}
        if mode==2 {let dst=self.handle(dst)?;self.screen_arrange_regions(dst)?;}
        Ok(true)
    }

    pub fn screen_change_layout(&mut self, window:Handle, direction:i32, delete:bool)->Result<bool> {
        let w=self.value(window)?;
        let Some(hook)=w.follow("workspace_hook") else {return Ok(false);};
        let Some(ws)=hook.follow("active") else {return Ok(false);};
        let Some(old)=hook.follow("act_layout") else {return Ok(false);};
        let Some(screen)=old.follow("screen") else {return Ok(false);};
        if screen.int("temp")!=0 || screen.int("state")!=0 {return Ok(false);}
        let all=ws.list("layouts").collect::<Vec<_>>();
        let Some(pos)=all.iter().position(|v|v.old()==old.old()) else {return Ok(false);};
        let new=if delete {
            all[..pos].iter().rev().chain(&all[pos+1..]).copied().find(|&l|selectable_layout(l))
        }else if direction<0 {
            all[..pos].iter().rev().chain(all[pos+1..].iter().rev()).copied().find(|&l|selectable_layout(l))
        }else{
            all[pos+1..].iter().chain(&all[..pos]).copied().find(|&l|selectable_layout(l))
        };
        let Some(new)=new else {return Ok(false);};
        let (ws,old,screen,new,new_screen)=(Key::id(ws.old()),old.old(),screen.old(),new.old(),new.ptr("screen"));
        if delete {
            self.edit(|e|{
                select_layout(e,window,ws,new,new_screen)?;
                let previous=Key::data(ws.old,old);
                for relation in e.value(ws)?.list("hook_layout_relations").filter(|r|r.ptr("value")==old) {
                    let relation=Key::data(ws.old,relation.old());
                    e.ptr(relation,"value",new)?;
                }
                e.unlink(ws,"layouts",previous)?;
                e.delete(previous)?;
                e.delete(Key::id(screen))
            })?;
        }else{
            self.edit_view_state(|e|select_layout(e,window,ws,new,new_screen))?;
        }
        Ok(true)
    }

    pub fn screen_new_layout(&mut self,window:Handle)->Result<bool> {
        let w=self.value(window)?;
        let Some(hook)=w.follow("workspace_hook") else {return Ok(false);};
        let Some(ws)=hook.follow("active") else {return Ok(false);};
        let Some(layout)=hook.follow("act_layout") else {return Ok(false);};
        let Some(old)=layout.follow("screen") else {return Ok(false);};
        let name=unique_name(self.document(),Kind::Screen,old.id_name())?;
        let (ws,old)=(Key::id(ws.old()),Key::id(old.old()));
        self.edit(|e|{
            let input=e.value(old)?;
            let s=e.add_id(Kind::Screen,&name)?;
            for field in ["flag","redraws_flag"] {e.int(s,field,input.int(field))?;}
            let mut grid=Grid::empty();
            for a in input.list("areabase") {
                let Some(rect)=raw_rect(a) else {continue;};
                let copy=copy_area(e,old.old,a,s)?;
                grid.assign(e,s,copy,rect)?;
            }
            let layout=e.add(ws.old,"WorkSpaceLayout",1)?;
            e.string(layout,"name",&name)?;
            e.ptr(layout,"screen",s.old)?;
            e.push(ws,"layouts",layout)?;
            select_layout(e,window,ws,layout.old,s.old)
        })?;
        Ok(true)
    }

    pub fn screen_activate_workspace(&mut self, window: Handle, ws: Handle) -> Result<bool> {
        let w = self.value(window)?;
        let workspace = self.value(ws)?;
        if workspace.ty() != "WorkSpace" { return Err(ShimError::value("expected WorkSpace")); }
        let hook = w.follow("workspace_hook").ok_or_else(|| ShimError::missing("window workspace hook"))?;
        if hook.ptr("active") == ws.old() { return Ok(false); }
        let relation = workspace.list("hook_layout_relations").find(|rel| rel.ptr("parent") == hook.old() || rel.int("parentid") == w.int("winid"));
        let target = relation.and_then(|rel| rel.follow("value")).or_else(|| workspace.list("layouts").next());
        let Some(layout) = target else { return Ok(false); };
        let Some(screen) = layout.follow("screen") else { return Ok(false); };
        let (layout,screen) = (layout.old(),screen.old());
        let next_scene = workspace.follow("pin_scene").filter(|_|workspace.int("flags") & 4 != 0).map(|s|s.old());
        let next_scene = next_scene.map(|old| self.handle(Key::id(old))).transpose()?;
        self.edit_view_state(|e| select_layout(e,window,ws.key,layout,screen))?;
        if let Some(scene) = next_scene { self.activate_scene(scene)?; }
        Ok(true)
    }

    pub fn screen_remove_workspaces(&mut self, remove: &[Handle], fallback: Handle) -> Result<()> {
        self.writable(fallback)?;
        let mut discarded = BTreeSet::new();
        let mut kept = BTreeSet::new();
        for ws in self.items(Kind::WorkSpace) {
            let screens = self.value(ws)?.list("layouts").filter_map(|l| l.follow("screen")).map(|s| s.old());
            if remove.contains(&ws) {
                self.writable(ws)?;
                discarded.extend(screens);
            } else { kept.extend(screens); }
        }
        let windows: Vec<_> = self.document().ids("WM").flat_map(|wm| {
            wm.list("windows").map(move |win| Key::data(wm.old(),win.old()))
        }).filter_map(|key| self.handle(key).ok()).collect();
        for win in windows {
            if self.screen_workspace(Some(win)).is_some_and(|ws| remove.contains(&ws)) {
                self.screen_activate_workspace(win,fallback)?;
            }
            if self.screen_workspace(Some(win)).is_some_and(|ws| remove.contains(&ws)) {
                return Err(ShimError::invalid("replacement workspace has no screen layout"));
            }
            if let Some(s) = self.screen_active(Some(win)) { kept.insert(s.old()); }
        }
        self.edit(|e| {
            for ws in remove { e.delete(ws.key)?; }
            for old in discarded.difference(&kept) { e.delete(Key::id(*old))?; }
            Ok(())
        })
    }

    pub fn screen_duplicate_workspace(&mut self, ws: Handle) -> Result<Handle> {
        let original = self.value(ws)?;
        let name = unique_name(self.document(),Kind::WorkSpace,original.id_name())?;
        let key = self.edit(|e| {
            let original = e.value(ws.key)?;
            let copy = e.add_id(Kind::WorkSpace,&name)?;
            e.int(copy,"flags",original.int("flags"))?;
            e.int(copy,"object_mode",original.int("object_mode"))?;
            e.ptr(copy,"pin_scene",original.ptr("pin_scene"))?;
            let order = e.file.ids("WS").map(|w|w.int("order")).max().unwrap_or(0);
            e.int(copy,"order",order+1)?;
            for layout in original.list("layouts") {
                let Some(screen) = layout.follow("screen") else { continue; };
                let sname = unique_name(e.file,Kind::Screen,screen.id_name())?;
                let s = e.add_id(Kind::Screen,&sname)?;
                let mut grid = Grid::empty();
                for area in screen.list("areabase") {
                    let Some(rect) = raw_rect(area) else { continue; };
                    let dst = copy_area(e,screen.old(),area,s)?;
                    grid.assign(e,s,dst,rect)?;
                }
                let dst = e.add(copy.owner,"WorkSpaceLayout",1)?;
                e.string(dst,"name",layout.string("name"))?;
                e.ptr(dst,"screen",s.old)?;
                e.push(copy,"layouts",dst)?;
            }
            Ok(copy)
        })?;
        self.handle(key)
    }
}
