use super::*;
use std::path::{Path,PathBuf};

pub(super) fn edit_source(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let active=super::buttons::button(t).is_some()||t.member_value("button_operator").is_some()
        ||t.member_value("button_source").is_some()||t.member_value("button_active").and_then(Value::as_bool)==Some(true);
    if !active {reports.push("Active button not found".into());return Ok(CANCELLED);}
    if t.member_value("popup_refresh").and_then(Value::as_bool)==Some(false) {
        reports.push("Cannot edit source in popup regions that does not support refresh.".into());return Ok(CANCELLED);
    }
    let source=t.member_value("button_source");
    let Some((path,line))=source.and_then(|s|s.get("filepath")?.as_str().filter(|p|!p.is_empty())
        .zip(s.get("line")?.as_u64().filter(|&n|n>0))) else {
        reports.push("Active button is not from a script, cannot edit source".into());return Ok(CANCELLED);
    };
    let scene=t.scene(run.engine)?;
    let screen=super::layout::screen(run.engine,t);
    let text_area=screen.and_then(|h|run.engine.collection_items(h,"areas").ok())
        .and_then(|areas|areas.into_iter().find(|&a|run.engine.value(a).is_ok_and(|v|v.int("spacetype")==9)));
    let Some(area)=text_area.or(t.area) else {return Ok(CANCELLED);};
    if text_area.is_none() {run.engine.screen_set_space(area,scene,"TEXT_EDITOR",false,false)?;}
    let region=run.engine.editor_animation_window(area)?;
    let context=Targets {area:Some(area),region,scene:Some(scene),..Default::default()};
    let entry=super::super::run_operator("text.jump_to_file_at_point")
        .ok_or_else(||ShimError::missing("Text Editor navigation"))?;
    let args=Map::from_iter([("filepath".into(),json!(path)),("line".into(),json!(line-1)),("column".into(),json!(0))]);
    (entry.body)(run,&args,&context,reports)
}

fn parse_catalog(bytes:&[u8])->Rna<Map<String,Value>> {
    let error=||ShimError::invalid("invalid gettext MO catalog");
    let le=match bytes.get(..4) {
        Some([0xde,0x12,0x04,0x95])=>true,
        Some([0x95,0x04,0x12,0xde])=>false,
        _=>return Err(error()),
    };
    let read=|offset:usize|->Option<usize>{
        let buf=bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(buf) }else{u32::from_be_bytes(buf)} as usize)
    };
    if read(4).ok_or_else(error)? >> 16 > 1 {return Err(error());}
    let n=read(8).ok_or_else(error)?;
    let src=read(12).ok_or_else(error)?;
    let dst=read(16).ok_or_else(error)?;
    for start in [src,dst] {
        if n>bytes.len().saturating_sub(start)/8 {return Err(error());}
    }
    let read_string=|table:usize,i:usize|->Option<&str>{
        let entry=table+i*8;
        let len=read(entry)?;
        let at=read(entry+4)?;
        std::str::from_utf8(bytes.get(at..at.checked_add(len)?)?).ok()
    };
    let mut messages=Map::new();
    for i in 0..n {
        let msgid=read_string(src,i).ok_or_else(error)?.split('\0').next().unwrap_or("");
        let translate=read_string(dst,i).ok_or_else(error)?.split('\0').next().unwrap_or("");
        if !msgid.is_empty()&&!translate.is_empty() {
            messages.insert(msgid.into(),Value::String(translate.into()));
        }
    }
    Ok(messages)
}

fn locale_component(s:&str)->bool {!s.is_empty()&&s.bytes().all(|c|c.is_ascii_alphanumeric()||matches!(c,b'_'|b'@'|b'-'))}
fn automatic_locale()->String {
    for key in ["LC_ALL","LC_MESSAGES","LANG"] {
        if let Ok(raw)=std::env::var(key) {
            let (head,modifier)=raw.split_once('@').map_or((raw.as_str(),None),|(a,b)|(a,Some(b)));
            let lang=head.split('.').next().unwrap_or_default();
            if matches!(lang,"C"|"POSIX") {return "en_US".into();}
            let locale=modifier.map_or_else(||lang.to_owned(),|m|format!("{lang}@{m}"));
            if locale_component(&locale) {return locale;}
        }
    }
    "en_US".into()
}
fn locale_path(root:&Path,locale:&str)->PathBuf {root.join(locale).join("LC_MESSAGES").join("blender.mo")}

pub(super) fn reload_translation(run:&mut Run<'_>,_:&Map<String,Value>,_:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if run.policy.confined() || run.policy.rollback {return Err(ShimError::read_only("cannot reload session preferences"));}
    let language=run.engine.user_language()?;
    let locale=if language=="DEFAULT" {automatic_locale()}else{language.to_owned()};
    let mut messages=Map::new();
    if locale!="en_US" {
        let roots=std::env::var_os("BAKU_LOCALE_DIR").map(PathBuf::from).into_iter().chain([
            ba_protocol::platform::config_dir().join("locale"),
            PathBuf::from("/usr/share/blender/5.3/datafiles/locale"),
            PathBuf::from("/usr/local/share/blender/5.3/datafiles/locale"),
        ]);
        let fallback=locale.split(['_','-','@']).next().filter(|&s|s!=locale).unwrap_or(&locale);
        for root in roots {
            if let Some(path)=[locale.as_str(),fallback].into_iter().map(|s|locale_path(&root,s)).find(|p|p.is_file()) {
                let path=path.to_str().ok_or_else(||ShimError::value("locale path must be UTF-8"))?;
                let bytes=run.jail.read_bytes("read_bytes",path,0,None,run.max_array_length,run.max_heap_bytes)
                    .map_err(|e|ShimError::value(e.message))?;
                messages=parse_catalog(&bytes)?;
                break;
            }
        }
    }
    run.engine.set_translation_catalog(locale,messages);
    Ok(FINISHED)
}
