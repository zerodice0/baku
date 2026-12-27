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
fn open_poll(_:&NativeEngine,_:&Targets,_:&str)->bool {true}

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
fn after_move(e:&NativeEngine,data:Handle,f:&LegacyFontEdit,movement:&str)->Rna<usize>{
    let step=match movement {
        "LINE_BEGIN"|"LINE_END"=>Some(0),"PREVIOUS_LINE"=>Some(-1),"NEXT_LINE"=>Some(1),
        "PREVIOUS_PAGE"=>Some(-10),"NEXT_PAGE"=>Some(10),_=>None,
    };
    if let Some(step)=step
        && let Some(index)=e.legacy_font_move_cursor(data,f.cursor,step,movement=="LINE_END")?
    {return Ok(index);}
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
        "PREVIOUS_PAGE"|"NEXT_PAGE"=>{
            let mut pos=line_start;
            for _ in 0..10 {
                if movement=="PREVIOUS_PAGE" {
                    if pos==0 {break;}
                    pos=f.chars[..pos-1].iter().rposition(|c|c.ch=='\n').map_or(0,|i|i+1);
                } else {
                    let Some(next)=f.chars[pos..].iter().position(|c|c.ch=='\n') else {break;};
                    pos+=next+1;
                }
            }
            let end=f.chars[pos..].iter().position(|c|c.ch=='\n').map_or(len,|i|pos+i);
            (pos+p-line_start).min(end)
        }
        _=>p,
    })
}
fn accent(base:char,key:char)->char{
    if let Some((from,to))=match key {
        '`'=>Some(("aeiouAEIOU","àèìòùÀÈÌÒÙ")),
        '\''=>Some(("aeiouyAEIOUY","áéíóúýÁÉÍÓÚÝ")),
        '^'=>Some(("aeiouAEIOU","âêîôûÂÊÎÔÛ")),
        '~'=>Some(("anoANO","ãñõÃÑÕ")),
        '"'=>Some(("aeiouyAEIOU","äëïöüÿÄËÏÖÜ")),
        _=>None,
    }{
        return from.chars().zip(to.chars()).find_map(|(a,b)|(a==base).then_some(b)).unwrap_or(base);
    }
    match (base,key) {
        ('a','o')=>'å',('a','e')=>'æ',('a','-')=>'ª',('A','o')=>'Å',('A','e')=>'Æ',
        ('c',',')=>'ç',('C',',')=>'Ç',('c','|')=>'¢',('c','o')|('o','c')=>'©',
        ('o','/')=>'ø',('O','/')=>'Ø',('o','-')=>'º',('o','e')=>'œ',('O','e')=>'\u{008d}',
        ('o','r')|('r','o')=>'®',('s','s')=>'§',('t','m')=>'™',
        ('1','4')=>'¼',('1','2')=>'½',('3','4')=>'¾',(':','-')|('-',':')=>'÷',
        ('-','|')|('|','-')=>'†',('|','=')|('=','|')=>'‡',('-','+')|('+','-')=>'±',_=>base,
    }
}

fn typed_character(event:&Value)->Option<char>{
    event.get("utf8").or_else(||event.get("text")).and_then(Value::as_str).and_then(|text|text.chars().next())
        .or_else(||{
            let ty=event.get("type")?.as_str()?;
            let modifier=["alt","ctrl","shift"].iter().any(|key|event.get(key).and_then(Value::as_bool)==Some(true));
            (modifier&&matches!(ty,"TAB"|"TABKEY")).then_some('\t')
        })
}

fn one_case(ch:char,upper:bool)->char{
    let simple=|first:Option<char>,second:Option<char>|if second.is_none(){first.unwrap_or(ch)}else{ch};
    if upper{let mut iter=ch.to_uppercase();simple(iter.next(),iter.next())}
    else{let mut iter=ch.to_lowercase();simple(iter.next(),iter.next())}
}
fn open_font(e:&mut NativeEngine,k:&Map<String,Value>)->Rna<&'static str> {
    let filepath=text(k,"filepath","")?;
    // Blender's EXEC path always loads a new ID and preserves the supplied path.
    // File-selector properties do not change background loads.
    boolean(k,"relative_path",true)?;
    boolean(k,"check_existing",false)?;
    for key in FILE_FILTERS {boolean(k,key,false)?;}
    if filepath.is_empty() {return Ok(CANCELLED);}
    let Some(path)=super::super::rna::try_operator_media_file(e,filepath,"font.open")? else {return Ok(CANCELLED);};
    let Ok(data)=std::fs::read(&path) else {return Ok(CANCELLED);};
    let name=ba_blend::font::sfnt_display_name(&data)
        .ok_or_else(||ShimError::unsupported(format!("'filepath' = {filepath:?} is not a supported SFNT, WOFF or WOFF2 font")))?;
    let font=e.create(Kind::Font,&name)?;
    e.set_font_filepath(font,filepath)?;
    // As BKE_vfont_load: saved although nothing points at it yet.
    e.apidata_user_real(font)?;
    Ok(FINISHED)
}

fn publish_selection(e:&mut NativeEngine,t:&Targets,selection:&[LegacyFontChar],primary:bool) {
    use ba_core::dom::screen_session::{ScreenEditorOptions,ScreenEditorRequest,ScreenEditorRequestKind};
    if !selection.is_empty() && e.screen_editor_attached(){
        e.request_screen_editor(ScreenEditorRequest{kind:ScreenEditorRequestKind::Editor,
            name:if primary {"font.primary_selection".into()}else{"font.text_copy".into()},position:None,area:t.area,
            options:ScreenEditorOptions::ClipboardText{text:selection.iter().map(|c|c.ch).collect(),primary}});
    }
}
fn copy_font(e:&mut NativeEngine,t:&Targets,selection:&[LegacyFontChar]){
    if selection.is_empty(){return;}
    e.legacy_font_copy(selection);
    publish_selection(e,t,selection,false);
}

fn edit(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str>{
    if op=="open" { return open_font(e,k); }
    let (object,data)=target(e,t)?;
    if op=="text_insert_unicode" { return Ok("PASS_THROUGH"); }
    // Typed characters take the object's active slot, -1 without one.
    let (slot_material,last_material)={
        let ob=e.value(object)?;
        (ob.int("actcol")-1,(ob.int("totcol")-1).max(0))
    };
    if matches!(op,"textbox_add"|"textbox_remove") {
        let i=(op=="textbox_remove").then(||count(k,"index",0,0,i32::MAX as u32)).transpose()?;
        e.legacy_font_textbox_edit(data,i)?;
        return Ok(FINISHED);
    }
    let mut f=e.legacy_font_edit(data)?;
    let range=f.selection();
    let mut change=false;
    match op {
        "text_copy"=>{copy_font(e,t,&f.chars[range]);return Ok(FINISHED);}
        "text_paste"=>{
            let primary=boolean(k,"selection",false)?;
            let system=t.member_value("font_clipboard")
                .or_else(||primary.then(||t.member_value("primary_clipboard")).flatten());
            let internal=e.legacy_font_paste();
            if let Some(system)=system {
                let Some(value)=system.as_str() else{return Ok(CANCELLED);};
                if let Some(saved)=internal.as_ref().filter(|s|s.iter().map(|c|c.ch).eq(value.chars())){
                    if f.chars.len()-range.len()+saved.len()>=32766{return Ok(CANCELLED);}
                    f.cursor=range.start+saved.len();
                    f.chars.splice(range,saved.iter().copied());
                }else{
                    e.legacy_font_clear_clipboard();
                    let len=value.chars().count();
                    if f.chars.len()-range.len()+len>=32766 || value.len()>32766{return Ok(CANCELLED);}
                    f.cursor=range.start+len;
                    f.chars.splice(range,value.chars().map(|ch|LegacyFontChar{ch,style:0,material:0,kern:0.}));
                }
            }else{
                if primary{return Ok(CANCELLED);}
                let Some(value)=internal else{return Ok(CANCELLED);};
                if f.chars.len()-range.len()+value.len()>=32766{return Ok(CANCELLED);}
                f.cursor=range.start+value.len();
                f.chars.splice(range,value.iter().map(|c|LegacyFontChar{material:c.material.min(last_material),..*c}));
            }
            f.anchor=f.cursor;
            change=true;
        }
        "text_insert" if t.invoked()&&!k.contains_key("text")=>{
            boolean(k,"accent",false)?;
            let event=t.member_value("event");
            if k.contains_key("accent") {
                if f.cursor>0 {e.legacy_font_arm_accent();}
                return Ok(FINISHED);
            }
            if event.is_some_and(|v|v.get("alt").and_then(Value::as_bool)==Some(true)
                && matches!(v.get("type").and_then(Value::as_str),Some("BACK_SPACE"|"BACKSPACEKEY")))
            {
                if f.cursor>0 {e.legacy_font_arm_accent();}
                return Ok("PASS_THROUGH");
            }
            let Some(ch)=event.and_then(typed_character) else{return Ok("PASS_THROUGH");};
            if e.legacy_font_take_accent()&&ch!='\t'{
                if let Some(prev)=f.cursor.checked_sub(1).and_then(|i|f.chars.get_mut(i)) {prev.ch=accent(prev.ch,ch);}
                if !range.is_empty(){f.cursor=range.start;f.chars.drain(range);}
            }else{
                f.cursor=range.start+1;
                let style=LegacyFontChar{ch,kern:0.,material:slot_material,..f.current};
                f.chars.splice(range,std::iter::once(style));
            }
            f.anchor=f.cursor;
            change=true;
        }
        "move"|"move_select"=>{
            let movement=choice(k,"type","LINE_BEGIN",&["LINE_BEGIN","LINE_END","TEXT_BEGIN","TEXT_END","PREVIOUS_CHARACTER","NEXT_CHARACTER","PREVIOUS_WORD","NEXT_WORD","PREVIOUS_LINE","NEXT_LINE","PREVIOUS_PAGE","NEXT_PAGE"])?;
            f.cursor=after_move(e,data,&f,movement)?;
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
                else {!f.chars.iter().any(|c|c.ch.is_ascii_lowercase())};
            if range.is_empty(){return Ok(FINISHED)}
            for c in &mut f.chars[range]{let next=one_case(c.ch,upper);change|=next!=c.ch;c.ch=next;}
        }
        "line_break"=>{
            if f.chars.len()<32765 {
                let material=e.value(object)?.int("actcol")-1;
                f.chars.insert(f.cursor,LegacyFontChar{ch:'\n',kern:0.,material,..f.current});
                f.cursor+=1;
            }
            f.anchor=f.cursor;
            change=true;
        }
        "text_insert"|"text_paste_from_file"=>{
            let file;
            let insert=if op=="text_paste_from_file" {
                let filepath=text(k,"filepath","")?;
                let failed=||ShimError::invalid(format!("Failed to open file '{filepath}'"));
                if filepath.is_empty(){return Err(failed());}
                let path=super::super::rna::try_operator_media_file(e,filepath,"font.text_paste_from_file")?
                    .ok_or_else(failed)?;
                file=std::fs::read_to_string(&path).map_err(|_|failed())?.replace("\r\n","\n");
                file.strip_prefix('\u{feff}').unwrap_or(&file)
            } else {text(k,"text","")?};
            boolean(k,"accent",false)?;
            if op=="text_insert"&&!k.contains_key("text"){return Ok(CANCELLED);}
            // A line break keeps the selected text and only drops the selection.
            let range=if op=="line_break"{f.cursor..f.cursor}else{range};
            let start=range.start;
            let limit=if op=="text_paste_from_file" {
                let limit=32766_usize.saturating_sub(f.chars.len()-range.len());
                if insert.chars().take(limit+1).count()>limit {
                    return Err(ShimError::invalid(format!("File too long {}",text(k,"filepath","")?)));
                }
                limit
            } else {32765_usize.saturating_sub(f.chars.len())};
            let len=insert.chars().take(limit).count();
            let style=if op=="text_paste_from_file"{LegacyFontChar{ch:'\0',style:0,material:0,kern:0.}}
                else{LegacyFontChar{kern:0.,material:slot_material,..f.current}};
            f.chars.splice(range,insert.chars().take(limit).map(|ch|LegacyFontChar{ch,..style}));
            f.cursor=start+len; f.anchor=f.cursor; change=true;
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
            if range.is_empty(){
                return Ok(if n>0 && matches!(kind,"NEXT_WORD"|"PREVIOUS_WORD"){FINISHED}else{CANCELLED});
            }
            if op=="text_cut"{copy_font(e,t,&f.chars[range.clone()]);}
            f.cursor=range.start;f.anchor=f.cursor;f.chars.drain(range);change=true;
        }
        "style_set"|"style_toggle"=>{
            let style=match choice(k,"style","BOLD",&["BOLD","ITALIC","UNDERLINE","SMALL_CAPS"])? {
                "BOLD"=>1,"ITALIC"=>2,"UNDERLINE"=>4,_=>16,
            };
            let on=if op=="style_toggle" {
                f.current.style^=style;
                f.current.style&style!=0
            } else {!boolean(k,"clear",false)?};
            if range.is_empty(){
                if op=="style_toggle"{e.legacy_write_font_edit(data,&f,false)?;}
                return Ok(CANCELLED);
            }
            for c in &mut f.chars[range]{c.style=(c.style&!style)|if on{style}else{0};}
            change=true;
        }
        "change_spacing"=>{
            let delta=number(k,"delta",1.,-f32::MAX as f64,f32::MAX.into())?;
            let range=if range.is_empty() {
                let i=f.cursor.saturating_sub(1);
                i..(i+1).min(f.chars.len())
            }else{range.start.saturating_sub(1)..range.end};
            for c in &mut f.chars[range] {
                let kern=c.kern+delta;
                change|=c.kern!=kern;
                c.kern=kern;
            }
            if !change{return Ok(CANCELLED);}
        }
        "change_character"=>{
            let Some(c)=f.cursor.checked_sub(1).and_then(|i|f.chars.get_mut(i)) else {return Ok(CANCELLED)};
            let delta=k.get("delta").map(|v|v.as_i64().ok_or_else(||ShimError::value(format!("'delta' expects an integer, got {v}")))).transpose()?.unwrap_or(1);
            let scalar=i64::from(u32::from(c.ch)).saturating_add(delta);
            c.ch=u32::try_from(scalar).ok().and_then(char::from_u32).filter(|&c|c!='\0').ok_or_else(||ShimError::value(format!("'delta' = {delta} produces an invalid Unicode character")))?;
            change=true;
        }
        _=>unreachable!(),
    }
    e.legacy_write_font_edit(data,&f,change)?;
    if matches!(op,"move_select"|"select_all"|"select_word") {
        publish_selection(e,t,&f.chars[f.selection()],true);
    }
    Ok(FINISHED)
}

const FILE_FILTERS:&[&str]=&["hide_props_region","filter_blender","filter_backup","filter_image",
    "filter_movie","filter_python","filter_font","filter_sound","filter_text","filter_archive",
    "filter_btx","filter_alembic","filter_usd","filter_obj","filter_volume","filter_blenlib","filter_folder"];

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
    "open"=>["filepath","relative_path","check_existing","hide_props_region","filter_blender","filter_backup",
        "filter_image","filter_movie","filter_python","filter_font","filter_sound","filter_text","filter_archive",
        "filter_btx","filter_alembic","filter_usd","filter_obj","filter_volume","filter_blenlib","filter_folder",
        "filemode","display_type","sort_method"] open_poll;
    "textbox_add"=>[] font_poll;
    "textbox_remove"=>["index"] font_poll;
}
