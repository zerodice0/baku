use ba_commands::Admitted;
use ba_core::dom::{AnimationEditorRequest, NativeEngine, outliner_tree::OutlinerRequest,
    screen_session::{ScreenEditorOptions,ScreenEditorRequestKind}};
use serde_json::{Value, json};

pub(super) fn admit(admitted: Admitted, studio: bool) -> Admitted {
    let admitted = admitted.queued();
    if studio && admitted.cmd() == "script.run" {
        admitted.inline_script_result()
    } else {
        admitted
    }
}

pub(crate) fn running_jobs(engine: &NativeEngine) -> Vec<Value> {
    engine.session_jobs().map(|job| json!({
        "id":job.id,"operator":job.operator,"progress":job.progress
    })).collect()
}

pub(crate) fn editor_requests(engine: &mut NativeEngine) -> Vec<Value> {
    let mut requests = Vec::new();
    if let Some((object,groups))=engine.take_weight_group_menu()
        && let Ok(object)=engine.id_session_uid(object) {
        requests.push(json!({"source":"screen","kind":"MENU","name":"paint.weight_group_menu",
            "data":{"object":object,"groups":groups.as_ref()}}));
    }
    while let Some(request) = engine.take_screen_editor_request() {
        if let ScreenEditorOptions::ClipboardText {text,primary}=request.options {
            requests.push(json!({"source":"screen","kind":"COPY_TEXT","name":request.name,"data":{"text":text,"primary":primary}}));
            continue;
        }
        use ScreenEditorRequestKind::*;
        let (kind,data) = match request.options {
            ScreenEditorOptions::FluidPreset {object,name}=>{
                let Ok(object)=engine.id_session_uid(object)else{continue;};
                ("FLUID_PRESET",json!({"object":object,"name":name}))
            }
            ScreenEditorOptions::OperatorMenu {entries,region}=>("OPERATOR_MENU",json!({
                "entries":entries,"region":region.map(|region|region.token())
            })),
            ScreenEditorOptions::OperatorForm {title,submit,fields,properties,region,target}=>("OPERATOR_FORM",json!({
                "title":title,"submit":submit,"fields":fields,"properties":properties,
                "region":region.map(|r|r.token()),"target":target.and_then(|t|engine.id_session_uid(t).ok()),"focus":true
            })),
            ScreenEditorOptions::OperatorFile {title,properties,region,target}=>("OPERATOR_FILE",json!({
                "title":title,"mode":"open","properties":properties,
                "region":region.map(|r|r.token()),"target":engine.id_session_uid(target).ok()
            })),
            options=>{
                let kind=match request.kind {
                    Menu=>"MENU",MenuPie=>"MENU_PIE",Panel=>"PANEL",Popover=>"POPOVER",
                    Search=>"SEARCH",Url=>"URL",Editor=>"EDITOR",FluidPreset=>"FLUID_PRESET",
                };
                let data=match options {
                    ScreenEditorOptions::Panel {keep_open,auto_keymap}=>json!({"keep_open":keep_open,"auto_keymap":auto_keymap}),
                    ScreenEditorOptions::Search {initial_query}=>json!({"initial_query":initial_query}),
                    _=>Value::Null,
                };
                (kind,data)
            }
        };
        let area_index = request.area.and_then(|area| {
            let screen = engine.screen_active(engine.screen_window())?;
            engine.collection_items(screen, "areas").ok()?.into_iter().position(|item| item == area)
        });
        requests.push(json!({"source":"screen", "kind":kind,"name":request.name,
            "position":request.position,"area":request.area.map(|area|area.token()),"area_index":area_index,"data":data}));
    }
    while let Some(request) = engine.take_outliner_request() {
        use OutlinerRequest::*;
        requests.push(match request {
            FocusFilter { area, header, space } => json!({"source":"outliner","kind":"FOCUS_FILTER","area":area.token(),"data":{"region":header.token(),"space":space.token()}}),
            OpenOrphans { scene } => {
                let Ok(scene)=engine.id_session_uid(scene)else{continue;};
                json!({"source":"outliner","kind":"OPEN_ORPHANS","data":{"scene":scene}})
            }
            RelocateId { id } => {
                let Ok(id)=engine.id_session_uid(id)else{continue;};
                json!({"source":"outliner","kind":"RELOCATE_ID","data":{"id":id}})
            }
            RelocateLibrary { library } => {
                let Ok(library)=engine.id_session_uid(library)else{continue;};
                json!({"source":"outliner","kind":"RELOCATE_LIBRARY","data":{"library":library}})
            }
        });
    }
    while let Some(request) = engine.take_animation_editor_request() {
        use AnimationEditorRequest::*;
        requests.push(match request {
            FocusChannelFilter { area, region } => json!({"source":"animation","kind":"FOCUS_FILTER","area":area.token(),"data":{"region":region.token()}}),
            EditDriver { pointer, property, index } => {
                let pointer=match engine.value(pointer) {
                    Ok(value) if value.field("id.name").is_some()=>match engine.id_session_uid(pointer){Ok(uid)=>uid,Err(_)=>continue},
                    Ok(_)=>pointer.token(),
                    Err(_)=>continue,
                };
                json!({"source":"animation","kind":"EDIT_DRIVER","data":{"pointer":pointer,"property":property.as_ref(),"index":index}})
            }
            BakeSound { area, region, properties } => json!({"source":"animation","kind":"BAKE_SOUND","area":area.token(),"data":{"region":region.token(),"properties":properties}}),
        });
    }
    while let Some(request) = engine.take_file_editor_request() {
        requests.push(json!({"source":"file","kind":request.kind,"name":request.operator,
            "data":{"properties":request.properties,"title":request.title,"mode":request.mode,"filepath":request.filepath}}));
    }
    requests
}
