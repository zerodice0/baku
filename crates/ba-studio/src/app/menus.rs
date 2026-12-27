use super::{Action,layout::Snapshot};
use crate::{layout_data::pie,theme};
use egui::Ui;
use serde_json::{Value,json};
use std::{collections::{HashMap,HashSet},sync::LazyLock};

const SOURCE:&str=include_str!("../menu_data.tsv");
const OPERATORS:&str=include_str!("../operator_data.tsv");

#[derive(Clone,Copy)]
struct Entry { kind:&'static str,id:&'static str,label:&'static str,exec:&'static str,params:&'static str }

struct Menu { label:&'static str,entries:Vec<Entry> }
struct Catalog {
    menus:HashMap<&'static str,Menu>,
    ops:HashMap<&'static str,(&'static str,&'static str)>,
}

static CATALOG:LazyLock<Catalog>=LazyLock::new(|| {
    let mut menus=HashMap::new();let mut group="";
    for row in SOURCE.lines() {
        let fields:Vec<_>=row.split('\t').collect();
        if fields[0]=="GROUP" {
            group=fields[1];menus.insert(group,Menu{label:fields.get(2).copied().unwrap_or_default(),entries:Vec::new()});
        } else {
            let [kind,id,label,exec,params]=fields[..] else {continue;};
            menus.get_mut(group).unwrap().entries.push(Entry{kind,id,label,exec,params});
        }
    }
    let ops=OPERATORS.lines().filter_map(|line| {
        let (id,fields)=line.split_once('\t')?;
        let (label,props)=fields.split_once('\t')?;
        Some((id,(label,props)))
    }).collect();
    Catalog{menus,ops}
});

pub(crate) fn title(name:&str)->String {
    name.rsplit('.').next().unwrap_or(name).split('_').map(|word| {
        let mut ch=word.chars();ch.next().map(|first|first.to_uppercase().chain(ch).collect::<String>()).unwrap_or_default()
    }).collect::<Vec<_>>().join(" ")
}

pub(crate) fn operator_title(id:&str)->String { CATALOG.ops.get(id).map_or_else(||title(id),|(label,_)|(*label).to_owned()) }

pub(super) fn search_entries(area:usize,state:&Snapshot,menu:Option<&str>,developer:bool)->Vec<(Action,String)> {
    fn collect(id:&str,area:usize,state:&Snapshot,seen:&mut HashSet<String>,rows:&mut Vec<(Action,String)>,parent:&str,alias:Option<&str>) {
        if !seen.insert(id.to_owned()) {return;}
        let Some(menu)=CATALOG.menus.get(id) else {return;};
        let name=alias.unwrap_or(menu.label);
        let path=if name.is_empty(){parent.to_owned()}else if parent.is_empty(){name.to_owned()}else{format!("{parent} › {name}")};
        let qualify=|label:&str|if path.is_empty(){label.to_owned()}else{format!("{path} › {label}")};
        for &entry in &menu.entries {
            if !conditional(entry,state){continue;}
            let label=if entry.label.is_empty(){operator_title(entry.id)}else{entry.label.to_owned()};
            match entry.kind {
                "MENU"=>collect(entry.id,area,state,seen,rows,&path,(!entry.label.is_empty()).then_some(entry.label)),
                "MENU_CONTENTS"=>collect(entry.id,area,state,seen,rows,&path,Some("")),
                "OPERATOR" if !entry.id.starts_with("wm.search")&&entry.id.contains('.')=>
                    rows.push((action(entry,area),qualify(&label))),
                "OPERATOR_ENUM"|"OPERATOR_MENU_ENUM"=>{
                    let base=action(entry,area);
                    if let Some(prop)=base.args["property"].as_str()
                        && let (Some(items),_)=operator_schema(entry.id)
                        && let Some(variants)=items[prop].as_array()
                    {
                        rows.extend(variants.iter().filter_map(Value::as_str).map(|variant| {
                            let mut action=base.clone();
                            action.args=json!({(prop):variant});
                            (action,qualify(&format!("{label} › {}",title(variant))))
                        }));
                    }
                }
                _=>{}
            }
        }
    }
    let mut rows=Vec::new();
    let mut seen=HashSet::new();
    let space=state.areas.get(area).map_or("",|surface|surface.kind.as_str());
    if let Some(menu)=menu {
        collect(menu,area,state,&mut seen,&mut rows,"",Some(""));
        return rows;
    }
    let prefix=match space {
        "VIEW_3D"=>"VIEW3D_MT_", "IMAGE_EDITOR"=>"IMAGE_MT_", "NODE_EDITOR"=>"NODE_MT_",
        "DOPESHEET_EDITOR"=>"DOPESHEET_MT_", "GRAPH_EDITOR"=>"GRAPH_MT_", "NLA_EDITOR"=>"NLA_MT_",
        "SEQUENCE_EDITOR"=>"SEQUENCER_MT_", "OUTLINER"=>"OUTLINER_MT_", "CLIP_EDITOR"=>"CLIP_MT_",
        "TEXT_EDITOR"=>"TEXT_MT_", "FILE_BROWSER"=>"FILEBROWSER_MT_", "CONSOLE"=>"CONSOLE_MT_", _=>"",
    };
    if !developer {
        for root in ["TOPBAR_MT_file","TOPBAR_MT_edit","TOPBAR_MT_render","TOPBAR_MT_window","TOPBAR_MT_help"] {
            collect(root,area,state,&mut seen,&mut rows,"",None);
        }
        if !prefix.is_empty() {
            let mut roots:Vec<_>=CATALOG.menus.keys().copied().filter(|id|id.starts_with(prefix)).collect();
            roots.sort_unstable_by_key(|&id|(id.matches('_').count(),id));
            for root in roots{collect(root,area,state,&mut seen,&mut rows,"",None);}
        }
    }
    if developer||rows.is_empty() {
        rows.extend(operator_search("",space,&state.mode,developer).into_iter()
            .map(|(id,title)|(Action::new(id,json!({}),area,"INVOKE_DEFAULT"),title)));
    }
    rows.sort_unstable_by(|(a,at),(b,bt)|at.cmp(bt).then_with(||a.id.cmp(&b.id)));
    rows.dedup_by(|(a,at),(b,bt)|at==bt&&a.id==b.id&&a.args==b.args);
    rows
}

pub(crate) fn operator_search(query:&str,space:&str,mode:&str,developer:bool)->Vec<(&'static str,String)> {
    let q=query.to_ascii_lowercase();
    let words:Vec<_>=q.split_whitespace().collect();
    let base=match space {
        "VIEW_3D"=> &["view3d","object","transform","mesh","pose","sculpt","curve","paint","grease_pencil"][..],
        "IMAGE_EDITOR"=>&["image","uv","paint","mask","transform"],"NODE_EDITOR"=>&["node"],
        "DOPESHEET_EDITOR"=>&["action","anim","marker","transform"],"GRAPH_EDITOR"=>&["graph","anim","marker","transform"],
        "NLA_EDITOR"=>&["nla","anim","marker","transform"],"CLIP_EDITOR"=>&["clip","mask","transform"],
        "SEQUENCE_EDITOR"=>&["sequencer","marker","transform"],"TEXT_EDITOR"=>&["text"],"CONSOLE"=>&["console"],
        "OUTLINER"=>&["outliner"],"PROPERTIES"=>&["buttons","object","material"],"FILE_BROWSER"=>&["file","asset"],
        _=>&[],
    };
    let mut result=Vec::new();
    for (&id,&(label,_)) in &CATALOG.ops {
        let (module,_)=id.split_once('.').unwrap();
        if !developer && !base.contains(&module) && !matches!(module,"wm"|"screen"|"ed"|"render"|"workspace") {continue;}
        if module=="mesh"&&!mode.starts_with("EDIT")&&!id.ends_with("_add") {continue;}
        let haystack=label.to_ascii_lowercase();
        if words.iter().all(|w|haystack.contains(w)||id.contains(w)) {
            let rank=if haystack==q {0} else if haystack.starts_with(&q) {1} else {2};
            result.push((rank,id,label.to_owned()));
        }
    }
    result.sort_by(|a,b|(a.0,a.2.as_str()).cmp(&(b.0,b.2.as_str())));
    result.into_iter().map(|(_,id,label)|(id,label)).collect()
}

fn action(entry:Entry,area:usize)->Action {
    let exec=if entry.exec.is_empty() {"INVOKE_DEFAULT"} else {entry.exec};
    Action::new(entry.id,serde_json::from_str(entry.params).expect("authored menu arguments"),area,exec)
}

fn conditional(entry:Entry,state:&Snapshot)->bool {
    if matches!(entry.id,"wm.search_operator"|"wm.operator_cheat_sheet")&&!state.developer {return false;}
    if entry.id=="wm.url_open"&&entry.label.starts_with("Developer")&&!state.developer {return false;}
    if entry.label=="Python API Reference"&&!state.developer {return false;}
    if entry.id=="wm.console_toggle"&&!cfg!(windows) {return false;}
    if entry.id=="wm.set_stereo_3d"&&!state.multiview {return false;}
    if entry.label.starts_with("Render Sequencer")&&!state.areas.iter().any(|a|a.kind=="SEQUENCE_EDITOR") {return false;}
    if entry.id=="wm.read_factory_settings"&&!entry.label.is_empty() {return false;}
    true
}

/// Blender's menu class, drawn from its record.
pub(super) fn menu(ui:&mut Ui,id:&str,area:usize,client:&mut crate::client::Client,picked:&mut Option<Action>) {
    theme::menus(ui);
    let mut cx=crate::editor::Cx{client,area,host:Vec::new()};
    let (shown,selection)=crate::layout_data::menu(ui,&mut cx,id);
    if let Some(selection)=selection {
        let mut action=Action::new(&selection.id,selection.args,area,selection.exec);
        action.members=selection.context;
        *picked=Some(action);
        ui.close();
    }
    if !shown {ui.weak("(empty)");}
}

/// Enum items and editable defaults recorded from the operator's Blender RNA.
pub(crate) fn operator_schema(id:&str)->(Option<Value>,Value) {
    let Some((_,props))=CATALOG.ops.get(id) else {return (None,json!({}));};
    let [defaults,enums]:[Value;2]=serde_json::from_str(props).expect("authored operator metadata");
    (Some(enums),defaults)
}

/// The title and slots of a pie: the menu class's record, or the choices the
/// request itself carries. The record is returned to draw slots with layouts. `None` while the
/// record is on its way.
pub(super) fn pie_choices(id:&str,area:usize,cx:&mut crate::editor::Cx<'_>,data:&Value)
    ->Option<(String,Vec<super::pie::Choice>,Option<pie::Menu>)>
{
    let run=|action:Action|pie::Pick::Run(crate::layout_data::Action{id:action.id,args:action.args,exec:action.exec,context:action.members});
    let enum_choice=|path:&str,value:&str,label:String|{
        Some((label,run(Action::new("wm.context_set_enum",json!({"data_path":path,"value":value}),area,"EXEC_DEFAULT"))))
    };
    if id=="wm.operator_pie_enum"{
        let value=&data["value"];
        let options=value[0].as_str().into_iter().flat_map(|path|value[1].as_array().into_iter().flatten()
            .filter_map(move |option|option[0].as_str().map(|value|enum_choice(path,value,title(value))))).collect();
        return Some(("Choose an Option".into(),options,None));
    }
    if id=="wm.toolbar_fallback_pie"{
        let value=&data["tools"];
        let mut options=vec![enum_choice("tool_settings.workspace_tool_type","DEFAULT","Active Tool".into())];
        options.extend(value["items"].as_array().into_iter().flatten().filter_map(|option|{
            let (name,label)=(option[0].as_str()?,option[1].as_str()?);
            Some(Some((label.to_owned(),run(Action::new("wm.tool_set_by_id",
                json!({"name":name,"as_fallback":value["as_fallback"]}),area,"EXEC_DEFAULT")))))
        }));
        return Some(("Fallback Tool".into(),options,None));
    }
    pie::menu(cx,id).map(|mut menu|{
        let slots=std::mem::take(&mut menu.slots);
        (menu.title.clone(),slots,Some(menu))
    })
}
