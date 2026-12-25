//! Text edit operations on UTF-8 Curve bodies and their per-character SDNA formats.
use super::{Handle, Kind, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, count, number};
use super::armature_edit::{CANCELLED, FINISHED, boolean, text};
use ba_core::dom::{LegacyFontChar, LegacyFontEdit};

fn target(e:&NativeEngine,t:&Targets)->Rna<(Handle,Handle)> {
    let object=t.active(e).ok_or_else(||ShimError::invalid("no active font object"))?;
    let data=e.ptr(object,"data")?.ok_or_else(||ShimError::invalid("no active font datablock"))?;
    Ok((object,data))
}
fn font_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    target(e,t).is_ok_and(|(ob,data)|e.value(ob).is_ok_and(|v|v.int("type")==4&&v.ptr("id.lib")==0)
        &&e.value(data).is_ok_and(|v|v.ptr("id.lib")==0))
}
fn edit_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {mode=="EDIT"&&font_poll(e,t,mode)}

fn word_next(chars:&[LegacyFontChar], i:usize)->usize {
    let mut i=i;
    let is_word = |c:char| c.is_alphanumeric()||c=='_';
    if i<chars.len()&&is_word(chars[i].ch) {while i<chars.len()&&is_word(chars[i].ch){i+=1;}}
    else if i<chars.len()&&!chars[i].ch.is_whitespace() {i+=1;}
    while i<chars.len()&&chars[i].ch.is_whitespace(){i+=1;}
    i
}
fn word_previous(chars:&[LegacyFontChar],i:usize)->usize {
    let mut i=i;let is_word=|c:char|c.is_alphanumeric()||c=='_';
    while i>0&&chars[i-1].ch.is_whitespace(){i-=1;}
    if i>0&&is_word(chars[i-1].ch) {while i>0&&is_word(chars[i-1].ch){i-=1;}}
    else {i=i.saturating_sub(1);}
    i
}
fn after_move(f:&LegacyFontEdit,movement:&str)->Rna<usize>{
    let p=f.cursor;let len=f.chars.len();
    let line_start=f.chars[..p].iter().rposition(|c|c.ch=='\n').map_or(0,|i|i+1);
    let line_end=f.chars[p..].iter().position(|c|c.ch=='\n').map_or(len,|i|p+i);
    Ok(match movement {
        "TEXT_BEGIN"=>0,"TEXT_END"=>len,"LINE_BEGIN"=>line_start,"LINE_END"=>line_end,
        "PREVIOUS_CHARACTER"=>p.saturating_sub(1),"NEXT_CHARACTER"=>(p+1).min(len),
        "PREVIOUS_WORD"=>word_previous(&f.chars,p),"NEXT_WORD"=>word_next(&f.chars,p),
        "PREVIOUS_LINE" if line_start>0=>{
            let end=line_start-1;
            let start=f.chars[..end].iter().rposition(|c|c.ch=='\n').map_or(0,|i|i+1);
            (start+p-line_start).min(end)
        }
        "NEXT_LINE" if line_end<len=>{
            let start=line_end+1;
            let end=f.chars[start..].iter().position(|c|c.ch=='\n').map_or(len,|i|start+i);
            (start+p-line_start).min(end)
        }
        "PREVIOUS_LINE"|"NEXT_LINE"=>p,
        _=>return Err(ShimError::unsupported(format!("'type' = '{movement}' requires laid-out text pages"))),
    })
}
fn one_case(ch:char,upper:bool)->char{
    let simple=|first:Option<char>,second:Option<char>|if second.is_none(){first.unwrap_or(ch)}else{ch};
    if upper{let mut iter=ch.to_uppercase();simple(iter.next(),iter.next())}
    else{let mut iter=ch.to_lowercase();simple(iter.next(),iter.next())}
}
fn explicit_path(e:&NativeEngine,k:&Map<String,Value>,op:&str)->Rna<std::path::PathBuf> {
    let path=text(k,"filepath","")?;
    if path.is_empty() { return Err(ShimError::unsupported("'filepath' = '' would open a file selector")); }
    super::super::rna::resolve_operator_media_path(e,path,op)
}

fn open_font(e:&mut NativeEngine,k:&Map<String,Value>)->Rna<&'static str> {
    let path=explicit_path(e,k,"font.open")?;
    let path_text=path.to_str().ok_or_else(||ShimError::value("'filepath' is not UTF-8"))?;
    let relative=boolean(k,"relative_path",true)?;
    let current=e.file_path();
    let base=std::path::Path::new(&current).parent().filter(|_|!current.is_empty());
    if boolean(k,"check_existing",false)? && e.items(Kind::Font).into_iter().any(|h|e.font_filepath(h).is_ok_and(|f|{
        if let Some(rel)=f.strip_prefix("//") {
            base.is_some_and(|base| std::fs::canonicalize(base.join(rel)).is_ok_and(|file|file==path))
        } else {
            f==path_text || std::fs::canonicalize(f).is_ok_and(|file|file==path)
        }
    })) {
        return Ok(FINISHED);
    }
    let data=std::fs::read(&path).map_err(|err|ShimError::value(format!("'filepath' = {path_text:?}: {err}")))?;
    let name=ba_blend::font::sfnt_display_name(&data)
        .ok_or_else(||ShimError::unsupported(format!("'filepath' = {path_text:?} is not a supported SFNT font")))?;
    let stored=if relative {
        base.and_then(|base|path.strip_prefix(base).ok())
            .map_or_else(||path_text.to_owned(),|suffix|format!("//{}",suffix.display()))
    } else { path_text.to_owned() };
    let font=e.create(Kind::Font,&name)?;
    e.set_font_filepath(font,&stored)?;
    Ok(FINISHED)
}

fn edit(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str>{
    if op=="open" { return open_font(e,k); }
    let (_,data)=target(e,t)?;
    if op=="text_insert_unicode" { return Ok("PASS_THROUGH"); }
    if op=="text_copy" { return Ok(FINISHED); }
    if op=="text_paste" {
        boolean(k,"selection",false)?;
        return Ok(CANCELLED);
    }
    if matches!(op,"textbox_add"|"textbox_remove") {
        let i=(op=="textbox_remove").then(||count(k,"index",0,0,i32::MAX as u32)).transpose()?;
        return Ok(if e.legacy_font_textbox_edit(data,i)? {FINISHED}else{CANCELLED});
    }
    let mut f=e.legacy_font_edit(data)?;
    let range=f.selection();
    let mut change=false;
    match op {
        "move"|"move_select"=>{
            let movement=choice(k,"type","LINE_BEGIN",&["LINE_BEGIN","LINE_END","TEXT_BEGIN","TEXT_END","PREVIOUS_CHARACTER","NEXT_CHARACTER","PREVIOUS_WORD","NEXT_WORD","PREVIOUS_LINE","NEXT_LINE","PREVIOUS_PAGE","NEXT_PAGE"])?;
            f.cursor=after_move(&f,movement)?;
            if op=="move" {f.anchor=f.cursor;}
            if let Some(c)=f.cursor.checked_sub(1).and_then(|p|f.chars.get(p)) {f.current=*c;f.current.kern=0.;}
        }
        "select_all"=>{f.anchor=0;f.cursor=f.chars.len();}
        "select_word"=>{
            if f.chars.is_empty(){return Ok(CANCELLED)}
            let p=f.cursor.min(f.chars.len()-1);
            let class=|c:char| if c.is_alphanumeric()||c=='_' {0}else if c.is_whitespace(){1}else{2};
            let kind=class(f.chars[p].ch);
            f.anchor=f.chars[..p].iter().rposition(|c|class(c.ch)!=kind).map_or(0,|i|i+1);
            f.cursor=f.chars[p..].iter().position(|c|class(c.ch)!=kind).map_or(f.chars.len(),|i|p+i);
        }
        "case_set"|"case_toggle"=>{
            let upper=if op=="case_set" {choice(k,"case","LOWER",&["LOWER","UPPER"])?=="UPPER"}
                else {f.chars.get(range.start).is_some_and(|c|c.ch.is_lowercase())};
            if range.is_empty(){return Ok(CANCELLED)}
            for c in &mut f.chars[range]{let next=one_case(c.ch,upper);change|=next!=c.ch;c.ch=next;}
        }
        "text_insert"|"line_break"|"text_paste_from_file"=>{
            let file;
            let insert=if op=="line_break"{"\n"}else if op=="text_paste_from_file" {
                let path=explicit_path(e,k,"font.text_paste_from_file")?;
                file=std::fs::read_to_string(&path).map_err(|err|ShimError::value(format!("'filepath' = {:?}: {err}",path.display())))?.replace("\r\n","\n");
                file.strip_prefix('\u{feff}').unwrap_or(&file)
            } else {text(k,"text","")?};
            if boolean(k,"accent",false)?{return Err(ShimError::unsupported("'accent' = true requires the character composition table"));}
            if insert.is_empty(){return Ok(CANCELLED)}
            let start=range.start;
            let style=LegacyFontChar{kern:0.,..f.current};
            f.chars.splice(range,insert.chars().map(|ch|LegacyFontChar{ch,..style}));
            f.cursor=start+insert.chars().count(); f.anchor=f.cursor; change=true;
        }
        "delete"|"text_cut"=>{
            let kind=if op=="text_cut" {"SELECTION"} else {choice(k,"type","PREVIOUS_CHARACTER",&["NEXT_CHARACTER","PREVIOUS_CHARACTER","NEXT_WORD","PREVIOUS_WORD","SELECTION","NEXT_OR_SELECTION","PREVIOUS_OR_SELECTION"])?};
            let p=f.cursor;let n=f.chars.len();
            let range= match kind {
                "SELECTION"=>range,
                "NEXT_OR_SELECTION"|"PREVIOUS_OR_SELECTION" if !range.is_empty()=>range,
                "NEXT_CHARACTER"|"NEXT_OR_SELECTION"=>p..(p+1).min(n),
                "PREVIOUS_CHARACTER"|"PREVIOUS_OR_SELECTION"=>p.saturating_sub(1)..p,
                "NEXT_WORD"=>p..word_next(&f.chars,p),
                "PREVIOUS_WORD"=>word_previous(&f.chars,p)..p,
                _=>unreachable!(),
            };
            if range.is_empty(){return Ok(CANCELLED)}
            f.cursor=range.start;f.anchor=f.cursor;f.chars.drain(range);change=true;
        }
        "style_set"|"style_toggle"=>{
            let style=match choice(k,"style","BOLD",&["BOLD","ITALIC","UNDERLINE","SMALL_CAPS"])? {
                "BOLD"=>1,"ITALIC"=>2,"UNDERLINE"=>4,_=>16,
            };
            let on=if op=="style_set"{!boolean(k,"clear",false)?}else{
                if range.is_empty(){f.current.style&style==0}
                else{!f.chars[range.clone()].iter().all(|c|c.style&style!=0)}
            };
            let apply=|c:&mut LegacyFontChar|c.style=(c.style&!style)|if on{style}else{0};
            apply(&mut f.current);
            if !range.is_empty(){for c in &mut f.chars[range]{apply(c);}change=true;}
        }
        "change_character"|"change_spacing"=>{
            let Some(c)=f.cursor.checked_sub(1).and_then(|i|f.chars.get_mut(i)) else {return Ok(CANCELLED)};
            if op=="change_character" {
                let delta=k.get("delta").map(|v|v.as_i64().ok_or_else(||ShimError::value(format!("'delta' expects an integer, got {v}")))).transpose()?.unwrap_or(1);
                let scalar=i64::from(u32::from(c.ch)).saturating_add(delta);
                c.ch=u32::try_from(scalar).ok().and_then(char::from_u32).filter(|&c|c!='\0').ok_or_else(||ShimError::value(format!("'delta' = {delta} produces an invalid Unicode character")))?;
            }else{
                let delta=number(k,"delta",1.,-f32::MAX as f64,f32::MAX.into())?;
                c.kern=(c.kern+delta).clamp(-20.,20.);
            }
            change=true;
        }
        _=>unreachable!(),
    }
    e.legacy_write_font_edit(data,&f,change)?;
    Ok(FINISHED)
}

macro_rules! ops{
    ($($id:literal => [$($key:literal),*] $poll:ident;)*)=>{
        pub(super) const OPS:&[Op]=&[$(Op{id:concat!("font.",$id),keys:&[$($key),*],poll:$poll,run:|e,k,t,_|edit(e,k,t,$id)}),*];
    };
}
ops!{
    "case_set"=>["case"] edit_poll;
    "case_toggle"=>[] edit_poll;
    "change_character"=>["delta"] edit_poll;
    "change_spacing"=>["delta"] edit_poll;
    "delete"=>["type"] edit_poll;
    "line_break"=>[] edit_poll;
    "move"=>["type"] edit_poll;
    "move_select"=>["type"] edit_poll;
    "select_all"=>[] edit_poll;
    "select_word"=>[] edit_poll;
    "style_set"=>["style","clear"] edit_poll;
    "style_toggle"=>["style"] edit_poll;
    "text_insert"=>["text","accent"] edit_poll;
    "text_insert_unicode"=>[] edit_poll;
    "text_copy"=>[] edit_poll;
    "text_cut"=>[] edit_poll;
    "text_paste"=>["selection"] edit_poll;
    "text_paste_from_file"=>["filepath"] edit_poll;
    "open"=>["filepath","check_existing","relative_path"] font_poll;
    "textbox_add"=>[] font_poll;
    "textbox_remove"=>["index"] font_poll;
}
