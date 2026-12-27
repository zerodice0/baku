use super::*;
use std::{cmp::Ordering, fs, path::{Path, PathBuf}, time::SystemTime};
#[path = "browser_assets.rs"]
mod assets;

fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    let h = t.member("space_data").or_else(|| t.area_space(e).map(|(_, h)| h))?;
    (e.value(h).ok()?.ty() == "SpaceFile").then_some(h)
}

pub(super) fn active(e: &NativeEngine, t: &Targets, _: &str) -> bool { space(e, t).is_some() }
pub(super) fn browsing(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    space(e,t).is_some_and(|h| e.value(h).is_ok_and(|s| s.int("browse_mode") == 0))
}
pub(super) fn region(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    active(e,t,mode) && t.region.is_some_and(|h| e.value(h).is_ok_and(|r| r.int("regiontype") == 0))
}
pub(super) fn selecting(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    space(e,t).is_some_and(|h| e.value(h).is_ok_and(|s| s.ptr("op") != 0) || e.file_browser_state(h).is_some_and(|s| s.selector.is_some()))
}
pub(super) fn saving(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    browsing(e,t,mode) && space(e,t).and_then(|s| e.file_browser_params(s).ok().flatten())
        .is_some_and(|p| e.value(p).is_ok_and(|p| p.int("flag") & 8192 != 0))
}
pub(super) fn selected(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    browsing(e,t,mode) && space(e,t).and_then(|h| e.file_browser_state(h)).is_some_and(|s| !s.selected.is_empty())
}

pub(super) fn can_delete(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    selected(e,t,mode) || mode.starts_with("EXEC") && e.file_trash_pending()
        || browsing(e,t,mode) && t.member_value("event").and_then(|event|event["entry_name"].as_str()).is_some()
}

struct Editor { space: Handle, params: Handle, assets: bool }

impl Editor {
    fn new(run: &mut Run<'_>, t: &Targets) -> Rna<Self> {
        let space = space(run.engine,t).ok_or_else(|| ShimError::missing("file browser"))?;
        let params = run.engine.ensure_file_browser_params(space)?;
        let assets = run.engine.value(space)?.int("browse_mode") != 0;
        Ok(Self { space, params, assets })
    }
    fn field(&self, key: &str) -> String { if self.assets { format!("base_params.{key}") } else { key.to_owned() } }
    fn int(&self, run: &Run<'_>, key: &str) -> Rna<i64> { Ok(run.engine.value(self.params)?.int(&self.field(key))) }
    fn text(&self, run: &Run<'_>, key: &str) -> Rna<String> { Ok(run.engine.value(self.params)?.string(&self.field(key)).to_owned()) }
    fn set_int(&self, run: &mut Run<'_>, key: &str, n: i64) -> Rna<()> { run.engine.file_browser_edit_fields(self.params,&[],&[(&self.field(key),n)]) }
    fn set_text(&self, run: &mut Run<'_>, key: &str, value: &str) -> Rna<()> { run.engine.file_browser_edit_fields(self.params,&[(&self.field(key),value)],&[]) }
    fn path(&self, run: &Run<'_>) -> Rna<PathBuf> {
        let dir = self.text(run,"dir")?;
        checked_path(run,"list",if dir.is_empty() { "." } else { &dir },false)
    }
    fn navigate(&self, run: &mut Run<'_>, dest: &Path, history: bool) -> Rna<bool> {
        let dest = checked_path(run,"list",&dest.to_string_lossy(),false)?;
        if !dest.is_dir() { return Ok(false); }
        let old = self.path(run)?;
        if dest != old || self.text(run,"dir")?.is_empty() {
            let dir = format!("{}{}",dest.display(), if dest.parent().is_some() { std::path::MAIN_SEPARATOR_STR } else { "" });
            run.engine.file_browser_edit_fields(self.params,&[(&self.field("dir"),&dir)],&[
                (&self.field("active_file"),-1),(&self.field("highlight_file"),-1),(&self.field("sel_first"),-1),(&self.field("sel_last"),-1),(&self.field("rename_flag"),0)])?;
            run.engine.file_browser_edit_fields(self.space,&[],&[("scroll_offset",0)])?;
            let state = run.engine.file_browser_state_mut(self.space);
            if history && dest != old { state.previous.push(old); state.next.clear(); }
            state.selected.clear();
        }
        Ok(true)
    }
    fn entries(&self, run: &Run<'_>) -> Rna<Vec<Entry>> {
        if self.assets {return assets::entries(self,run);}
        let base = self.path(run)?;
        let flags = self.int(run,"flag")?;
        let search=self.text(run,"filter_search")?;
        let search=(!search.is_empty()).then(||format!("*{}*",search.trim_matches('*')));
        let glob = self.text(run,"filter_glob")?;
        let filter = self.int(run,"filter")?;
        let sort = self.int(run,"sort")?;
        let volume_only = run.engine.file_browser_state(self.space).and_then(|s| s.selector) == Some("volume");
        let mut list = Vec::new();
        for item in fs::read_dir(&base).map_err(io)? {
            let item = item.map_err(io)?;
            let name = item.file_name().to_string_lossy().into_owned();
            if flags & 8 != 0 && (name.starts_with('.') || name.ends_with('~')) { continue; }
            if search.as_ref().is_some_and(|p|!glob_match(p.as_bytes(),name.as_bytes(),true)) {continue;}
            let meta = item.metadata().map_err(io)?;
            let is_dir = meta.is_dir() || item.path().is_dir();
            if volume_only && !is_dir && !Path::new(&name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vdb")) { continue; }
            if !is_dir && flags&128!=0 {continue;}
            if flags&256!=0 && filter!=0 {
                let file_type=if is_dir {1<<11} else {
                    let ty=file_type(&name);
                    let operator=glob.split(';').filter(|s|!s.is_empty()).any(|p|glob_match(p.as_bytes(),name.as_bytes(),true));
                    ty | if operator {1<<14} else {0}
                };
                if filter & file_type==0 {continue;}
            }
            list.push(Entry { name, asset_id:None, is_dir, size: meta.len(), modified: meta.modified().ok() });
        }
        list.sort_unstable_by(|a,b| {
            let cmp = match sort {
                2 => extension(&a.name).cmp(&extension(&b.name)),
                3 => b.modified.cmp(&a.modified),
                4 => b.size.cmp(&a.size),
                _ => Ordering::Equal,
            }.then_with(|| natural(&a.name,&b.name));
            b.is_dir.cmp(&a.is_dir).then(if flags & 2048 != 0 { cmp.reverse() } else { cmp })
        });
        if base.parent().is_some() && !self.assets
            && search.as_ref().is_none_or(|p|glob_match(p.as_bytes(),b"..",true)) {
            list.insert(0,Entry { name: "..".into(), asset_id:None, is_dir: true, size: 0, modified: None });
        }
        Ok(list)
    }
    fn apply_selection(&self, run: &mut Run<'_>, list: &[Entry], active: Option<usize>) -> Rna<()> {
        let state = run.engine.file_browser_state_mut(self.space);
        let mut selected = list.iter().enumerate().filter_map(|(i,item)| state.selected.contains(item.key()).then_some(i as i64));
        let first = selected.next().unwrap_or(-1);
        let last = selected.last().unwrap_or(first);
        let active_file = active.map_or(-1, |i| i as i64);
        if self.assets {state.asset_selection_active=active.and_then(|i|list.get(i)).map(|entry|entry.key().to_owned());}
        let file = active.and_then(|i| list.get(i)).filter(|x| !x.is_dir && !self.assets).map(|x| x.name.as_str());
        let field = self.field("file");
        let strings = [(field.as_str(),file.unwrap_or(""))];
        run.engine.file_browser_edit_fields(self.params,&strings,&[
            (&self.field("active_file"),active_file),(&self.field("sel_first"),first),(&self.field("sel_last"),last)])
    }
}

struct Entry { name: String, asset_id:Option<String>, is_dir: bool, size: u64, modified: Option<SystemTime> }
impl Entry {
    fn key(&self)->&str {self.asset_id.as_deref().unwrap_or(&self.name)}
}
fn extension(name: &str) -> Option<&str> { Path::new(name).extension().and_then(|s| s.to_str()) }

use ba_core::dom::{browser_file_type as file_type,browser_natural_cmp as natural};
pub(in crate::native_script_ops) use ba_core::dom::browser_glob_match as glob_match;

pub(super) fn navigate<const MODE: u8>(run: &mut Run<'_>, p: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let editor = Editor::new(run,t)?;
    let current = editor.path(run)?;
    if MODE == 1 || MODE == 2 {
        let state = run.engine.file_browser_state_mut(editor.space);
        let dest = if MODE == 1 { state.previous.pop() } else { state.next.pop() };
        if let Some(dest) = dest {
            if editor.navigate(run,&dest,false)? {
                let state = run.engine.file_browser_state_mut(editor.space);
                if MODE == 1 { state.next.push(current); } else { state.previous.push(current); }
            }
        }
        return Ok(FINISHED);
    }
    let path = match MODE {
        0 => current.parent().unwrap_or(&current).to_owned(),
        3 => {
            let directory = string(p,"dir","")?;
            if directory.is_empty() { return Ok(CANCELLED); }
            PathBuf::from(directory)
        }
        4 => {
            let filename = string(p,"filepath","")?;
            if filename.is_empty() { return Ok(CANCELLED); }
            let full = checked_path(run,"list",filename,false)?;
            if full.is_dir() { full } else {
                let Some(dir) = full.parent() else { return Ok(CANCELLED); };
                if !editor.navigate(run,dir,true)? { return Ok(CANCELLED); }
                editor.set_text(run,"file",&full.file_name().unwrap_or_default().to_string_lossy())?;
                return Ok(FINISHED);
            }
        }
        _ => current,
    };
    Ok(if editor.navigate(run,&path,true)? { FINISHED } else { CANCELLED })
}

pub(in crate::native_script_ops) fn activate_asset_id(run: &mut Run<'_>, space: Handle, id: Handle) -> Rna<()> {
    if run.engine.value(space)?.int("browse_mode") == 0 { return Ok(()); }
    let id = run.engine.value(id)?;
    if id.ptr("id.asset_data") == 0 || id.ptr("id.lib") != 0 { return Ok(()); }
    let name = id.string("id.name");
    let Some((code, name)) = name.get(..2).zip(name.get(2..)) else { return Ok(()); };
    let key = format!("LOCAL/{code}/{name}");
    let params = run.engine.ensure_file_browser_params(space)?;
    let editor = Editor { space, params, assets: true };
    // Asset rows are refreshed synchronously here, so both immediate and
    // deferred requests use the current sorted and filtered listing.
    let entries = editor.entries(run)?;
    if let Some(index) = entries.iter().position(|entry| entry.key() == key) {
        run.engine.file_browser_state_mut(space).selected.insert(key);
        editor.apply_selection(run, &entries, Some(index))?;
        run.touched = true;
    }
    Ok(())
}

pub(super) fn refresh(run: &mut Run<'_>, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let editor = Editor::new(run,t)?;
    let list = editor.entries(run)?;
    let state = run.engine.file_browser_state_mut(editor.space);
    let keys:std::collections::HashSet<_>=list.iter().map(Entry::key).collect();
    state.selected.retain(|f|keys.contains(f.as_str()));
    let active = if editor.assets {state.asset_selection_active.as_deref().and_then(|key|list.iter().position(|e|e.key()==key))}
        else {usize::try_from(editor.int(run,"active_file")?).ok().filter(|i| *i < list.len())};
    editor.apply_selection(run,&list,active)?;
    Ok(FINISHED)
}

pub(super) fn new_directory(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() && flag(k,"confirm",true)? { return Ok(INTERFACE); }
    let editor = Editor::new(run,t)?;
    let dir = editor.path(run)?;
    let name = string(k,"directory","")?;
    let path = if name.is_empty() {
        let mut dest = dir.join("New Folder");
        for n in 1.. {
            if !dest.exists() { break; }
            dest = dir.join(format!("New Folder ({n})"));
        }
        dest
    } else { dir.join(name) };
    let path = checked_path(run,"mkdir",&path.to_string_lossy(),true)?;
    if path.exists() { return Ok(CANCELLED); }
    fs::create_dir_all(&path).map_err(io)?;
    if flag(k,"open",false)? { editor.navigate(run,&path,true)?; }
    else if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
        run.engine.file_browser_edit_fields(editor.params,&[(&editor.field("renamefile"),name)],&[(&editor.field("rename_flag"),1)])?;
        begin_scroll(run,t,editor.space);
    }
    Ok(FINISHED)
}

fn begin_scroll(run: &mut Run<'_>, t: &Targets, space: Handle) {
    if !run.engine.screen_editor_attached() { return; }
    let state=run.engine.file_browser_state_mut(space);
    state.scroll_serial=state.scroll_serial.wrapping_add(1);
    let timer=state.scroll_serial;
    state.scroll_timer=Some(timer);
    super::super::window_manager::request(run.engine,t,ba_core::dom::screen_session::ScreenEditorRequestKind::Editor,
        format!("file.smoothscroll:{}",json!({"timer_id":timer,"interval":0.01})));
}

pub(super) fn view<const MODE: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let ed = Editor::new(run,t)?;
    match MODE {
        0 => {
            let flags = ed.int(run,"flag")?;
            ed.set_int(run,"flag",flags ^ 8)?;
            run.engine.file_browser_state_mut(ed.space).selected.clear();
            ed.set_int(run,"active_file",-1)?;
        }
        1 => {
            let amount = integer(k,"increment",1)?.clamp(-100,100);
            let file = ed.text(run,"file")?;
            let stem = Path::new(&file).file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let mut name = session::increment(stem,amount);
            if let Some(ext) = extension(&file) { name.push('.'); name.push_str(ext); }
            ed.set_text(run,"file",&name)?;
        }
        2 | 3 => run.engine.file_browser_state_mut(ed.space).focus = Some(if MODE == 2 { "filter_search" } else { "directory" }),
        _ => {
            let rename_flag=ed.int(run,"rename_flag")?;
            if MODE==5 {
                if !t.invoked() {return Ok(CANCELLED);}
                let timer = t.member_value("event").filter(|e|e.get("type").and_then(Value::as_str)==Some("TIMER"))
                    .and_then(|event|event.get("timer_id")).and_then(Value::as_u64);
                if timer.is_none() || run.engine.file_browser_state(ed.space).and_then(|s|s.scroll_timer)!=timer {
                    return Ok("PASS_THROUGH");
                }
                run.engine.session_jobs_poll()?;
                if rename_flag==0 {
                    run.engine.file_browser_state_mut(ed.space).scroll_timer=None;
                    return Ok("PASS_THROUGH");
                }
            }
            let list = ed.entries(run)?;
            let selected = run.engine.file_browser_state(ed.space).map(|s| &s.selected);
            let at = if MODE == 4 {
                list.iter().position(|x| selected.is_some_and(|s| s.contains(&x.name)))
            } else {
                let rename = ed.text(run,"renamefile")?;
                list.iter().position(|x| x.name == rename)
            };
            let Some(at)=at else {return Ok(if MODE==5 {"PASS_THROUGH"} else {CANCELLED});};
            let layout=Layout::new(run,t,&ed)?;
            let block=if layout.display==2 {layout.rows} else {layout.cols};
            let scroll=(at as i64/block)*block;
            run.engine.file_browser_edit_fields(ed.space,&[],&[("scroll_offset",scroll)])?;
            let mut scrolling=false;
            if let Some(region)=t.region && let Some((_,[left,right,bottom,top],[x0,y0]))=layout.view {
                let n=list.len() as i64;
                let count=n/block+i64::from(n%block!=0);
                let horizontal=layout.display==2;
                let (start,extent,tile,header) = if horizontal { (left-x0,right-left,layout.tile_w,0) }
                    else { (y0-top,top-bottom,layout.tile_h,layout.top) };
                let target=((scroll/block) as f64 * tile as f64-extent/2.0)
                    .clamp(0.0,(count as f64*tile as f64+header as f64-extent).max(0.0));
                let delta=target-start;
                let step=if MODE==5 {delta.signum()*delta.abs().min((delta.abs()/15.0).floor().max(2.0))} else {delta};
                let mut view=[left,right,bottom,top];
                if horizontal { view[0]+=step; view[1]+=step; } else { view[2]-=step; view[3]-=step; }
                if step!=0.0 { run.engine.file_browser_view_rect(region,view.map(|v|v as f32))?; }
                scrolling=step.abs()<delta.abs();
            }
            if MODE==5 {
                if scrolling {return Ok(MODAL);}
                run.engine.file_browser_state_mut(ed.space).scroll_timer=None;
                if rename_flag==1 {ed.set_int(run,"rename_flag",2)?;}
                else if rename_flag==4 || rename_flag==8 {ed.set_int(run,"rename_flag",0)?;ed.set_text(run,"renamefile","")?;}
            }
        }
    }
    Ok(FINISHED)
}

fn coords(k: &Kw, t: &Targets) -> Option<(i64,i64)> {
    let ev = t.member_value("event");
    let read = |property: &str, key: &str| k.get(property).or_else(|| ev.and_then(|e| e.get(key))).and_then(Value::as_i64);
    Some((read("mouse_x","mouse_region_x")?,read("mouse_y","mouse_region_y")?))
}

struct Layout {
    width: i64, height: i64, tile_w: i64, tile_h: i64, top: i64, scroll: i64, display: i64,
    cols: i64, rows: i64, padding: i64,
    // Region mask, current view coordinates and origin of the content.
    view: Option<([i64;4],[f64;4],[f64;2])>,
}
impl Layout {
    fn new(run: &Run<'_>, t: &Targets, ed: &Editor) -> Rna<Self> {
        let r = t.region.and_then(|h| run.engine.value(h).ok());
        let width = r.map_or(0,|v| v.int("winx"));
        let height = r.map_or(0,|v| v.int("winy"));
        let scroll = run.engine.value(ed.space)?.int("scroll_offset");
        let display = ed.int(run,"display")?;
        let thumb = ed.int(run,"thumbnail_size")?.max(16);
        let icon = ed.int(run,"list_thumbnail_size")?.max(16);
        let view = r.and_then(|r| {
            let [xmin,xmax,ymin,ymax] = ["v2d.mask.xmin","v2d.mask.xmax","v2d.mask.ymin","v2d.mask.ymax"].map(|p|r.int(p));
            let cur = ["v2d.cur.xmin","v2d.cur.xmax","v2d.cur.ymin","v2d.cur.ymax"].map(|p|f64::from(r.float(p)));
            let org = ["v2d.tot.xmin","v2d.tot.ymax"].map(|p|f64::from(r.float(p)));
            (xmax>xmin && ymax>ymin && cur[1]>cur[0] && cur[3]>cur[2]).then_some(([xmin,xmax,ymin,ymax],cur,org))
        });
        let (w,h) = view.as_ref().map_or((width,height), |(_,c,_)|((c[1]-c[0]) as i64,(c[3]-c[2]) as i64));
        let (tile_w,tile_h,top,padding,border) = match display {
            3 => {
                let pad = if ed.assets {3} else {6};
                (thumb+4*pad,thumb+4*pad+26,0,0,pad)
            }
            2 => (ed.int(run,"list_column_size")?.max(32)+16,icon.max(18)+2,0,2,8),
            _ => (w.max(1),20,23,2,8),
        };
        let cols = if display==3 { ((w-border*2)/tile_w).max(1) } else if display==2 { i64::MAX } else { 1 };
        let rows = if display==2 { ((h-15)/tile_h).max(1) } else { i64::MAX };
        Ok(Self { width,height,tile_w,tile_h,top,scroll,display,cols,rows,padding,view })
    }
    fn row_col(&self,x:i64,y:i64) -> Option<(i64,i64)> {
        let (vx,vy) = if let Some(([xmin,xmax,ymin,ymax],cur,org)) = self.view {
            if !(xmin..=xmax).contains(&x) || !(ymin..=ymax-self.top).contains(&y) { return None; }
            let dx = (x-xmin) as f64/(xmax-xmin) as f64;
            let dy = (y-ymin) as f64/(ymax-ymin) as f64;
            (cur[0]+dx*(cur[1]-cur[0])-org[0],org[1]-cur[2]-dy*(cur[3]-cur[2]))
        } else {
            if !(0..self.width).contains(&x) || !(0..self.height-self.top).contains(&y) { return None; }
            (x as f64,(self.height-1-y) as f64)
        };
        let left = vx as i64;
        let offset = vy as i64-self.top-self.padding;
        let (row,col) = ((offset/self.tile_h).max(0),(left/self.tile_w).max(0));
        (row<self.rows && col<self.cols).then_some((row,col))
    }
    fn index(&self,row:i64,col:i64) -> Option<usize> {
        let offset = if self.display == 2 { col.checked_mul(self.rows)?.checked_add(row)? }
            else { row.checked_mul(self.cols)?.checked_add(col)? };
        usize::try_from(offset.checked_add(if self.view.is_none() { self.scroll } else { 0 })?).ok()
    }
    fn at(&self,x:i64,y:i64) -> Option<usize> { self.row_col(x,y).and_then(|(row,col)| self.index(row,col)) }
}

pub(super) fn select<const MODE: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if matches!(MODE, 2 | 3 | 4) && !t.invoked() { return Ok(CANCELLED); }
    let ed = Editor::new(run,t)?;
    let layout = Layout::new(run,t,&ed)?;
    if MODE == 4 {
        let Some((x,y)) = coords(k,t) else { return Ok("PASS_THROUGH"); };
        if x >= 0 && x < layout.width && y >= layout.height - layout.top && y < layout.height {
            let width = layout.width;
            let details = ed.int(run,"details_flags")?;
            let sort = if details & 1 != 0 && x >= width - 90 { 4 } else if details & 2 != 0 && x >= width - 265 { 3 } else { 1 };
            let flags = ed.int(run,"flag")?;
            let sort=if ed.assets {match t.member_value("event").and_then(|e|e.get("sort_method")).and_then(Value::as_str) {
                Some("CATALOG")=>5,Some("EXTENSION")=>2,Some("TIME")=>3,Some("SIZE")=>4,_=>1,
            }} else {sort};
            let flags = if ed.int(run,"sort")? == sort { flags ^ 2048 } else { flags & !2048 };
            run.engine.file_browser_edit_fields(ed.params,&[],&[(&ed.field("sort"),sort),(&ed.field("flag"),flags)])?;
            if ed.assets {return refresh(run,k,t,&mut Vec::new());}
        }
        return Ok("PASS_THROUGH");
    }
    let list = ed.entries(run)?;
    let active = if ed.assets {
        run.engine.file_browser_state(ed.space).and_then(|s|s.asset_selection_active.as_deref())
            .and_then(|key|list.iter().position(|e|e.key()==key))
    } else {usize::try_from(ed.int(run,"active_file")?).ok()};
    if MODE == 3 {
        let hover = coords(k,t).and_then(|(x,y)| layout.at(x,y)).filter(|i| *i < list.len()).map_or(-1,|i| i as i64);
        ed.set_int(run,"highlight_file",hover)?;
        return Ok("PASS_THROUGH");
    }
    if MODE == 5 {
        let action = choice(k,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?;
        let state = run.engine.file_browser_state_mut(ed.space);
        match action {
            "DESELECT" => state.selected.clear(),
            "TOGGLE" if !state.selected.is_empty() => state.selected.clear(),
            "INVERT" => for entry in list.iter().filter(|i| i.name != "..") {
                if !state.selected.remove(entry.key()) { state.selected.insert(entry.key().to_owned()); }
            },
            _ => state.selected.extend(list.iter().filter(|i| i.name != "..").map(|entry| entry.key().to_owned())),
        }
        ed.apply_selection(run,&list,active.filter(|i| *i < list.len()))?;
        return Ok(FINISHED);
    }
    if MODE == 1 {
        let operation = choice(k,"mode","SET",&["SET","ADD","SUB"])?;
        let rect = ["xmin","ymin","xmax","ymax"].map(|key| integer(k,key,0).map(i64::from));
        let [x0,y0,x1,y1] = if t.invoked() {
            if let Some(event)=t.member_value("event") {
                let position=["mouse_region_x","mouse_region_y","end_mouse_region_x","end_mouse_region_y"]
                    .map(|name|event.get(name).and_then(Value::as_i64));
                if let [Some(x),Some(y),Some(ex),Some(ey)]=position { [x,y,ex,ey] }
                else if rect.iter().all(|v|v.as_ref().is_ok_and(|n|*n==0)) { return Ok(MODAL); }
                else { let [a,b,c,d]=rect; [a?,b?,c?,d?] }
            } else if k.is_empty() { return Ok(MODAL); }
            else { let [a,b,c,d]=rect; [a?,b?,c?,d?] }
        } else { let [a,b,c,d]=rect; [a?,b?,c?,d?] };
        let [left,right,bottom,top]=layout.view.as_ref().map_or(
            [0,layout.width-1,0,layout.height-layout.top-1],|(mask,_,_)|[mask[0],mask[1],mask[2],mask[3]-layout.top]);
        let (lx,rx)=(x0.min(x1).max(left),x0.max(x1).min(right));
        let (by,ty)=(y0.min(y1).max(bottom),y0.max(y1).min(top));
        let from=(lx<=rx && by<=ty).then(||layout.row_col(lx,ty)).flatten();
        let to=(lx<=rx && by<=ty).then(||layout.row_col(rx,by)).flatten();
        let state = run.engine.file_browser_state_mut(ed.space);
        if operation == "SET" { state.selected.clear(); }
        let mut active=active;
        let first=from.and_then(|(r,c)|layout.index(r,c));
        let last=to.and_then(|(r,c)|layout.index(r,c));
        if let Some((first,last))=first.zip(last) && first<list.len() {
            let end=last.min(list.len()-1);
            for entry in &list[first.min(end)..=end] {
                if entry.name==".." {continue;}
                if operation=="SUB" {state.selected.remove(entry.key());} else {state.selected.insert(entry.key().to_owned());}
            }
            if first==end && operation!="SUB" && list[end].name!=".." {active=Some(end);}
        }
        if operation=="SUB" && state.selected.is_empty() {active=None;}
        ed.apply_selection(run,&list,active)?;
        return Ok(FINISHED);
    }
    let event=t.member_value("event");
    if !matches_directory(run,event,&ed.path(run)?) {return Ok(CANCELLED);}
    let event_value=event.and_then(|e|e.get("value")).and_then(Value::as_str);
    let event_type=event.and_then(|e|e.get("type")).and_then(Value::as_str).unwrap_or("LEFTMOUSE");
    let mut position=coords(k,t);
    let mut retained=None;
    if MODE==0 && t.invoked() {
        let state=run.engine.file_browser_state_mut(ed.space);
        if let Some(gesture)=state.select_gesture.as_ref() {
            match (event_type,event_value) {
                ("MOUSEMOVE"|"INBETWEEN_MOUSEMOVE",_) => {
                    let (x,y)=gesture.position;
                    let drag=position.is_some_and(|(px,py)|px.abs_diff(x).max(py.abs_diff(y)) >
                        event.and_then(|e|e.get("drag_threshold")).and_then(Value::as_u64).unwrap_or(3));
                    if drag { state.select_gesture=None; return Ok("FINISHED|PASS_THROUGH"); }
                    return Ok("PASS_THROUGH");
                }
                ("ESC",_) => { state.select_gesture=None; return Ok("CANCELLED|PASS_THROUGH"); }
                (_,Some("RELEASE")) if gesture.button==event_type => {
                    let gesture=state.select_gesture.take().unwrap();
                    position=Some(gesture.position);
                    retained=Some(gesture.properties);
                }
                (_,Some("CLICK_DRAG")) => {
                    state.select_gesture=None;
                    return Ok("FINISHED|PASS_THROUGH");
                }
                (_,Some("PRESS")) => { state.select_gesture=None; }
                _ => return Ok("RUNNING_MODAL|PASS_THROUGH"),
            }
        }
        if retained.is_none() && k.contains_key("use_select_on_click") && event_value!=Some("RELEASE") {
            if let Some(position)=position {
                state.select_gesture=Some(ba_core::dom::FileSelectGesture{position,button:event_type.into(),properties:k.clone()});
                return Ok("RUNNING_MODAL|PASS_THROUGH");
            }
        }
    }
    let k=retained.as_ref().unwrap_or(k);
    let picked = if MODE == 2 {
        let dir = choice(k,"direction","UP",&["UP","DOWN","LEFT","RIGHT"])?;
        let (v,h) = if layout.display==2 { (1,layout.rows) } else { (layout.cols,1) };
        let step = match dir { "UP" => -v, "DOWN" => v, "LEFT" => -h, _ => h };
        active.map_or_else(||if matches!(dir,"UP"|"LEFT") {list.len().checked_sub(1)} else {Some(0)},|i| usize::try_from(i as i64 + step).ok())
    } else if let Some(entry) = event.and_then(|v| v.get("entry_name")).and_then(Value::as_str) {
        if !ed.assets && !matches_directory(run,event,&ed.path(run)?) { return Ok(CANCELLED); }
        let mut matched=list.iter().enumerate().filter(|(_,e)|e.key()==entry || ed.assets && e.name==entry);
        let Some((index,_))=matched.next() else {return Ok(CANCELLED);};
        if matched.next().is_some() {return Ok(CANCELLED);}
        Some(index)
    } else { position.or_else(|| (!t.invoked()).then_some((0,0))).and_then(|(x,y)| layout.at(x,y)) };
    let Some(idx) = picked.filter(|&i| i < list.len()) else {
        if MODE == 0 && flag(k,"deselect_all",false)? { run.engine.file_browser_state_mut(ed.space).selected.clear(); ed.apply_selection(run,&list,None)?; }
        return Ok(if MODE == 0 { "CANCELLED|PASS_THROUGH" } else { CANCELLED });
    };
    let item = &list[idx];
    let extend = flag(k,"extend",false)?;
    let fill = flag(k,"fill",false)?;
    if MODE == 0 && item.is_dir && flag(k,"open",true)? && !extend && !fill {
        let path = ed.path(run)?.join(&item.name);
        return Ok(if ed.navigate(run,&path,true)? { FINISHED } else { CANCELLED });
    }
    let state = run.engine.file_browser_state_mut(ed.space);
    let existing = state.selected.contains(item.key());
    let activate_only = MODE == 0 && existing && flag(k,"only_activate_if_selected",false)?;
    let defer_deselect = MODE == 0 && existing && !activate_only && !extend && !fill
        && if t.invoked() { event_value==Some("PRESS") } else { flag(k,"wait_to_deselect_others",false)? };
    if defer_deselect && t.invoked() {
        if let Some(position)=position {
            state.select_gesture=Some(ba_core::dom::FileSelectGesture{position,button:event_type.into(),properties:k.clone()});
        }
    }
    if !extend && !fill && !activate_only && !defer_deselect { state.selected.clear(); }
    if fill && let Some(active) = active.filter(|&i| i < list.len()) {
        state.selected.extend(list[active.min(idx)..=active.max(idx)].iter().filter(|e| e.name != "..").map(|e| e.key().to_owned()));
    } else if extend && existing && MODE == 0 { state.selected.remove(item.key()); }
    else if item.name != ".." { state.selected.insert(item.key().to_owned()); }
    ed.apply_selection(run,&list,Some(idx))?;
    Ok(if defer_deselect { if t.invoked() {"RUNNING_MODAL|PASS_THROUGH"} else {MODAL} }
        else if MODE == 0 && (t.invoked() || flag(k,"pass_through",false)?) { "FINISHED|PASS_THROUGH" } else { FINISHED })
}

pub(super) fn rename(run: &mut Run<'_>, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let ed = Editor::new(run,t)?;
    if ed.assets {return Ok(CANCELLED);}
    let list = ed.entries(run)?;
    let event = t.member_value("event");
    let directory = ed.path(run)?;
    if !matches_directory(run,event,&directory) { return Ok(CANCELLED); }
    let explicit = event.and_then(|e| e.get("entry_name")).and_then(Value::as_str);
    let active = if let Some(name) = explicit { list.iter().find(|entry| entry.name == name) }
        else { usize::try_from(ed.int(run,"active_file")?).ok().and_then(|i| list.get(i)) };
    let Some(item) = active.filter(|entry| entry.name != "..") else { return Ok(if explicit.is_some() { CANCELLED } else { FINISHED }); };
    if let Some(name) = event.and_then(|e| e.get("text")).and_then(Value::as_str) {
        let dir = writable_directory(run,"rename",&directory)?;
        let from = writable_entry(run,"rename",&dir,&item.name)?;
        let to = writable_entry(run,"rename",&dir,name)?;
        if from != to {
            if fs::symlink_metadata(&to).is_ok() { return Ok(CANCELLED); }
            fs::rename(from,to).map_err(io)?;
            let state = run.engine.file_browser_state_mut(ed.space);
            if state.selected.remove(&item.name) { state.selected.insert(name.into()); }
        }
        ed.set_int(run,"rename_flag",0)?;
        ed.set_text(run,"file",name)?;
    } else {
        run.engine.file_browser_edit_fields(ed.params,&[(&ed.field("renamefile"),&item.name)],&[(&ed.field("rename_flag"),2)])?;
        begin_scroll(run,t,ed.space);
    }
    Ok(FINISHED)
}

fn matches_directory(run: &Run<'_>, event: Option<&Value>, current: &Path) -> bool {
    event.and_then(|e| e.get("directory")).and_then(Value::as_str)
        .is_none_or(|expected| checked_resolved_path(run,"list",Path::new(expected),false).is_ok_and(|path| path == current))
}

fn writable_directory(run: &Run<'_>, op: &str, path: &Path) -> Rna<PathBuf> {
    if run.jail.root.as_deref() == Some(path) { return Ok(path.to_owned()); }
    checked_resolved_path(run,op,path,true)
}

fn writable_entry(run: &Run<'_>, op: &str, directory: &Path, name: &str) -> Rna<PathBuf> {
    let path = directory.join(child(name)?);
    // Authorize the containing directory without dereferencing the selected entry.
    let root = run.jail.root.as_ref().ok_or_else(|| ShimError::missing("file write root"))?;
    crate::native_script_ops::fs::refuse_protected_write(op,&path.to_string_lossy(),&path,root).map_err(|e|io(e.message))?;
    Ok(path)
}

pub(super) fn delete(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let exact = t.member_value("event").and_then(|e| e.get("entry_name")).and_then(Value::as_str);
    let (space,dir,names) = if exact.is_none() && !t.invoked() && let Some(pending)=run.engine.take_file_trash_confirmation() {
        if !run.engine.value(pending.space).is_ok_and(|space|space.int("browse_mode")==0) {return Ok(CANCELLED);}
        (pending.space,pending.directory,pending.names)
    } else {
        let ed=Editor::new(run,t)?;
        if ed.assets {return Ok(CANCELLED);}
        let dir=ed.path(run)?;
        if !matches_directory(run,t.member_value("event"),&dir) { return Ok(CANCELLED); }
        let names = if let Some(name) = exact {
            if name == ".." || !ed.entries(run)?.iter().any(|entry| entry.name == name) { return Ok(CANCELLED); }
            std::collections::BTreeSet::from([name.to_owned()])
        } else { run.engine.file_browser_state_mut(ed.space).selected.clone() };
        (ed.space,dir,names)
    };
    if t.invoked() {
        run.engine.set_file_trash_confirmation(ba_core::dom::FileTrashConfirmation{space,directory:dir,names});
        return Ok(session::confirm(run,"file.delete","Move Selected Files to Trash?",k));
    }
    if names.is_empty() { return Ok(CANCELLED); }
    let parent = writable_directory(run,"trash",&dir)?;
    let paths = names.iter().map(|name| writable_entry(run,"trash",&parent,name)).collect::<Rna<Vec<_>>>()?;
    let mut failed = std::collections::BTreeSet::new();
    let (mut moved,total) = (0,paths.len());
    for file in paths {
        let status = super::trash::move_to_trash(&file).and_then(|()| {
            match fs::symlink_metadata(&file) {
                Err(e) if e.kind()==std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(io(e)),
                Ok(_) => Err(ShimError::value("entry still exists after the trash operation")),
            }
        });
        match status {
            Ok(()) => moved += 1,
            Err(e) => {
                failed.insert(file.file_name().unwrap_or_default().to_string_lossy().into_owned());
                w.push(format!("Could not trash {}: {}",file.display(),e.message));
            }
        }
    }
    if let Some(params)=run.engine.file_browser_params(space)? {
        let active_dir=run.engine.value(params)?.string("dir");
        if checked_path(run,"list",if active_dir.is_empty() {"."} else {active_dir},false).is_ok_and(|p|p==dir) {
            let state=run.engine.file_browser_state_mut(space);
            state.selected.retain(|name|!names.contains(name) || failed.contains(name));
            if moved>0 { run.engine.file_browser_edit_fields(params,&[],&[("active_file",-1)])?; }
        }
    }
    Ok(if moved==0 && total!=0 { CANCELLED } else { FINISHED })
}

pub(super) fn external(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !browsing(run.engine,t,"") { return Ok(CANCELLED); }
    let ed=Editor::new(run,t)?;
    if ed.assets {return Ok(CANCELLED);}
    let Some(state) = run.engine.file_browser_state(ed.space) else { return Ok(CANCELLED); };
    if state.selected.len() != 1 { return Ok(CANCELLED); }
    let dir = ed.path(run)?;
    let path = dir.join(state.selected.first().unwrap());
    let operation = string(k,"operation","OPEN")?;
    session::use_external(run,if operation == "FOLDER_OPEN" && !path.is_dir() { &dir } else { &path })
}

pub(super) fn execute<const MODE: u8>(run: &mut Run<'_>, _: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    if MODE == 2 && !t.invoked() { return Ok(CANCELLED); }
    let ed = Editor::new(run,t)?;
    if MODE == 1 {
        run.engine.close_file_browser_selector(ed.space)?;
        return Ok(FINISHED);
    }
    if ed.assets {return Ok(CANCELLED);}
    let dir = ed.path(run)?;
    let name = if MODE == 2 {
        let layout = Layout::new(run,t,&ed)?;
        let entries = ed.entries(run)?;
        let Some((idx,entry)) = coords(&Map::new(),t).and_then(|(x,y)|layout.at(x,y)).and_then(|i|entries.get(i).map(|entry|(i,entry))) else { return Ok(CANCELLED); };
        if !entry.is_dir {
            let state = run.engine.file_browser_state_mut(ed.space);
            state.selected.clear();
            state.selected.insert(entry.name.clone());
            ed.apply_selection(run,&entries,Some(idx))?;
        }
        entry.name.clone()
    } else { ed.text(run,"file")? };
    let path = dir.join(name);
    if path.is_dir() && path != dir {
        ed.navigate(run,&path,true)?;
        return Ok(if MODE == 2 { FINISHED } else { CANCELLED });
    }
    let Some(state) = run.engine.file_browser_state(ed.space) else { return Ok(CANCELLED); };
    let selector = state.selector;
    let mut properties = state.selector_properties.clone();
    properties.insert("filepath".into(),json!(path));
    if selector == Some("volume") {
        if state.selected.is_empty() && !path.is_file() { return Ok(CANCELLED); }
        if !state.selected.is_empty() {
            properties.insert("directory".into(), json!(dir));
            properties.insert("files".into(), Value::Array(state.selected.iter().map(|name| json!({"name":name})).collect()));
        }
        run.engine.close_file_browser_selector(ed.space)?;
        let original = Targets { area: t.area, scene: t.scene, ..Targets::default() };
        return super::super::object_scene::import_volume(run, &properties, &original, w);
    }
    let exec = Targets::default();
    let status = match selector {
        Some("open") => session::open(run,&properties,&exec,w),
        Some("save") => session::save::<0>(run,&properties,&exec,w),
        Some("save_as") => session::save::<3>(run,&properties,&exec,w),
        Some("recover") => session::recover::<false>(run,&properties,&exec,w),
        Some("spz") => session::spz(run,&properties,&exec,w),
        _ => return Ok(CANCELLED),
    }?;
    if status==FINISHED && run.engine.value(ed.space).is_ok() {
        run.engine.close_file_browser_selector(ed.space)?;
    }
    Ok(status)
}

pub(in super::super) fn select_volume(run: &mut Run<'_>, args: &Kw, t: &Targets) -> Rna<&'static str> {
    let original_dir = string(args, "directory", "")?;
    let blend = run.engine.file_path();
    let dir = if original_dir.is_empty() {
        Path::new(&blend).parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_string_lossy().into_owned()
    } else {
        crate::expand_path(original_dir, &blend).map_err(io)?
    };
    let dir = checked_path(run, "list", &dir, false)?;
    if !dir.is_dir() { return Ok(CANCELLED); }
    let space = if let Some(space) = space(run.engine, t) {
        if run.engine.value(space)?.int("browse_mode") != 0 { return Ok(CANCELLED); }
        space
    } else if let Some(area) = t.area {
        run.engine.show_temporary_file_browser(area)?
    } else { return Ok(CANCELLED); };
    let params = run.engine.ensure_file_browser_params(space)?;
    run.engine.file_browser_edit_fields(params, &[("dir", &dir.to_string_lossy()), ("file", "")],
        &[("active_file", -1), ("highlight_file", -1), ("sel_first", -1), ("sel_last", -1)])?;
    let state = run.engine.file_browser_state_mut(space);
    state.selected.clear();
    state.selector = Some("volume");
    state.selector_properties = args.clone();
    Ok(MODAL)
}
pub(super) fn selector(run: &mut Run<'_>, t: &Targets, which: &'static str, properties: &Kw) {
    if let Some(space) = space(run.engine,t) {
        let state = run.engine.file_browser_state_mut(space);
        state.selector = Some(which);
        state.selector_properties = properties.clone();
    }
}

pub(super) fn bookmarks_move_poll(e: &NativeEngine,t: &Targets,mode: &str) -> bool {
    browsing(e,t,mode) && space(e,t).is_some_and(|h| e.value(h).is_ok_and(|s| s.int("bookmarknr") >= 0))
}

fn bookmark_entries<'a>(lines: impl IntoIterator<Item=&'a str>) -> Vec<(Option<String>,String)> {
    let mut entries=Vec::new();
    let mut name=None;
    for line in lines {
        if let Some(label)=line.strip_prefix('!'){name=Some(label.to_owned());}
        else if !line.is_empty(){entries.push((name.take(),line.to_owned()));}
    }
    entries
}

pub(in crate::native_script_ops) fn studio_bookmarks() -> Rna<Value> {
    let text=read_optional(&session::config()?.join("bookmarks.txt"))?;
    let lines=text.lines().skip_while(|&line|line!="[Bookmarks]").skip(1).take_while(|line|!line.starts_with('['));
    Ok(json!(bookmark_entries(lines)))
}

pub(super) fn bookmarks<const MODE: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let ed = Editor::new(run,t)?;
    let path = session::config()?.join("bookmarks.txt");
    let original = read_optional(&path)?;
    let mut sections: Vec<(String,Vec<String>)> = vec![("".into(),Vec::new())];
    for line in original.lines() {
        if line.starts_with('[') && line.ends_with(']') { sections.push((line.into(),Vec::new())); }
        else { sections.last_mut().unwrap().1.push(line.into()); }
    }
    let section = if MODE == 4 { "[Recent]" } else { "[Bookmarks]" };
    let idx = sections.iter().position(|(name,_)| name == section).unwrap_or_else(|| {
        sections.push((section.into(),Vec::new())); sections.len()-1
    });
    let lines = &mut sections[idx].1;
    let mut entries=bookmark_entries(lines.iter().map(String::as_str));
    let selected = run.engine.value(ed.space)?.int("bookmarknr");
    match MODE {
        0 => {
            let directory = ed.path(run)?.to_string_lossy().into_owned();
            if !entries.iter().any(|(_,p)| Path::new(p) == Path::new(&directory)) { entries.push((None,directory)); }
        }
        1 => {
            let index = integer(k,"index",-1)?;
            let index = if index < 0 { selected } else { i64::from(index) };
            if let Ok(i) = usize::try_from(index) && i < entries.len() { entries.remove(i); }
        }
        2 => entries.retain(|(_,p)| Path::new(p).is_dir()),
        3 => {
            let direction = choice(k,"direction","TOP",&["TOP","UP","DOWN","BOTTOM"])?;
            if let Ok(i) = usize::try_from(selected) && i < entries.len() {
                let to = match direction { "TOP"=>0,"UP"=>i.saturating_sub(1),"DOWN"=>(i+1).min(entries.len()-1),_=>entries.len()-1 };
                if to != i {
                    let entry = entries.remove(i); entries.insert(to,entry);
                    run.engine.file_browser_edit_fields(ed.space,&[],&[("bookmarknr",to as i64)])?;
                }
            }
        }
        _ => entries.clear(),
    }
    lines.clear();
    for (name,path) in entries {
        if let Some(name) = name { lines.push(format!("!{name}")); }
        lines.push(path);
    }
    let mut text = String::new();
    for (section, lines) in sections {
        if !section.is_empty() { text.push_str(&section); text.push('\n'); }
        for line in lines { text.push_str(&line); text.push('\n'); }
    }
    if text != original { write_user(&path,text.as_bytes())?; }
    Ok(FINISHED)
}
