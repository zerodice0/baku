use super::*;
use super::super::files_presets::builtin;
use ba_pybridge::Value as Wire;
use std::path::Path;

const SPACE_TEXT: i64 = 9;
const FILE_KEYS: &[&str] = &["filepath", "check_existing", "filter_blender", "filter_backup", "filter_image", "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx", "filter_collada", "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_folder", "filter_blenlib", "filemode", "relative_path", "display_type", "sort_method"];
const OPEN_KEYS: &[&str] = &["filepath", "internal", "hide_props_region", "check_existing", "filter_blender", "filter_backup", "filter_image", "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx", "filter_collada", "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_folder", "filter_blenlib", "filemode", "relative_path", "display_type", "sort_method"];

pub(super) const fn open_op() -> RunOp { RunOp::new("text.open", OPEN_KEYS, any, open) }
pub(super) const fn save_as_op() -> RunOp { RunOp::new("text.save_as", FILE_KEYS, editable, save_as) }

pub(super) fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.area_space(e).and_then(|(ty, h)| (ty == SPACE_TEXT).then_some(h))
        .or_else(|| t.member("space_data").filter(|&h| e.value(h).is_ok_and(|v| v.ty() == "SpaceText")))
}
fn active(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.edit_text.unwrap_or_else(|| e.ptr(space(e, t)?, "text").ok().flatten())
}
fn need(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    active(e, t).ok_or_else(|| ShimError::missing("no active text block"))
}
pub(super) fn has_text(e: &NativeEngine, t: &Targets, _: &str) -> bool { active(e,t).is_some() }
pub(super) fn shader_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e, t).is_some()
        && t.scene(e).and_then(|scene| e.value(scene)).is_ok_and(|v| v.string("r.engine") == "CYCLES")
}

pub(super) fn update_shader(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    if run.policy.confined() {
        return Err(ShimError::unsupported("OSL worker compilation requires a caller-authorized script"));
    }
    let e = &mut *run.engine;
    let text = need(e, t)?;
    let filename = e.value(text)?.id_name().to_owned();
    let source = e.text_string(text)?;
    let mut trees = Vec::new();
    let mut cameras = Vec::new();
    for id in e.apidata_ids() {
        let value = e.value(id)?;
        match value.ty() {
            "Camera" if value.ptr("custom_shader") == text.old() => cameras.push(id),
            "bNodeTree" => trees.push(id),
            "Material" | "World" | "Lamp" | "Light" => {
                if let Some(tree) = e.ptr(id, "nodetree")? { trees.push(tree); }
            }
            _ => {}
        }
    }
    let mut visited = std::collections::HashSet::new();
    let mut scripts = Vec::new();
    while let Some(tree) = trees.pop() {
        if !visited.insert(tree) || e.value(tree)?.string("idname") != "ShaderNodeTree" { continue; }
        for node in e.nodes(tree)? {
            let value = e.value(node)?;
            match value.string("idname") {
                "ShaderNodeScript" if value.ptr("id") == text.old() => scripts.push((tree, node)),
                "ShaderNodeGroup" => {
                    if let Some(group) = e.ptr(node, "id")? { trees.push(group); }
                }
                _ => {}
            }
        }
    }
    if scripts.is_empty() && cameras.is_empty() {
        reports.push("Text not used by any node or camera, no update done".into());
        return Ok(CANCELLED);
    }
    let mut report = |result: Rna<(String, Option<String>)>| match result {
        Ok((messages, _)) if !messages.is_empty() => reports.push(messages),
        Ok(_) => {}
        Err(error) => reports.push(error.message),
    };
    for (tree, node) in scripts { report(e.editor_update_osl(tree, node, &filename, Some(&source), false, true)); }
    for camera in cameras { report(e.object_camera_update_osl(camera, &filename, Some(&source), false, true)); }
    Ok(FINISHED)
}
pub(super) fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e,t).is_some_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0))
}
pub(super) fn editor(e: &NativeEngine, t: &Targets, mode: &str) -> bool { space(e,t).is_some() && editable(e,t,mode) }
pub(super) fn region(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editor(e,t,mode) && t.region.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("regiontype") == 0))
}
pub(super) fn conflict(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e,t,mode) && active(e,t).is_some_and(|h| e.text_filepath(h).is_ok_and(|p| !p.is_empty()) && e.value(h).is_ok_and(|v| v.int("flags") & (1 << 2) == 0))
}

fn expanded(e: &NativeEngine, path: &str) -> Rna<String> {
    if path.starts_with("//") { crate::expand_path(path, &e.file_path()).map_err(|e| ShimError::value(e.message)) }
    else { Ok(path.to_owned()) }
}

pub(super) fn file(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let raw = arg(k, "filepath", "")?;
    if builtin::bundled(raw) && let Some(status) = builtin::apply(run, t, raw, reports)? { return Ok(status); }
    runtime::check(run)?;
    if raw.is_empty() { return Ok(CANCELLED); }
    let path = super::super::super::rna::resolve_caller_media_path(run, raw, "script.python_file_run")?;
    let filename = path.to_str().ok_or_else(|| ShimError::value("Python script path is not UTF-8"))?;
    let source = run.jail.read(filename).map_err(|e| ShimError::invalid(e.message))?;
    execute(run, Wire::map([("action","exec".into()),("source",source.into()),("filename",filename.into())]))
}

pub(super) fn run_text(run: &mut Run<'_>, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    runtime::check(run)?;
    let h = need(run.engine,t)?;
    let filename = run.engine.value(h)?.id_name().to_owned();
    let source = run.engine.text_string(h)?;
    execute(run, Wire::map([("action", "exec".into()), ("source", source.into()), ("filename", filename.into())]))
}

pub(super) fn preset(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let raw = arg(k,"filepath", "")?;
    if raw.is_empty() { return Ok(CANCELLED); }
    let ext = Path::new(raw).extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if !matches!(ext.as_str(), "py" | "xml") {
        reports.push(format!("Unknown file type: {:?}", if ext.is_empty() { String::new() } else { format!(".{ext}") }));
        return Ok(CANCELLED);
    }
    let menu = arg(k,"menu_idname","")?;
    let stem = Path::new(raw).file_stem().and_then(|stem|stem.to_str()).unwrap_or_default();
    let native = builtin::bundled(raw) || run.config.python_interpreter.is_empty() || ext == "xml";
    let status = match if native { builtin::apply(run, t, raw, reports)? } else { None } {
        Some(status) => status,
        None => {
            runtime::check(run)?;
            let path = super::super::super::rna::resolve_caller_media_path(run, raw, "script.execute_preset")?;
            let filename = path.to_str().ok_or_else(|| ShimError::value("preset path is not UTF-8"))?;
            let source = run.jail.read(filename).map_err(|e| ShimError::invalid(e.message))?;
            execute(run, Wire::map([("action","preset".into()),("source",source.into()),("filename",filename.into()),("menu_idname",menu.into())]))?
        }
    };
    if status == FINISHED && menu == "USERPREF_PT_text_editor_presets"
        && let Some(session) = run.commands.python_session()
    {
        session.active_text_preset = Some(stem.to_owned());
    }
    Ok(status)
}

pub(super) fn preset_add(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    preference::check_host_preferences(run)?;
    let remove_active = flag(k,"remove_active",false)?;
    let remove = remove_active || flag(k,"remove_name",false)?;
    if !remove && t.invoked() { return Ok("INTERFACE"); }
    let name = if remove_active {
        run.commands.python_session().and_then(|s|s.active_text_preset.clone()).unwrap_or_default()
    } else {
        let label = arg(k,"name","")?.trim();
        let label = &label[..label.floor_char_boundary(label.len().min(63))];
        label.chars().map(|ch| if " !@#$%^&*(){}:\";'[]<>,.\\/?".contains(ch) { '_' } else { ch })
            .collect::<String>().trim_matches('_').to_owned()
    };
    if name.is_empty() { return Ok(if remove { CANCELLED } else { FINISHED }); }
    let folder = ba_protocol::platform::config_dir().join("scripts/presets/text_editor");
    let destination = folder.join(format!("{name}.py"));
    let path = destination.to_str().ok_or_else(||ShimError::value("preset path is not UTF-8"))?;
    if remove {
        let full = run.jail.destination("text editor preset",path).map_err(|e|ShimError::invalid(e.message))?;
        if !full.is_file() { return Ok(CANCELLED); }
        let files = run.commands.files();
        let tracked = files.before_write(&full).map_err(|e|ShimError::invalid(e.message))?;
        std::fs::remove_file(&full).map_err(|e|ShimError::invalid(e.to_string()))?;
        if let Some(key) = tracked { files.after_write(&key); }
        if let Some(session) = run.commands.python_session() { session.active_text_preset = None; }
    } else {
        if destination.exists() {
            reports.push(format!("Cannot create preset \"{name}\", as the name already exists"));
            return Ok(CANCELLED);
        }
        let source = run.engine.with_user_preferences(|user| {
            let root = user.root();
            let editor = serde_json::to_string(user.text(root,"text_editor").unwrap_or("")).map_err(ShimError::invalid)?;
            let args = serde_json::to_string(user.text(root,"text_editor_args").unwrap_or("")).map_err(ShimError::invalid)?;
            Ok(format!("import bpy\nfilepaths = bpy.context.preferences.filepaths\n\nfilepaths.text_editor = {editor}\nfilepaths.text_editor_args = {args}\n"))
        })?;
        super::super::super::vm::fs_write(run,"text editor preset",path,source.as_bytes()).map_err(|e|ShimError::invalid(e.message))?;
        if let Some(session) = run.commands.python_session() { session.active_text_preset = Some(name); }
    }
    Ok(FINISHED)
}

fn open(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let raw = arg(k,"filepath", "")?;
    if raw.is_empty() {
        if !t.invoked() {return Ok(CANCELLED);}
        run.engine.push_file_editor_request(ba_core::dom::FileEditorRequest {
            kind:"FILE_SELECTOR",operator:"text.open",title:"Open Text File",mode:"open",
            filepath:String::new(),properties:k.clone(),
        });
        return Ok("INTERFACE");
    }
    let bundled = super::super::files_presets::studio_templates::text(raw);
    let internal = flag(k,"internal",false)? || bundled.is_some();
    let path = if bundled.is_some() { raw.to_owned() } else { expanded(run.engine,raw)? };
    let source = match bundled {
        Some(source) => source,
        None => match run.jail.read(&path) { Ok(s) => s, Err(e) => { reports.push(e.message); return Ok(CANCELLED); } },
    };
    let name = Path::new(&path).file_name().and_then(|p|p.to_str()).unwrap_or("Text");
    let h = run.engine.create_text(name,&source)?;
    if !internal {
        run.engine.set_text_filepath(h,raw)?;
    }
    run.engine.apidata_set_loaded_text(h,internal)?;
    if let Some(sp) = space(run.engine,t) {
        run.engine.apidata_text_editor_set_text(sp,h)?;
        run.engine.set_i32(sp,"top",0)?;
        run.engine.set_i32(sp,"left",0)?;
    }
    Ok(FINISHED)
}

pub(super) fn reload(run: &mut Run<'_>, _: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let h = need(run.engine,t)?;
    if t.invoked() { return Ok("INTERFACE"); }
    let raw = run.engine.text_filepath(h)?;
    if raw.is_empty() { reports.push("This text has not been saved".into()); return Ok(CANCELLED); }
    let path = expanded(run.engine,&raw)?;
    let data = match run.jail.read(&path) { Ok(s) => s, Err(e) => { reports.push(e.message); return Ok(CANCELLED); } };
    let [cursor,_] = run.engine.apidata_text_positions(h)?;
    run.engine.set_text_string(h,&data)?;
    run.engine.apidata_set_loaded_text(h,false)?;
    run.engine.apidata_text_cursor(h,cursor,cursor,false)?;
    Ok(FINISHED)
}

pub(super) fn save(run: &mut Run<'_>, _: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let h = need(run.engine,t)?;
    let path = run.engine.text_filepath(h)?;
    if path.is_empty() { return Ok(if t.invoked() { "INTERFACE" } else { CANCELLED }); }
    save_to(run,h,&path,reports)
}
fn save_as(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let h = need(run.engine,t)?;
    let path = arg(k,"filepath", "")?;
    if path.is_empty() { return Ok(if t.invoked() { "INTERFACE" } else { CANCELLED }); }
    let status = save_to(run,h,path,reports)?;
    if status == FINISHED {
        run.engine.set_text_filepath(h,path)?;
    }
    Ok(status)
}
fn save_to(run: &mut Run<'_>, h: Handle, path: &str, reports: &mut Vec<String>) -> Rna<&'static str> {
    let path = expanded(run.engine,path)?;
    let source = run.engine.text_string(h)?;
    match super::super::super::vm::fs_write(run, "text.save", &path, source.as_bytes()) {
        Ok(_) => { run.engine.apidata_set_loaded_text(h,false)?; Ok(FINISHED) }
        Err(error) => { reports.push(error.message); Ok(CANCELLED) }
    }
}

pub(super) fn resolve(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() && k.is_empty() { return Ok("INTERFACE"); }
    let h = need(run.engine,t)?;
    match choice(k,"resolution","IGNORE",&["IGNORE","RELOAD","SAVE","MAKE_INTERNAL"])? {
        "RELOAD" => reload(run,k,t,reports),
        "SAVE" => save(run,k,t,reports),
        "MAKE_INTERNAL" => { run.engine.apidata_text_make_internal(h)?; Ok(FINISHED) }
        _ => {
            let path = expanded(run.engine,&run.engine.text_filepath(h)?)?;
            if let Ok(path) = run.jail.resolve("text.resolve_conflict", &path, false)
                && let Ok(time) = std::fs::metadata(path).and_then(|m| m.modified())
                && let Ok(elapsed) = time.duration_since(std::time::UNIX_EPOCH)
            { run.engine.set_f64(h,"mtime",elapsed.as_secs_f64())?; }
            Ok(FINISHED)
        }
    }
}

pub(super) fn copy<const CUT: bool>(run: &mut Run<'_>, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = need(run.engine,t)?;
    let selected = run.engine.apidata_text_region(h,None,None,false)?;
    if selected.is_empty() {return Ok(FINISHED);}
    let clip = run.commands.clipboard().ok_or_else(|| ShimError::missing("clipboard unavailable"))?;
    *clip = selected;
    if CUT { run.engine.apidata_text_region(h,None,Some(""),false)?; }
    Ok(FINISHED)
}

pub(super) fn paste(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h=need(run.engine,t)?;
    let primary=flag(k,"selection",false)?;
    let clip=if primary {
        match t.member_value("primary_clipboard") {
            Some(v)=>match v.as_str() {Some(s)=>s,None=>return Ok(CANCELLED)},
            None=>"",
        }
    } else if let Some(v)=t.member_value("text_clipboard") {
        match v.as_str() {Some(s)=>s,None=>return Ok(CANCELLED)}
    } else {
        let Some(clip)=run.commands.clipboard().filter(|clip|!clip.is_empty()) else {return Ok(CANCELLED);};
        clip.as_str()
    };
    if clip.is_empty() {return Ok(FINISHED);}
    let convert = run.engine.value(h)?.int("flags") & (1 << 10) != 0;
    let value = if convert && clip.contains('\t') { std::borrow::Cow::Owned(clip.replace('\t',"    ")) } else { std::borrow::Cow::Borrowed(clip) };
    run.engine.apidata_text_region(h,None,Some(value.as_ref()),false)?;
    Ok(FINISHED)
}

pub(super) fn scroll_poll(e: &NativeEngine, t: &Targets, id: &str) -> bool {
    space(e,t).is_some() && active(e,t).is_some() && (id!="text.scroll_bar"
        || t.region.is_some_and(|h| e.value(h).is_ok_and(|v|v.int("regiontype")==0)))
}

struct TextView {
    top:i64, left:i64, width:i64, height:i64, line_height:i64, char_width:i64,
    margin:i64, tab:i64, wrap:i64,
}

impl TextView {
    fn new(e:&NativeEngine,space:Handle,region:Option<Handle>,line_count:usize)->Rna<Self> {
        let v=e.value(space)?;
        let reg=region.and_then(|r|e.value(r).ok());
        let width=reg.map_or(0,|r|r.int("winx"));
        let height=reg.map_or(0,|r|r.int("winy"));
        let size=v.int("lheight").max(1);
        let char_width=(size*3/5).max(1);
        let line_height=(size*13/10).max(1);
        let digits=line_count.max(1).ilog10() as i64+1;
        let margin=char_width*(1+if v.int("showlinenrs")!=0 {digits+2}else{0});
        let wrap=if v.int("wordwrap")!=0 {((width-20-margin)/char_width).max(8)}else{i64::MAX};
        Ok(Self {top:v.int("top"),left:v.int("left"),width,height,line_height,char_width,margin,tab:v.int("tabnumber").max(1),wrap})
    }

    fn segments(&self,text:&str,mut emit:impl FnMut(i64,i64)->bool) {
        use unicode_width::UnicodeWidthChar;
        let (mut col,mut start,mut end)=(0,0,self.wrap);
        for ch in text.chars() {
            let (steps,width)=if ch=='\t' {(self.tab-col%self.tab,1)}else{(1,ch.width().unwrap_or(1) as i64)};
            for _ in 0..steps {
                if col+width-start>self.wrap {
                    let next=end.min(col);
                    if !emit(start,next) {return;}
                    start=next;
                    end=end.saturating_add(self.wrap);
                } else if matches!(ch,'\t'|' '|'-') {end=col+1;}
                col+=width;
            }
        }
        emit(start,col);
    }

    fn rows(&self,text:&str)->i64 {
        if self.wrap==i64::MAX {return 1;}
        let mut count=0;
        self.segments(text,|_,_|{count+=1;true});
        count
    }

    fn point(&self,rows:&[String],x:i64,y:i64)->[i64;2] {
        use unicode_width::UnicodeWidthChar;
        let mut remaining=self.top+(self.height-2-y)/self.line_height;
        if remaining<0 {return [0,0];}
        let column=((x-self.margin).max(0)+self.char_width/2)/self.char_width+if self.wrap==i64::MAX {self.left}else{0};
        for (line,text) in rows.iter().enumerate() {
            let mut target=None;
            if self.wrap==i64::MAX {
                if remaining==0 {target=Some(column);}
                remaining-=1;
            } else {
                self.segments(text,|start,end|{
                    if remaining==0 {target=Some((start+column).min(end));return false;}
                    remaining-=1;true
                });
            }
            if let Some(target)=target {
                let mut column=0;
                for (index,ch) in text.chars().enumerate() {
                    let width=if ch=='\t' {self.tab-column%self.tab}else{ch.width().unwrap_or(1) as i64};
                    if column+width>target {return [line as i64,index as i64];}
                    column+=width;
                }
                return [line as i64,text.chars().count() as i64];
            }
        }
        [rows.len().saturating_sub(1) as i64,rows.last().map_or(0,|s|s.chars().count()) as i64]
    }
}

pub(super) fn scroll<const BAR: bool>(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if BAR && (!t.invoked() || t.member_value("event").is_none()) {return Ok("PASS_THROUGH");}
    let sp=space(run.engine,t).ok_or_else(||ShimError::missing("no text space"))?;
    let lines=run.engine.text_lines(need(run.engine,t)?)?;
    let view=TextView::new(run.engine,sp,t.region,lines.len())?;
    let total:i64=lines.iter().map(|line|view.rows(line)).sum();
    let visible=view.height/view.line_height;
    let max_top=(total-visible/2).max(0);
    let mut left=view.left;
    let delta=if !BAR && (k.contains_key("lines") || !t.invoked()) {
        let lines=integer(k,"lines",1)?;
        if lines==0 {return Ok(CANCELLED);}
        lines.saturating_mul(3)
    } else {
        let Some(event)=t.member_value("event") else {return Ok(CANCELLED);};
        let get=|name,default|event.get(name).and_then(Value::as_i64).unwrap_or(default);
        let x=get("mouse_region_x",0);let y=get("mouse_region_y",0);
        let ex=get("end_mouse_region_x",x);let ey=get("end_mouse_region_y",y);
        if BAR {
            if x<=view.width-12 || x>=view.width-4 || y<=2 || y>=view.height-2 {return Ok("PASS_THROUGH");}
            let available=(view.height-16).max(1);
            let content=(total+visible/2).max(view.top+visible).max(1);
            let bar_height=(visible*available/content).max(20);
            let adjust=(20-visible*available/content).max(0);
            let high=(available-(available-adjust)*view.top/content).clamp(0,view.height);
            let low=(high-bar_height).max(0);
            if event.get("button").and_then(Value::as_str)==Some("MIDDLE") {
                ((low+high)/2-ey).saturating_mul(content)/available
            } else if y<low {visible} else if y>high {-visible}
            else {(y-ey).saturating_mul(content)/available}
        } else {
            let pan=event.get("type").and_then(Value::as_str)==Some("MOUSEPAN");
            let (dx,dy)=if pan {
                ((x-get("prev_mouse_region_x",x))/4,
                    (y-get("prev_mouse_region_y",y))*10/52)
            }else{((ex-x)/view.char_width,(ey-y)/view.line_height)};
            left=if view.wrap==i64::MAX {(left-dx).max(0)}else{0};
            dy
        }
    };
    let new_top=(view.top.saturating_add(delta)).clamp(0,max_top);
    if new_top!=view.top {run.engine.set_i32(sp,"top",new_top as i32)?;}
    if left!=view.left {run.engine.set_i32(sp,"left",left as i32)?;}
    Ok(FINISHED)
}

pub(super) fn cursor<const SELECT: bool>(run:&mut Run<'_>, k:&Map<String,Value>, t:&Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h=need(run.engine,t)?;
    let sp=space(run.engine,t).ok_or_else(||ShimError::missing("no text space"))?;
    let rows=run.engine.text_lines(h)?;
    let view=TextView::new(run.engine,sp,t.region,rows.len())?;
    let event=t.member_value("event");
    if SELECT && (!t.invoked() || event.is_none()) {return Ok("PASS_THROUGH");}
    let coordinate=|axis, fallback|event.and_then(|v|v.get(axis)).and_then(Value::as_i64).unwrap_or(fallback);
    let x=coordinate("mouse_region_x",integer(k,"x",0)?);
    let y=coordinate("mouse_region_y",integer(k,"y",0)?);
    if t.invoked() && x>=view.width-12 {return Ok("PASS_THROUGH");}
    let to=if SELECT {view.point(&rows,coordinate("end_mouse_region_x",x),coordinate("end_mouse_region_y",y))}
        else {view.point(&rows,x,y)};
    let from=if SELECT {
        let value=run.engine.value(h)?;
        let line=value.list("lines").position(|line|line.old()==value.ptr("curl")).unwrap_or(0);
        let col=rows.get(line).map_or(0,|text|text[..text.floor_char_boundary((value.int("curc").max(0) as usize).min(text.len()))].chars().count());
        [line as i64,col as i64]
    } else {to};
    run.engine.apidata_text_cursor(h,from,to,false)?;
    Ok(if SELECT {FINISHED}else{"PASS_THROUGH"})
}

pub(super) fn line_number(run: &mut Run<'_>, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(event) = t.member_value("event") else { return Ok("PASS_THROUGH"); };
    let Some(&digit)=event.get("ascii").and_then(Value::as_str).and_then(|s|
        s.as_bytes().first().filter(|digit|s.len()==1 && digit.is_ascii_digit())) else {return Ok("PASS_THROUGH");};
    let h=need(run.engine,t)?;
    let sp=space(run.engine,t).ok_or_else(||ShimError::missing("no text space"))?;
    if run.engine.value(sp)?.int("showlinenrs")==0 {return Ok("PASS_THROUGH");}
    let rows=run.engine.text_lines(h)?;
    let view=TextView::new(run.engine,sp,t.region,rows.len())?;
    let x=event.get("mouse_region_x").and_then(Value::as_i64).unwrap_or(0);
    let y=event.get("mouse_region_y").and_then(Value::as_i64).unwrap_or(0);
    if x<=2 || x>=view.margin || y<=2 || y>=view.height-2 {return Ok("PASS_THROUGH");}
    let line=run.engine.text_line_jump(digit-b'0').clamp(0,rows.len().saturating_sub(1) as i64);
    let point=[line,0];
    run.engine.apidata_text_cursor(h,point,point,false)?;
    let row:i64=rows.iter().take(line as usize).map(|text|view.rows(text)).sum();
    let visible=view.height/view.line_height;
    if row<view.top || row>=view.top+visible {
        run.engine.set_i32(sp,"top",(row-visible/2).max(0) as i32)?;
    }
    if view.left!=0 {run.engine.set_i32(sp,"left",0)?;}
    Ok(FINISHED)
}

pub(super) fn jump_file(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let mut path=arg(k,"filepath", "")?.to_owned();
    let mut point=[integer(k,"line",0)?,integer(k,"column",0)?];
    if path.is_empty() && let Some(h)=active(run.engine,t) {
        path=run.engine.text_filepath(h)?;
        point=run.engine.apidata_text_positions(h)?[0];
    }
    if path.is_empty() {return Ok(CANCELLED);}
    path=expanded(run.engine,&path)?;
    let Some(space)=space(run.engine,t) else { return Ok(CANCELLED); };
    let mut handle=None;
    for text in run.engine.items(Kind::Text) {
        if run.engine.text_filepath(text)?.as_str()==path {handle=Some(text);break;}
    }
    if handle.is_none() {
        let result=open(run,&Map::from_iter([("filepath".into(),json!(path))]),t,reports)?;
        if result!=FINISHED {return Ok(result);}
        handle=run.engine.ptr(space,"text")?;
    }
    let h=handle.ok_or_else(||ShimError::missing("text file was not loaded"))?;
    run.engine.apidata_text_editor_set_text(space,h)?;
    run.engine.apidata_text_cursor(h,point,point,false)?;
    Ok(FINISHED)
}

pub(super) fn start_find(run: &mut Run<'_>, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let sp = space(run.engine,t).ok_or_else(|| ShimError::missing("no text space"))?;
    if let Some(text) = active(run.engine,t) {
        let [a,b] = run.engine.apidata_text_positions(text)?;
        if a[0] == b[0] && a != b
            && t.region.is_some_and(|h| run.engine.value(h).is_ok_and(|v| v.int("regiontype") == 0))
        {
            let query = run.engine.apidata_text_region(text,None,None,false)?;
            let end = query.floor_char_boundary(query.len().min(255));
            run.engine.set_str(sp,"find_text",&query[..end])?;
        }
    }
    if let Some(area) = t.area { run.engine.apidata_text_search_open(area)?; }
    Ok(FINISHED)
}

pub(super) fn autocomplete(run: &mut Run<'_>, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let h=need(run.engine,t)?;
    let rows=run.engine.text_lines(h)?;
    let [[row,column],_]=run.engine.apidata_text_positions(h)?;
    let identifier=|c:char|c.is_alphanumeric()||c=='_';
    let line=rows.get(row as usize).map_or("",String::as_str);
    let end=line.char_indices().nth(column as usize).map_or(line.len(),|(i,_)|i);
    let prefix=line[..end].rsplit(|c|!identifier(c)).next().unwrap_or("");
    let choices:std::collections::BTreeSet<_>=rows.iter().flat_map(|row|row.split(|c|!identifier(c))).filter(|word|
        word.starts_with(prefix)&&word.len()>prefix.len()&&word.chars().next().is_some_and(|c|!c.is_numeric())
    ).collect();
    let Some(first)=choices.first().copied() else {return Ok(CANCELLED);};
    if choices.len()==1 {
        run.engine.apidata_text_region(h,None,Some(&first[prefix.len()..]),false)?;
        return Ok(FINISHED);
    }
    use ba_core::dom::screen_session::{ScreenEditorOptions,ScreenEditorRequest,ScreenEditorRequestKind};
    let entries=choices.into_iter().map(|word|(word.to_owned(),json!({"text":&word[prefix.len()..]}))).collect();
    run.engine.request_screen_editor(ScreenEditorRequest {
        kind:ScreenEditorRequestKind::Menu,name:"text.insert".into(),area:t.area,position:None,
        options:ScreenEditorOptions::OperatorMenu{entries,region:t.region},
    });
    Ok("RUNNING_MODAL")
}
