use std::{collections::{BTreeMap,HashMap},path::{Path,PathBuf},sync::mpsc,time::{Duration,Instant}};

use egui::{TextureHandle,TextureOptions,Ui};
use serde_json::{Value,json};

use crate::{client::OpContext,editor::Cx,editors::files::{DISK_ASSETS,asset_paths}};

const INVENTORY:&str=r#"
const local=Array.from(D.node_groups??[]).filter(g=>g.asset_data&&!g.library).map(g=>{
    let catalog='';try{catalog=D.libraries.catalog(g)?.path??''}catch{}
    return {name:g.name,bl_idname:g.bl_idname,catalog,asset_library_type:'LOCAL',
        asset_library_identifier:'',relative_asset_identifier:'NodeTree/'+g.name};
});
return {
    libraries:Array.from(C.preferences.filepaths._studio_asset_libraries)
        .filter(l=>l.enabled!==false&&!l.use_remote_url&&l.path).map(l=>[l.name,l._studio_asset_path??l.path]),
    assets:local.concat((D.remote_asset_listing??[]).filter(a=>a.id_type==='NODETREE').map(a=>({...a.metadata,...a,catalog:a.catalog_path??a.metadata?.catalog??''})))
};
"#;

pub(crate) struct Asset {
    pub name:String,
    kind:String,
    pub catalog:String,
    library_type:String,
    library:String,
    relative:String,
    online:bool,
    file:Option<(PathBuf,PathBuf)>,
}

impl Asset {
    fn read(v:&Value)->Option<Self> {
        let get=|key:&str|v[key].as_str().unwrap_or_default();
        let relative=get("relative_asset_identifier");
        if relative.is_empty() {return None;}
        Some(Self {name:get("name").to_owned(),kind:get("bl_idname").to_owned(),catalog:get("catalog").to_owned(),
            library_type:get("asset_library_type").to_owned(),library:get("asset_library_identifier").to_owned(),
            relative:relative.to_owned(),online:v["is_online"].as_bool().unwrap_or(false),
            file:v["library_root"].as_str().zip(v["full_library_path"].as_str())
                .map(|(root,path)|(PathBuf::from(root),PathBuf::from(path)))})
    }

    pub fn preview_file(&self)->Option<(&Path,&Path)> {
        if self.online {return None;}
        self.file.as_ref().map(|(root,path)|(root.as_path(),path.as_path()))
    }

    pub fn args(&self)->Value {
        json!({"asset_library_type":self.library_type,"asset_library_identifier":self.library,"relative_asset_identifier":self.relative})
    }

    pub fn context(&self)->Value {
        if self.online {json!({"is_online":true})}else{Value::Null}
    }

    pub fn library(&self)->&str {
        match self.library_type.as_str() {
            "LOCAL"=>"Current File",
            "ESSENTIALS"=>"Essentials",
            "ONLINE_ESSENTIALS"=>"Online Essentials",
            _=>&self.library,
        }
    }
}

struct Library {
    name:String,
    root:PathBuf,
    paths:Result<Vec<PathBuf>,String>,
    loaded:bool,
}

#[derive(Default)]
pub(crate) struct Inventory {
    settings:Vec<(String,PathBuf)>,
    scan:Option<mpsc::Receiver<Vec<Library>>>,
    libraries:Vec<Library>,
    remote:Vec<Asset>,
    disk:Vec<Asset>,
    serial:Option<u64>,
    errors:Vec<String>,
    poll_online:Option<Instant>,
}

impl Inventory {
    pub fn sync(&mut self,ui:&Ui,cx:&mut Cx<'_>) {
        let key=format!("studio-node-inventory:{}",cx.area);
        if let Some(at)=self.poll_online {
            let now=Instant::now();
            if now>=at {
                let jobs=format!("studio-node-assets-jobs:{}",cx.area);
                if let Some(answer)=cx.client.query(&jobs,"return D.remote_asset_jobs??[]",json!({})) {
                    let mut running=false;
                    match answer {
                        Ok(value)=>for job in value.as_array().into_iter().flatten().filter(|j|j["kind"]=="LISTING") {
                            running|=job["status"]=="RUNNING";
                            if let Some(error)=job["error"].as_str() {
                                let message=format!("{}: {error}",job["label"].as_str().unwrap_or("Online assets"));
                                if !self.errors.contains(&message) {self.errors.push(message);}
                            }
                        },
                        Err(error)=>self.errors.push(error.clone()),
                    }
                    self.poll_online=running.then_some(now+Duration::from_millis(300));
                    cx.client.invalidate(&jobs);
                    if !running {cx.client.invalidate(&key);}
                } else {ui.ctx().request_repaint_after(Duration::from_millis(300));}
            }
            if let Some(next)=self.poll_online {ui.ctx().request_repaint_after(next.saturating_duration_since(now).max(Duration::from_millis(16)));}
        }
        if let Some((serial,answer))=cx.client.query_serial(&key,INVENTORY,json!({}))&&Some(serial)!=self.serial {
            self.serial=Some(serial);
            match answer {
                Ok(v)=>{
                    self.remote=assets(&v["assets"]).collect();
                    let settings=v["libraries"].as_array().into_iter().flatten().filter_map(|row|
                        Some((row[0].as_str()?.to_owned(),PathBuf::from(row[1].as_str()?)))).collect::<Vec<_>>();
                    if settings!=self.settings {self.settings=settings;self.refresh(ui,cx);}
                }
                Err(error)=>self.errors.push(error.clone()),
            }
        }
        if let Some(scan)=&self.scan {
            match scan.try_recv() {
                Ok(libraries)=>{self.libraries=libraries;self.scan=None;}
                Err(mpsc::TryRecvError::Disconnected)=>{
                    self.scan=None;self.errors.push("The asset directory scan stopped".into());
                }
                Err(mpsc::TryRecvError::Empty)=>return,
            }
        }
        for (i,library) in self.libraries.iter_mut().enumerate().filter(|(_,l)|!l.loaded) {
            let files=match &library.paths {
                Ok(files)=>files,
                Err(error)=>{self.errors.push(format!("{}: {error}",library.name));library.loaded=true;continue;}
            };
            let key=format!("studio-node-assets:{}:{i}",cx.area);
            let params=cx.client.library_stale(&key).then(||json!({"files":files,"root":library.root,"library":library.name,
                "library_type":"CUSTOM","types":["node_groups"]}));
            let answer=cx.client.query_library(&key,DISK_ASSETS,params,&library.root);
            let Some(answer)=answer else {continue;};
            match answer {
                Ok(data)=>{
                    self.disk.extend(assets(&data["assets"]));
                    if let Some(errors)=data["errors"].as_array() {
                        self.errors.extend(errors.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                }
                Err(error)=>self.errors.push(error.clone()),
            }
            library.loaded=true;
        }
    }

    pub fn refresh_online(&mut self,cx:&mut Cx<'_>) {
        if self.poll_online.is_some(){return;}
        cx.client.op_in("asset.library_reload_listing",json!({}),OpContext {
            area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",
            members:json!({"asset_library_reference":{"type":"ALL"}}),
        });
        cx.client.invalidate(&format!("studio-node-assets-jobs:{}",cx.area));
        self.poll_online=Some(Instant::now());
    }

    pub fn refresh(&mut self,ui:&Ui,cx:&mut Cx<'_>) {
        cx.client.invalidate(&format!("studio-node-inventory:{}",cx.area));
        for i in 0..self.libraries.len() {cx.client.invalidate(&format!("studio-node-assets:{}:{i}",cx.area));}
        self.libraries.clear();self.disk.clear();self.errors.clear();
        if self.settings.is_empty() {self.scan=None;return;}
        let (send,recv)=mpsc::channel();
        let settings=self.settings.clone();
        let repaint=ui.ctx().clone();
        std::thread::spawn(move|| {
            let scanned=settings.into_iter().map(|(name,root)|{
                let paths=asset_paths(&root);
                Library {name,root,paths,loaded:false}
            }).collect();
            let _=send.send(scanned);
            repaint.request_repaint();
        });
        self.scan=Some(recv);
    }

    pub fn iter<'a>(&'a self,kind:&'a str)->impl Iterator<Item=&'a Asset>+'a {
        self.remote.iter().chain(&self.disk).filter(move|a|a.kind.is_empty()||a.kind==kind)
    }

    pub fn root(&self,asset:&Asset)->Option<PathBuf> {
        if asset.library_type!="CUSTOM"||asset.online {return None;}
        self.libraries.iter().find(|library|library.name==asset.library).map(|library|library.root.clone())
    }

    pub fn status(&self,ui:&mut Ui) {
        if self.scan.is_some()||self.libraries.iter().any(|library|!library.loaded)||self.poll_online.is_some() {ui.spinner();}
        if let Some(error)=self.errors.first() {
            ui.colored_label(ui.visuals().warn_fg_color,"Some asset libraries could not be read").on_hover_text(error);
        }
    }

    pub fn menu<'a>(&'a self,ui:&mut Ui,kind:&str,mut add:impl FnMut(&'a Asset)) {
        let mut libraries:BTreeMap<&str,Catalog<'_>>=BTreeMap::new();
        for asset in self.remote.iter().chain(&self.disk).filter(|a|a.kind.is_empty()||a.kind==kind) {
            let mut catalog=libraries.entry(asset.library()).or_default();
            for component in asset.catalog.split('/').filter(|s|!s.is_empty()) {
                catalog=catalog.children.entry(component).or_default();
            }
            catalog.items.push(asset);
        }
        for (library,catalog) in libraries {ui.menu_button(library,|ui|catalog.draw(ui,&mut add));}
        self.status(ui);
    }
}

const THUMBNAILS:&str=r#"
const items=D.libraries.previews(params.path,params.requests);
const missing=params.requests.flatMap((request,i)=>items[i]?[]:[{...request, scale:"image"}]);
if(missing.length){
    const images=D.libraries.previews(params.path,missing);
    let next=0;
    for(let i=0;i<items.length;i++)if(!items[i])items[i]=images[next++];
}
return items;
"#;

#[derive(Default)]
pub(crate) struct Thumbnails {
    files:HashMap<PathBuf,HashMap<String,Option<TextureHandle>>>,
}

impl Thumbnails {
    pub fn prepare<'a>(&mut self,ui:&Ui,cx:&mut Cx<'_>,requests:impl Iterator<Item=(&'a Path,&'a Path,&'a str)>) {
        let mut files=BTreeMap::<(&Path,&Path),Vec<&str>>::new();
        for (root,file,name) in requests {
            if !self.files.get(file).is_some_and(|entries|entries.contains_key(name)) {
                files.entry((root,file)).or_default().push(name);
            }
        }
        for ((root,file),names) in files {
            let key=format!("studio-node-previews:{}:{}:{names:?}",cx.area,file.display());
            let params=cx.client.library_stale(&key).then(||json!({
                "path":file,"requests":names.iter().map(|name|json!({"type":"node_groups","name":name,"scale":"icon"})).collect::<Vec<_>>()
            }));
            let answer=cx.client.query_library(&key,THUMBNAILS,params,root);
            let Some(answer)=answer else {continue;};
            let values=answer.as_ref().ok().and_then(Value::as_array);
            let entries=self.files.entry(file.to_owned()).or_default();
            for (i,name) in names.iter().enumerate() {
                let texture=values.and_then(|values|values.get(i)).and_then(crate::editors::files::decode_preview)
                    .map(|image|ui.ctx().load_texture(*name,image,TextureOptions::LINEAR));
                entries.insert((*name).to_owned(),texture);
            }
            cx.client.invalidate(&key);
        }
    }

    pub fn get(&self,file:&Path,name:&str)->Option<&TextureHandle> {
        self.files.get(file)?.get(name)?.as_ref()
    }
}

fn assets(value:&Value)->impl Iterator<Item=Asset>+'_ {
    value.as_array().into_iter().flatten().filter_map(Asset::read)
}

#[derive(Default)]
struct Catalog<'a> { items:Vec<&'a Asset>,children:BTreeMap<&'a str,Self> }
impl<'a> Catalog<'a> {
    fn draw(self,ui:&mut Ui,add:&mut impl FnMut(&'a Asset)) {
        for (name,children) in self.children {ui.menu_button(name,|ui|children.draw(ui,add));}
        for asset in self.items {
            if ui.button(&asset.name).clicked() {add(asset);ui.close();}
        }
    }
}
