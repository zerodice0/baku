use super::*;
use super::super::data_blocks::{operator_bool,operator_string};
use ba_core::dom::screen_session::{ScreenEditorOptions as Options,ScreenEditorRequest,ScreenEditorRequestKind as K};

pub(super) fn window_poll(e:&NativeEngine,t:&Targets,_:&str)->bool { super::layout::window(e,t).is_some() }

pub(super) fn request(e:&mut NativeEngine,t:&Targets,kind:K,name:&str,reports:&mut Vec<String>)->&'static str {
    request_options(e,t,kind,name,Options::None,reports)
}
pub(super) fn request_options(e:&mut NativeEngine,t:&Targets,kind:K,name:&str,options:Options,reports:&mut Vec<String>)->&'static str {
    if name.is_empty() {reports.push("The requested editor action has no name".into());return CANCELLED;}
    let position=super::layout::window_event(e,t);
    if e.request_screen_editor(ScreenEditorRequest {kind,name:name.to_owned(),position,area:t.area,options}) {INTERFACE}
    else {reports.push("This operator needs an attached desktop editor".into());CANCELLED}
}

macro_rules! named {
    ($func:ident,$kind:ident,$property:literal) => {
        pub(super) fn $func(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
            Ok(request(run.engine,t,K::$kind,operator_string(k,$property,"")?,reports))
        }
    };
}
macro_rules! fixed {
    ($func:ident,$kind:ident,$name:literal) => {
        pub(super) fn $func(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
            Ok(request(run.engine,t,K::$kind,$name,reports))
        }
    };
}
named!(menu,Menu,"name");
named!(pie,MenuPie,"name");
named!(popover,Popover,"name");
fixed!(search_menu,Search,"wm.search_menu");
fixed!(search_operator,Search,"wm.search_operator");
fixed!(splash,Panel,"wm.splash");
fixed!(about,Panel,"wm.splash_about");
fixed!(region_menu,Menu,"screen.region_context_menu");
fixed!(workspace_add,Menu,"workspace.add");
fixed!(drivers,Editor,"screen.drivers_editor_show");
fixed!(info_log,Editor,"screen.info_log_show");
pub(super) fn panel(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let options=Options::Panel {keep_open:operator_bool(k,"keep_open",true)?,auto_keymap:operator_bool(k,"auto_keymap",false)?};
    Ok(request_options(run.engine,t,K::Panel,operator_string(k,"name","")?,options,reports))
}
pub(super) fn search_single_menu(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let options=Options::Search {initial_query:operator_string(k,"initial_query","")?.to_owned()};
    Ok(request_options(run.engine,t,K::Search,operator_string(k,"menu_idname","")?,options,reports))
}
pub(super) fn enum_menu<const PIE:bool>(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let Some((owner,path))=super::super::wm_context::property(run.engine,t,k)? else {return Ok("PASS_THROUGH");};
    let items=run.engine.operator_path_enum(owner,path)?;
    let options=Options::Enum {owner,path:path.to_owned(),entries:items.to_vec()};
    let kind=if PIE {K::MenuPie}else{K::Menu};
    let id=if PIE {"wm.context_pie_enum"}else{"wm.context_menu_enum"};
    Ok(request_options(run.engine,t,kind,id,options,reports))
}

pub(super) fn object_mode_or_pie(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let Some(object)=t.active(e) else {reports.push("No active object found".into());return Ok(CANCELLED);};
    let value=e.value(object)?;
    if value.int("type")==25&&value.int("mode")&1==0 {
        e.toggle_authored_object_mode(object,1<<6,false)?;
        return Ok(CANCELLED);
    }
    request(e,t,K::MenuPie,"VIEW3D_MT_object_mode_pie",reports);
    Ok(CANCELLED)
}

pub(super) fn area_options(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    if let (Some(point),Some(screen))=(super::layout::window_event(run.engine,t),super::layout::screen(run.engine,t)) {
        if run.engine.screen_area_neighbors(screen,point)?.is_none() {return Ok(CANCELLED);}
    }
    Ok(request(run.engine,t,K::Menu,"screen.area_options",reports))
}

fn web(e:&mut NativeEngine,t:&Targets,url:&str,reports:&mut Vec<String>)->&'static str {
    if url.is_empty() || url.chars().any(char::is_control) {return CANCELLED;}
    if url.starts_with("http://") || url.starts_with("https://") { request(e,t,K::Url,url,reports) }
    else if !url.contains(':') { request(e,t,K::Url,&format!("https://{url}"),reports) }
    else {reports.push("Only HTTP and HTTPS links can be opened by the desktop editor".into());CANCELLED}
}
pub(super) fn url(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    Ok(web(run.engine,t,operator_string(k,"url","")?,reports))
}
pub(super) fn url_preset(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let name=choice(k,"type","BUG",&["BUG","RELEASE_NOTES","MANUAL","API","FUND","BLENDER","CREDITS","EXTENSIONS"])?;
    let url=match name {
        "BUG"=>"https://projects.blender.org/blender/blender/issues/new",
        "RELEASE_NOTES"=>"https://www.blender.org/download/releases/5-3/",
        "MANUAL"=>"https://docs.blender.org/manual/en/5.3/",
        "API"=>"https://docs.blender.org/api/5.3/",
        "FUND"=>"https://fund.blender.org",
        "BLENDER"=>"https://www.blender.org",
        "CREDITS"=>"https://www.blender.org/about/credits/",
        _=>"https://extensions.blender.org/",
    };
    Ok(web(run.engine,t,url,reports))
}
pub(super) fn doc(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let target=operator_string(k,"doc_id","")?;
    let valid=|s:&str| !s.is_empty() && s.bytes().all(|c|c.is_ascii_alphanumeric()||c==b'_');
    let prefix="https://docs.blender.org/api/5.3";
    let url=if let Some((namespace,field))=target.split_once('.') {
        if !valid(namespace)||!valid(field) {return Ok(CANCELLED);}
        if let Some((namespace,field))=namespace.split_once("_OT_") {
            let ns=namespace.to_ascii_lowercase();
            format!("{prefix}/bpy.ops.{ns}.html#bpy.ops.{ns}.{field}")
        } else if namespace.as_bytes()[0].is_ascii_lowercase() {
            format!("{prefix}/bpy.ops.{namespace}.html#bpy.ops.{namespace}.{field}")
        } else {format!("{prefix}/bpy.types.{namespace}.html#bpy.types.{namespace}.{field}")}
    } else {
        if !valid(target) {return Ok(CANCELLED);}
        format!("{prefix}/bpy.types.{target}.html")
    };
    Ok(web(run.engine,t,&url,reports))
}
pub(super) fn userpref(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let section=operator_string(k,"section","")?;
    let name=if section.is_empty(){"screen.userpref_show".to_owned()}else{format!("screen.userpref_show:{section}")};
    Ok(request(run.engine,t,K::Editor,&name,reports))
}
pub(super) fn project_settings(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let section=operator_string(k,"section","General")?;
    Ok(request(run.engine,t,K::Editor,&format!("screen.project_settings_show:{section}"),reports))
}
