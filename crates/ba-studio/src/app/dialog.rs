use super::Action;
use crate::editor::Cx;
use egui::{Context, Id, Key, Modal, ScrollArea, TextEdit};
use serde_json::{Map,Value};
use std::path::{Path,PathBuf};

#[derive(Clone,Copy,PartialEq,Eq)]
pub(super) enum Mode { Open,OpenFiles,Save,Directory,Confirm,SaveDiscard,Properties }

impl Mode {
    pub fn from_request(value:&str)->Self {
        match value {"open_files"=>Self::OpenFiles,"save"=>Self::Save,"directory"=>Self::Directory,
            "confirm"=>Self::Confirm,"properties"=>Self::Properties,_=>Self::Open}
    }
    fn button(self)->&'static str {
        match self {Self::Open|Self::OpenFiles=>"Open",Self::Save|Self::SaveDiscard=>"Save",
            Self::Directory=>"Select Directory",Self::Confirm=>"Confirm",Self::Properties=>"OK"}
    }
    fn file_picker(self)->bool {matches!(self,Self::Open|Self::OpenFiles|Self::Save|Self::Directory)}
}

struct Entry { name:String,path:PathBuf,directory:bool }

pub(super) struct Dialog {
    pub action:Action,
    title:String,
    mode:Mode,
    directory:PathBuf,
    input:String,
    selected:Option<usize>,
    entries:Vec<Entry>,
    error:Option<String>,
    layout:Value,
    values:Map<String,Value>,
    confirm_text:Option<String>,
    message:Option<String>,
}

pub(super) enum Outcome { Pending, Cancel, Accept(Action,Option<PathBuf>) }

impl Dialog {
    pub fn new(action:Action,title:String,mode:Mode,path:&str,cwd:&Path)->Self {
        let target=if path.is_empty(){cwd.to_owned()}else{cwd.join(path)};
        let (directory,input)=if target.is_dir() {(target,String::new())}
            else {(target.parent().filter(|p|p.is_dir()).unwrap_or(cwd).to_owned(),
                target.file_name().map(|s|s.to_string_lossy().into_owned()).unwrap_or_default())};
        let mut dialog=Self{action,title,mode,directory,input,selected:None,entries:Vec::new(),error:None,
            layout:Value::Null,values:Map::new(),confirm_text:None,message:None};
        if mode.file_picker() {dialog.reload();}
        dialog
    }

    pub fn python_options(&mut self,properties:&Value) {
        self.layout=properties["layout"].clone();
        self.confirm_text=properties["options"]["confirm_text"].as_str().filter(|s|!s.is_empty()).map(str::to_owned);
        self.message=properties["options"]["message"].as_str().filter(|s|!s.is_empty()).map(str::to_owned);
    }

    fn reload(&mut self) {
        self.selected=None;
        self.entries.clear();
        match std::fs::read_dir(&self.directory) {
            Ok(rows)=>{
                self.error=None;
                self.entries.extend(rows.filter_map(|row| {
                    let row=row.ok()?;let path=row.path();let directory=path.is_dir();
                    if self.mode==Mode::Directory&&!directory{return None;}
                    Some(Entry{name:row.file_name().to_string_lossy().into_owned(),path,directory})
                }));
                self.entries.sort_by(|a,b|(!a.directory,&a.name).cmp(&(!b.directory,&b.name)));
            }
            Err(error)=>self.error=Some(format!("{}: {error}",self.directory.display())),
        }
    }

    fn choose(&mut self)->Outcome {
        let mut action=self.action.clone();
        action.exec="EXEC_DEFAULT";
        if !self.mode.file_picker(){
            if self.mode==Mode::Properties {action.args["values"]=Value::Object(std::mem::take(&mut self.values));}
            return Outcome::Accept(action,None);
        }
        let selected=self.selected.and_then(|idx|self.entries.get(idx)).filter(|row|row.name==self.input);
        let path=selected.map(|row|row.path.clone()).unwrap_or_else(||self.directory.join(self.input.trim()));
        if self.mode!=Mode::Directory && path.is_dir() {
            self.directory=path;self.input.clear();self.reload();return Outcome::Pending;
        }
        if matches!(self.mode,Mode::Open|Mode::OpenFiles)&&!path.is_file() {
            self.error=Some("Choose an existing file".into());return Outcome::Pending;
        }
        if self.mode==Mode::Directory&&!path.is_dir() {
            self.error=Some("Choose an existing directory".into());return Outcome::Pending;
        }
        if self.mode==Mode::Save&&!path.parent().is_some_and(Path::is_dir) {
            self.error=Some("The parent directory does not exist".into());return Outcome::Pending;
        }
        let Some(text)=path.to_str() else {
            self.error=Some("The file path cannot be represented as text".into());return Outcome::Pending;
        };
        if !action.args.is_object(){action.args=serde_json::json!({});}
        let root=if self.mode==Mode::Directory {path.clone()}else{path.parent().unwrap_or(&self.directory).to_owned()};
        match self.mode {
            Mode::OpenFiles=>{
                action.args["directory"]=root.to_string_lossy().into_owned().into();
                action.args["files"]=serde_json::json!([{"name":path.file_name().and_then(|name|name.to_str()).unwrap_or_default()}]);
            }
            Mode::Directory=>action.args["directory"]=text.into(),
            _=>action.args["filepath"]=text.into(),
        }
        Outcome::Accept(action,Some(root))
    }

    pub fn show(&mut self,ctx:&Context,cx:&mut Cx<'_>)->Outcome {
        if self.mode==Mode::SaveDiscard {
            let response=Modal::new(Id::new("studio.file.save_discard")).show(ctx,|ui|{
                ui.heading(&self.title);
                ui.horizontal(|ui|[("Save","SAVE"),("Discard","DISCARD"),("Cancel","CANCEL")]
                    .into_iter().find_map(|(label,value)|ui.button(label).clicked().then_some(value))).inner
            });
            let Some(choice)=response.inner.or_else(||response.should_close().then_some("CANCEL"))else{return Outcome::Pending;};
            let mut action=self.action.clone();
            if !action.args.is_object(){action.args=serde_json::json!({});}
            action.args["save_action"]=choice.into();
            return Outcome::Accept(action,None);
        }
        let mut accept=false;let mut cancel=false;
        let response=Modal::new(Id::new("studio.file.selector")).show(ctx,|ui| {
            ui.heading(&self.title);
            if let Some(message)=&self.message {ui.label(message);}
            if self.mode==Mode::Properties {
                ui.set_width((ctx.content_rect().width()-36.).clamp(220.,440.));
                ScrollArea::vertical().max_height(ctx.content_rect().height()*0.65).show(ui,|ui|{
                    crate::layout_data::dialog(ui,cx,&self.layout,&mut self.values);
                });
            }
            if self.mode.file_picker() {
                ui.set_width((ctx.content_rect().width()-36.0).clamp(240.0,650.0));
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.directory.parent().is_some(),egui::Button::new("Parent")).clicked()
                        && let Some(parent)=self.directory.parent() {
                        self.directory=parent.to_owned();self.input.clear();self.reload();
                    }
                    ui.label(self.directory.display().to_string());
                });
                let mut choose_row=None;
                let row_height=ui.text_style_height(&egui::TextStyle::Body)+6.0;
                ScrollArea::vertical().max_height((ctx.content_rect().height()*0.46).max(row_height)).show_rows(ui,row_height,self.entries.len(),|ui,rows| {
                    for idx in rows {
                        let entry=&self.entries[idx];
                        let label=if entry.directory{format!("{}/",entry.name)}else{entry.name.clone()};
                        let response=ui.selectable_label(self.selected==Some(idx),label);
                        if response.clicked() {self.selected=Some(idx);self.input.clone_from(&entry.name);}
                        if response.double_clicked() {choose_row=Some(idx);}
                    }
                });
                if let Some(idx)=choose_row {
                    let row=&self.entries[idx];
                    if row.directory {self.directory.clone_from(&row.path);self.input.clear();self.reload();}
                    else {self.selected=Some(idx);self.input.clone_from(&row.name);accept=true;}
                }
                ui.horizontal(|ui| {
                    ui.label(if self.mode==Mode::Directory {"Directory"}else{"File name"});
                    let entry=ui.add(TextEdit::singleline(&mut self.input).desired_width(f32::INFINITY));
                    accept|=entry.lost_focus()&&ui.input(|i|i.key_pressed(Key::Enter));
                });
            }
            if let Some(error)=&self.error {ui.colored_label(ui.visuals().error_fg_color,error);}
            ui.separator();
            ui.horizontal(|ui| {
                cancel=ui.button("Cancel").clicked();
                accept|=ui.button(self.confirm_text.as_deref().unwrap_or_else(||self.mode.button())).clicked();
            });
        });
        if cancel||response.should_close(){Outcome::Cancel}else if accept{self.choose()}else{Outcome::Pending}
    }
}
