use crate::client::{Client, OpContext};
use crate::editor::{Cx, Editor, Space};
use crate::fields::{self, query, text};
use crate::layout_data::icons;
use crate::theme;
use ba_core::dom::{browser_file_type,browser_glob_match,browser_natural_cmp};
use egui::{ColorImage, Context, Pos2, Rect, ScrollArea, TextureHandle, TextureOptions, Ui, vec2};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc,LazyLock,mpsc};
use std::time::{Duration,Instant,SystemTime};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Display { List, Columns, Thumbnails }

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort { Name, Modified, Size, Type }

const CATALOG_VIEW: &str="asset catalog tree";

/// A catalog dragged within the catalog tree, by UUID.
struct CatalogDrag(String);

fn catalog_parent(path: &str) -> Option<&str> {path.rsplit_once('/').map(|(parent,_)|parent)}

struct Entry { name: String, path: PathBuf, directory: bool }

#[derive(Default)]
struct Details { size: Option<u64>, modified: Option<SystemTime> }

enum Request {
    Directory(PathBuf),
    AssetPaths(PathBuf),
    Detail(PathBuf),
    SortDetails(Vec<PathBuf>),
    Preview(PathBuf, u32),
}

enum Answer {
    Directory(PathBuf, Result<Vec<Entry>, String>),
    AssetPaths(PathBuf, Result<Vec<PathBuf>, String>),
    Detail(PathBuf, Details),
    SortDetails(Vec<(PathBuf,Details)>),
    Preview(PathBuf, u32, Option<ColorImage>),
}

struct Disk {
    tx: mpsc::Sender<Request>,
    rx: mpsc::Receiver<Answer>,
}

impl Disk {
    fn new(ctx: Context) -> Self {
        let (tx,requests)=mpsc::channel();
        let (answers,rx)=mpsc::channel();
        std::thread::spawn(move|| {
            for req in requests {
                let result=match req {
                    Request::Directory(path)=>Answer::Directory(path.clone(),directory(&path)),
                    Request::AssetPaths(path)=>Answer::AssetPaths(path.clone(),asset_paths(&path)),
                    Request::Detail(path)=>Answer::Detail(path.clone(), details(&path)),
                    Request::SortDetails(paths)=>Answer::SortDetails(paths.into_iter().map(|p| {
                        let d=details(&p);
                        (p,d)
                    }).collect()),
                    Request::Preview(path,size)=>Answer::Preview(path.clone(),size,image_preview(&path,size)),
                };
                if answers.send(result).is_err(){break;}
                ctx.request_repaint();
            }
        });
        Self {tx,rx}
    }
}

fn details(path: &Path) -> Details {
    let meta=fs::metadata(path).ok();
    Details {size:meta.as_ref().map(fs::Metadata::len),modified:meta.and_then(|m|m.modified().ok())}
}

fn directory(path: &Path) -> Result<Vec<Entry>,String> {
    let mut entries=Vec::new();
    for file in fs::read_dir(path).map_err(|e|e.to_string())? {
        let file=file.map_err(|e|e.to_string())?;
        let kind=file.file_type().map_err(|e|e.to_string())?;
        let path=file.path();
        entries.push(Entry{name:file.file_name().to_string_lossy().into_owned(),directory:kind.is_dir()||kind.is_symlink()&&path.is_dir(),path});
    }
    Ok(entries)
}

pub(crate) fn asset_paths(root: &Path) -> Result<Vec<PathBuf>,String> {
    let mut files=Vec::new();
    let mut queue=vec![root.to_owned()];
    while let Some(dir)=queue.pop() {
        for entry in fs::read_dir(&dir).map_err(|err|err.to_string())? {
            let entry=entry.map_err(|err|err.to_string())?;
            let kind=entry.file_type().map_err(|err|err.to_string())?;
            let path=entry.path();
            if kind.is_dir(){queue.push(path);}
            else if kind.is_file()&&extension(&path).eq_ignore_ascii_case("blend"){files.push(path);}
        }
    }
    files.sort_unstable();
    Ok(files)
}

pub(crate) const DISK_ASSETS: &str=r#"
const assets=[],catalogs=new Map(),errors=[];
const root=String(params.root).replaceAll('\\','/').replace(/\/+$/,'');
const catalogFile=`${root}/blender_assets.cats.txt`;
if(fs.exists(catalogFile)){
    for(const line of fs.read(catalogFile).split('\n')){
        const m=/^([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}):([^:]+):(.+)$/i.exec(line.trim());
        if(m)catalogs.set(m[1].toLowerCase(),{id:m[1].toLowerCase(),path:m[2],simple_name:m[3]});
    }
}
const groups={actions:'Action',armatures:'Armature',brushes:'Brush',cameras:'Camera',collections:'Collection',
  curves:'Curve',grease_pencils:'GreasePencil',hair_curves:'Curves',images:'Image',lattices:'Lattice',lights:'Light',
  materials:'Material',meshes:'Mesh',node_groups:'NodeTree',objects:'Object',pointclouds:'PointCloud',
  scenes:'Scene',sounds:'Sound',texts:'Text',textures:'Texture',volumes:'Volume',worlds:'World'};
for(const full_library_path of params.files){
    try{
        const opts={assets_only:true};
        if(params.types?.length)opts.types=params.types;
        const lib=D.libraries.load(full_library_path,opts);
        const relative=full_library_path.replaceAll('\\','/').slice(root.length+1);
        for(const c of lib.catalogs??[]) catalogs.set(c.id,c);
        for(const a of lib.assets??[]) assets.push({...a,full_library_path,library_root:params.root,
            catalog:catalogs.get(a.catalog_id)?.path??a.catalog,
            asset_library_type:params.library_type,asset_library_identifier:params.library,
            relative_asset_identifier:groups[a.type]?`${relative}/${groups[a.type]}/${a.name}`:null});
    }catch(e){
        errors.push(`${relative_name(full_library_path)}: ${String(e.message??e)}`);
    }
}
function relative_name(path){return path.replaceAll('\\','/').slice(root.length+1);}
return {assets,catalogs:Array.from(catalogs.values()),errors};
"#;

/// The browser's state with the settings `SpaceFileBrowser.params` owns, which
/// the header writes, laid over it.
const PARAMS_STATE: &str = r#"
const state=s.studio_state,p=s.params;
if(!state||!p)return state;
const set=(key,value)=>{if(value!==undefined&&value!==null)state[key]=value;};
set('display',{LIST_VERTICAL:1,LIST_HORIZONTAL:2,THUMBNAIL:3}[p.display_type]);
set('sort',{FILE_SORT_ALPHA:1,FILE_SORT_EXTENSION:2,FILE_SORT_TIME:3,FILE_SORT_SIZE:4}[p.sort_method]);
set('descending',p.use_sort_invert);
set('hidden',p.show_hidden);
set('search',p.filter_search);
set('size',p.display_size);
if(s.browse_mode!=='ASSETS') set('single_click_folders',C.window_manager.keyconfigs.active.preferences?.use_file_single_click);
if(s.browse_mode==='ASSETS') {
    set('import_method',{LINK:0,APPEND:1,APPEND_REUSE:2,FOLLOW_PREFS:3,PACK:4}[p.import_method]);
    set('catalog_sidebar',s.show_region_toolbar);
    set('asset_details',s.show_region_tool_props);
}
return state;"#;

const ASSET_INVENTORY: &str=r#"
const assets=[];
const preferences=new Map(params.preferences.map(([name,_,remote,enabled,method,relative])=>[name,{enabled,method,relative}]));
const useLibrary=a=>{
    const pref=preferences.get(a.asset_library_identifier);
    return {...a,library_import_method:a.asset_library_type==='ONLINE_ESSENTIALS'?'PACK':pref?.method,relative_path:pref?.relative};
};
if(params.local){
    for(const p of D.bl_rna.properties){
        if(p.type!=='COLLECTION'||p.identifier==='all_ids')continue;
        let list;try{list=D[p.identifier]}catch{continue;}
        for(const o of list??[]){
            if(!o?.asset_data||o.library)continue;
            const a=o.asset_data;
            let catalog='';try{catalog=D.libraries.catalog(o)?.path??''}catch{}
            assets.push({name:o.name,type:p.identifier,id_type:o.id_type,description:a.description,author:a.author,
                catalog,catalog_id:a.catalog_id,asset_library_type:'LOCAL'});
        }
    }
}
if(params.online!=null){
    for(const a of D.remote_asset_listing??[]){
        if(params.online!==''&&a.asset_library_identifier!==params.online)continue;
        if(preferences.get(a.asset_library_identifier)?.enabled===false)continue;
        assets.push(useLibrary({...a.metadata,...a,type:a.id_type,catalog:a.metadata?.catalog??'',library_root:null}));
    }
}
return {assets,source:params.source};
"#;

fn library_query_key(area: usize, name: &str, root: &Path) -> String {
    format!("assets:disk:{area}:{name}:{}",root.display())
}

pub(crate) fn essentials_root() -> Option<&'static Path> {
    static ROOT: LazyLock<Option<PathBuf>>=LazyLock::new(|| {
        let exe=std::env::current_exe().ok();
        let bin=exe.as_deref().and_then(Path::parent);
        let candidates=[
            std::env::var_os("BAKU_DATAFILES").map(|p|PathBuf::from(p).join("assets")),
            bin.and_then(Path::parent).map(|p|p.join("share/baku/assets")),
            std::env::var_os("BLENDER_SYSTEM_DATAFILES").map(|p|PathBuf::from(p).join("assets")),
            std::env::var_os("BLENDER_SYSTEM_RESOURCES").map(|p|PathBuf::from(p).join("datafiles/assets")),
            std::env::var_os("BLENDER_SYSTEM_RESOURCES").map(|p|PathBuf::from(p).join("5.3/datafiles/assets")),
            bin.map(|p|p.join("5.3/datafiles/assets")),
            Some(PathBuf::from("/usr/share/blender/5.3/datafiles/assets")),
        ];
        candidates.into_iter().flatten().find(|p|p.is_dir())
    });
    ROOT.as_deref()
}

fn image_preview(path: &Path,size: u32) -> Option<ColorImage> {
    let image=image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?.thumbnail(size,size).into_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([image.width() as usize,image.height() as usize],image.as_raw()))
}

enum Capture {
    Select {asset: Value, first: Option<Pos2>},
    Request {asset: Value, points: [Pos2;2], window: Rect, square: bool},
    Wait {asset: Value, payload: mpsc::Receiver<Result<CapturePayload,&'static str>>},
}

struct NameEdit {
    source: Option<String>,
    input: String,
    directory: PathBuf,
}

struct CapturePayload {
    p1: [u32;2],
    p2: [u32;2],
    width: usize,
    height: usize,
    square: bool,
    rgba: String,
}

pub struct Files {
    space: Space,
    disk: Option<Disk>,
    cwd: PathBuf,
    address: String,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    selected_files: HashSet<String>,
    state_revision: Option<u64>,
    entries: Vec<Entry>,
    details: HashMap<PathBuf,Details>,
    pending_details: HashSet<PathBuf>,
    textures: HashMap<PathBuf,Option<TextureHandle>>,
    pending_previews: HashSet<PathBuf>,
    local_previews: HashMap<String,(u64,Option<TextureHandle>)>,
    local_queries: HashMap<String,String>,
    preview_queries: HashMap<String,Vec<(String,&'static str)>>,
    waiting_dir: bool,
    error: Option<String>,
    display: Display,
    sort: Sort,
    descending: bool,
    preview_size: u32,
    column_width: f32,
    search: String,
    focus_search: bool,
    show_hidden: bool,
    blends_only: bool,
    folders_only: bool,
    filter_mask: i64,
    filter_glob: String,
    single_click_folders: bool,
    file: Option<PathBuf>,
    native_directory: PathBuf,
    name_edit: Option<NameEdit>,
    scroll_to_rename: Option<String>,
    report_cursor: usize,
    asset: Option<String>,
    catalog_sidebar: bool,
    asset_details: bool,
    lib: String,
    catalog: String,
    catalog_id: String,
    catalog_edit: Option<(String,String)>,
    expanded_catalogs: HashSet<String>,
    library_files: HashMap<PathBuf,Option<Result<Vec<PathBuf>,String>>>,
    inventory: Option<(u64,Arc<Value>)>,
    external_previews: HashMap<(String,&'static str),Option<TextureHandle>>,
    import_method: i64,
    import_flags: i64,
    capture: Option<Capture>,
    poll_jobs_at: Option<Instant>,
    poll_jobs_until: Option<Instant>,
    job_states: HashMap<String,String>,
}

impl Files {
    pub fn new(space: Space) -> Self {
        Self {space,disk:None,cwd:PathBuf::new(),address:String::new(),back:Vec::new(),forward:Vec::new(),
            selected_files:HashSet::new(),state_revision:None,
            entries:Vec::new(),details:HashMap::new(),pending_details:HashSet::new(),textures:HashMap::new(),pending_previews:HashSet::new(),
            local_previews:HashMap::new(),local_queries:HashMap::new(),preview_queries:HashMap::new(),waiting_dir:false,error:None,
            display:if space==Space::AssetBrowser{Display::Thumbnails}else{Display::List},sort:Sort::Name,descending:false,
            focus_search:false,preview_size:96,column_width:240.,search:String::new(),show_hidden:false,blends_only:false,folders_only:false,filter_mask:0,
            filter_glob:String::new(),single_click_folders:false,file:None,native_directory:PathBuf::new(),
            name_edit:None,scroll_to_rename:None,report_cursor:0,asset:None,lib:String::new(),catalog_sidebar:true,asset_details:false,
            catalog:String::new(),catalog_id:String::new(),catalog_edit:None,expanded_catalogs:HashSet::new(),library_files:HashMap::new(),inventory:None,
            external_previews:HashMap::new(),import_method:3,import_flags:1,capture:None,
            poll_jobs_at:None,poll_jobs_until:None,job_states:HashMap::new()}
    }

    fn poll(&mut self,ui: &Ui) {
        let Some(disk)=&self.disk else {return;};
        while let Ok(answer)=disk.rx.try_recv() {
            match answer {
                Answer::Directory(path,result) if path==self.cwd=> {
                    self.waiting_dir=false;
                    match result {Ok(entries)=>{self.entries=entries;self.error=None;},Err(e)=>{self.error=Some(e);self.entries.clear();}}
                }
                Answer::AssetPaths(path,result) if self.library_files.contains_key(&path)=> {
                    self.library_files.insert(path,Some(result));
                }
                Answer::Detail(path,d) if self.pending_details.remove(&path)=> {self.details.insert(path,d);}
                Answer::SortDetails(entries)=> {
                    for (path,detail) in entries {
                        if self.pending_details.remove(&path){self.details.insert(path,detail);}
                    }
                }
                Answer::Preview(path,size,preview) if size==self.preview_size&&self.pending_previews.remove(&path)=> {
                    let id=path.to_string_lossy();
                    self.textures.insert(path.clone(),preview.map(|p|ui.ctx().load_texture(id,p,TextureOptions::LINEAR)));
                }
                _=>{}
            }
        }
    }

    fn navigate(&mut self,path: PathBuf,history: bool) {
        if history && self.cwd!=path && !self.cwd.as_os_str().is_empty() {
            self.back.push(self.cwd.clone());
            self.forward.clear();
        }
        self.cwd=path;
        self.address=self.cwd.to_string_lossy().into_owned();
        self.entries.clear();
        self.details.clear();
        self.pending_details.clear();
        self.textures.clear();
        self.pending_previews.clear();
        self.file=None;
        self.selected_files.clear();
        self.name_edit=None;
        self.error=None;
        if let Some(disk)=&self.disk {
            self.waiting_dir=disk.tx.send(Request::Directory(self.cwd.clone())).is_ok();
        }
    }

    fn default_directory(&mut self,cx: &mut Cx<'_>) {
        if self.state_revision.is_none()||!self.cwd.as_os_str().is_empty() {return;}
        let key=format!("files:filepath:{}",cx.area);
        if let Some(path)=query(cx,&key,"return D.filepath??''",json!({})).and_then(Value::as_str) {
            let path=Path::new(path);
            let dir=path.parent().filter(|p|!p.as_os_str().is_empty()).map(Path::to_owned)
                .unwrap_or_else(||std::env::current_dir().unwrap_or_else(|_|PathBuf::from(".")));
            self.navigate(dir,false);
        }
    }
}

impl Editor for Files {
    fn focus_filter(&mut self) -> bool {self.focus_search=true;true}
    fn space(&self) -> Space {self.space}

    fn body(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        if self.disk.is_none(){self.disk=Some(Disk::new(ui.ctx().clone()));}
        self.poll(ui);
        self.sync_browser_state(cx);
        if std::mem::take(&mut self.focus_search){
            // The record's filter field takes the focus when it draws next.
            ui.data_mut(|data|data.insert_temp(egui::Id::new(("studio.focus-filter",cx.area)),true));
        }
        if self.space==Space::AssetBrowser {self.assets(ui,cx);} else {self.default_directory(cx);self.files(ui,cx);}
        self.screenshot(ui,cx);
    }
}

impl Files {
    fn sync_browser_state(&mut self,cx: &mut Cx<'_>) {
        let area=cx.area;
        let revision=cx.client.revision();
        if self.state_revision==Some(revision){return;}
        let key=format!("files:state:{area}");
        let code=format!("const s={};{PARAMS_STATE}",fields::space(area));
        let Some((version,Ok(state)))=cx.client.query_versioned(&key,&code,Value::Null) else{return;};
        if version!=revision{return;}
        self.state_revision=Some(version);
        if state.is_null(){
            if self.space==Space::AssetBrowser{cx.client.set(&fields::space(area),"studio_settings",json!({"library":"ALL"}));}
            return;
        }
        self.display=match state["display"].as_i64(){Some(3)=>Display::Thumbnails,Some(2) if self.space!=Space::AssetBrowser=>Display::Columns,_=>Display::List};
        self.column_width=state["column_width"].as_i64().filter(|&width|width>0).unwrap_or(240) as f32;
        self.sort=match state["sort"].as_i64(){Some(2)=>Sort::Type,Some(3)=>Sort::Modified,Some(4)=>Sort::Size,_=>Sort::Name};
        if let Some(size)=state["size"].as_u64().filter(|size|(16..=256).contains(size))&&self.preview_size!=size as u32 {
            self.preview_size=size as u32;
            self.textures.clear();self.local_previews.clear();self.pending_previews.clear();
        }
        self.search=text(state,"search").to_owned();
        self.descending=state["descending"]==true;
        self.show_hidden=state["hidden"]==true;
        self.blends_only=state["blends"]==true;
        self.folders_only=state["folders_only"]==true;
        self.filter_mask=state["filter_mask"].as_i64().unwrap_or(0);
        self.filter_glob=text(state,"filter_glob").to_owned();
        self.single_click_folders=state["single_click_folders"]==true;
        self.import_method=state["import_method"].as_i64().unwrap_or(3);
        self.import_flags=state["import_flags"].as_i64().unwrap_or(1);
        let mut library_changed=false;
        if self.space==Space::AssetBrowser {
            self.catalog_sidebar=state["catalog_sidebar"]!=false;
            self.asset_details=state["asset_details"]==true;
            let lib=text(state,"library");
            library_changed=self.lib!=lib;
            if library_changed {self.asset_library(lib);}
            let selection=state["asset_catalog_visibility"].as_i64();
            if selection==Some(1) {
                self.catalog_id=text(state,"catalog_id").to_owned();
            }else{
                if selection==Some(2){self.catalog="/".into();}
                else if !self.catalog_id.is_empty()||self.catalog=="/"{self.catalog.clear();}
                self.catalog_id.clear();
            }
        }else{
            let dir=Path::new(text(state,"directory"));
            if !dir.as_os_str().is_empty()&&(self.cwd.as_os_str().is_empty()||self.native_directory==self.cwd) {
                if self.cwd!=dir{self.navigate(dir.to_owned(),false);}
                self.native_directory=dir.to_owned();
                let file=text(state,"file");
                self.file=(!file.is_empty()&&state["selected"].as_array().is_none_or(|selected|selected.iter().any(|item|item==file))).then(||dir.join(file));
                self.selected_files=state["selected"].as_array().map_or_else(
                    ||(!file.is_empty()).then(||file.to_owned()).into_iter().collect(),
                    |list|list.iter().filter_map(Value::as_str).map(str::to_owned).collect());
                if let Some(name)=state["rename"].as_str() {
                    if self.name_edit.as_ref().is_none_or(|edit|edit.source.as_deref()!=Some(name)){
                        self.name_edit=Some(NameEdit{source:Some(name.to_owned()),input:name.to_owned(),directory:dir.to_owned()});
                        self.scroll_to_rename=Some(name.to_owned());
                    }
                }else if self.name_edit.as_ref().is_some_and(|edit|edit.source.is_some()){
                    self.name_edit=None;
                }
            }
        }
        if library_changed {cx.client.invalidate(&format!("assets:inventory:{area}"));}
    }

    fn files(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        if ui.rect_contains_pointer(ui.max_rect()) {
            let (back,forward)=ui.input(|i|(i.pointer.button_clicked(egui::PointerButton::Extra1),
                i.pointer.button_clicked(egui::PointerButton::Extra2)));
            if back&&let Some(path)=self.back.pop(){self.forward.push(self.cwd.clone());self.navigate(path,false);}
            if forward&&let Some(path)=self.forward.pop(){self.back.push(self.cwd.clone());self.navigate(path,false);}
        }
        let area=cx.area;
        let key=format!("file-places:{area}");
        let show_places=query(cx,&key,
            "const s=C.window.screen.areas[params.area]?.spaces[0];return {show:s?.show_region_toolbar,path:D.filepath};",
            json!({"area":area})).map(|value|(value["show"]!=false,value["path"].as_str().unwrap_or_default().to_owned()));
        if let Some((true,path))=show_places {
            let width=cx.client.side_region_width("TOOLS").unwrap_or(232.).min(ui.available_width()*0.75);
            let pane=egui::Panel::left(egui::Id::new(("file-places",area))).resizable(true).default_size(width)
                .show_inside(ui,|ui| {
                    ScrollArea::vertical().id_salt(("file-places-scroll",area)).show(ui,|ui|{
                        egui::Frame::new().inner_margin(egui::Margin::symmetric(10,3)).show(ui,|ui|{
                            self.places(ui,cx,Path::new(&path));
                        });
                    });
                });
            cx.register_region("TOOLS",pane.response.rect);
        }
        ui.add_space(8.);
        ui.horizontal(|ui| {
            ui.add_space(8.);
            ui.spacing_mut().interact_size.y=24.;
            if ui.add_enabled(!self.back.is_empty(),egui::Button::new(icons::rich(ui,"BACK",""))).on_hover_text("Back").clicked()
                && let Some(path)=self.back.pop(){self.forward.push(self.cwd.clone());self.navigate(path,false);}
            if ui.add_enabled(!self.forward.is_empty(),egui::Button::new(icons::rich(ui,"FORWARD",""))).on_hover_text("Forward").clicked()
                && let Some(path)=self.forward.pop(){self.back.push(self.cwd.clone());self.navigate(path,false);}
            if ui.add_enabled(self.cwd.parent().is_some(),egui::Button::new(icons::rich(ui,"FILE_PARENT",""))).on_hover_text("Parent Directory").clicked()
                && let Some(parent)=self.cwd.parent(){self.navigate(parent.to_owned(),true);}
            if ui.button(icons::rich(ui,"FILE_REFRESH","")).on_hover_text("Refresh").clicked()&&!self.cwd.as_os_str().is_empty(){
                self.navigate(self.cwd.clone(),false);
            }
            if ui.button(icons::rich(ui,"NEWFOLDER","")).on_hover_text("New Folder").clicked() {
                self.name_edit=Some(NameEdit {source:None,input:"New Folder".to_owned(),directory:self.cwd.clone()});
            }
            let owner=fields::space(area);
            let search_width=(ui.available_width()*0.2).clamp(64.,180.);
            let response=ui.add(egui::TextEdit::singleline(&mut self.address)
                .desired_width((ui.available_width()-search_width-110.).max(32.)).hint_text("Directory"));
            if response.lost_focus()&&ui.input(|i|i.key_pressed(egui::Key::Enter)) {
                let input=PathBuf::from(&self.address);
                let target=if input.is_absolute(){input}else{self.cwd.join(input)};
                self.navigate(target,true);
            }
            let filter=ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(search_width).hint_text("Search"));
            let focus=egui::Id::new(("studio.focus-filter",area));
            if ui.data_mut(|data|data.remove_temp::<bool>(focus))==Some(true){filter.request_focus();}
            if filter.changed(){cx.client.set(&owner,"studio_settings",json!({"search":self.search}));}
            for (display,icon,code,label) in [
                (Display::List,"SHORTDISPLAY",1,"Vertical List"),
                (Display::Columns,"LONGDISPLAY",2,"Horizontal List"),
                (Display::Thumbnails,"IMGDISPLAY",3,"Thumbnails"),
            ] {
                if ui.add(egui::Button::new(icons::rich(ui,icon,"")).selected(self.display==display)).on_hover_text(label).clicked(){
                    self.display=display;
                    cx.client.set(&owner,"studio_settings",json!({"display":code}));
                }
            }
        });
        ui.add_space(7.);
        if self.waiting_dir {ui.spinner();return;}
        if let Some(error)=&self.error {ui.label(error);return;}
        if self.cwd!=self.native_directory && !self.cwd.as_os_str().is_empty() {
            self.native_directory.clone_from(&self.cwd);
            cx.client.op("file.filepath_drop",json!({"filepath":self.cwd.to_string_lossy()}),cx.area);
        }
        let report_cursor=self.report_cursor.min(cx.client.reports.len());
        let refresh=cx.client.reports[report_cursor..].iter().any(|(name,result)| {
            matches!(name.as_str(),"file.rename"|"file.directory_new"|"file.delete")
                && result.as_ref().ok().and_then(|r|r["status"].as_array()).is_some_and(|s|s.iter().any(|v|v=="FINISHED"))
        });
        self.report_cursor=cx.client.reports.len();
        if refresh && let Some(disk)=&self.disk {let _=disk.tx.send(Request::Directory(self.cwd.clone()));}
        self.edit_file_name(ui,cx);
        let search=(!self.search.is_empty()).then(||format!("*{}*",self.search.trim_matches('*')));
        let mut visible: Vec<usize>=self.entries.iter().enumerate().filter_map(|(i,e)| {
            let bytes=e.name.as_bytes();
            if search.as_ref().is_some_and(|pattern|!browser_glob_match(pattern.as_bytes(),bytes,true)){return None;}
            if e.name==".."{return Some(i);}
            if !self.show_hidden&&(e.name.starts_with('.')||e.name.ends_with('~'))||self.folders_only&&!e.directory{return None;}
            if self.filter_mask!=0 {
                let kind=if e.directory{1<<11}else {
                    browser_file_type(&e.name)|if self.filter_glob.split(';').any(|word|
                        !word.is_empty()&&browser_glob_match(word.as_bytes(),bytes,true)){1<<14}else{0}
                };
                if self.filter_mask&kind==0{return None;}
            }
            Some(i)
        }).collect();
        if matches!(self.sort,Sort::Modified|Sort::Size) {
            let mut missing=false;
            let mut paths=Vec::new();
            for &i in &visible {
                let path=&self.entries[i].path;
                if !self.details.contains_key(path) {
                    missing=true;
                    if self.pending_details.insert(path.clone()){paths.push(path.clone());}
                }
            }
            if !paths.is_empty() && let Some(disk)=&self.disk {
                let _=disk.tx.send(Request::SortDetails(paths));
            }
            if missing {ui.spinner();return;}
        }
        let details=&self.details;
        let order=self.sort;
        let descending=self.descending;
        visible.sort_by(|a,b| {
            let (a,b)=(&self.entries[*a],&self.entries[*b]);
            (b.name=="..").cmp(&(a.name=="..")).then(b.directory.cmp(&a.directory)).then_with(|| {
                let d=match order {
                    Sort::Name=>std::cmp::Ordering::Equal,
                    Sort::Modified=>details.get(&b.path).and_then(|d|d.modified).cmp(&details.get(&a.path).and_then(|d|d.modified)),
                    Sort::Size=>details.get(&b.path).and_then(|d|d.size).cmp(&details.get(&a.path).and_then(|d|d.size)),
                    Sort::Type=>Path::new(&a.name).extension().cmp(&Path::new(&b.name).extension()),
                }.then_with(||browser_natural_cmp(&a.name,&b.name));
                if descending{d.reverse()}else{d}
            })
        });
        if visible.is_empty(){ui.weak("No matching files");return;}
        let h=ui.spacing().interact_size.y;
        let grid=self.display==Display::Thumbnails;
        let horizontal=self.display==Display::Columns;
        let header=if grid{self.preview_size as f32+h*2.}else{h};
        let cell=self.preview_size as f32+ui.spacing().item_spacing.x*2.;
        let cols=if grid{(ui.available_width()/cell).floor().max(1.) as usize}else{1};
        let date_width=(ui.available_width()*0.19).min(140.);
        let size_width=(ui.available_width()*0.10).min(76.);
        let name_width=(ui.available_width()-date_width-size_width-2.*ui.spacing().item_spacing.x).max(0.);
        let now=chrono::Local::now().date_naive();
        if self.display==Display::List {
            ui.horizontal(|ui| {
                let owner=fields::space(area);
                for (column,mode,code,width) in [
                    ("Name",Sort::Name,1,name_width),
                    ("Date Modified",Sort::Modified,3,date_width),
                    ("Size",Sort::Size,4,size_width),
                ] {
                    let mark=if self.sort==mode {if self.descending{"▴"}else{"▾"}}else{""};
                    let response=ui.add(egui::Button::new(column).right_text(mark).truncate().min_size(vec2(width,h)));
                    if response.clicked() {
                        self.descending=self.sort==mode&&!self.descending;
                        self.sort=mode;
                        cx.client.set(&owner,"studio_settings",json!({"sort":code,"descending":self.descending}));
                    }
                }
            });
        }
        let mut to_open=None;
        let mut retain=HashSet::new();
        if let Some(path)=self.file.as_ref().filter(|p|self.display==Display::List&&is_image(p)) {
            retain.insert(path.clone());
            if !self.textures.contains_key(path)&&self.pending_previews.insert(path.clone())
                && let Some(disk)=&self.disk
            {
                let _=disk.tx.send(Request::Preview(path.clone(),self.preview_size));
            }
            if let Some(Some(image))=self.textures.get(path) {
                ui.horizontal(|ui| {
                    ui.image((image.id(),image.size_vec2()));
                    ui.strong(path.file_name().unwrap_or_default().to_string_lossy());
                });
            }
        }
        let position=self.scroll_to_rename.take().and_then(|name|visible.iter().position(|&i|self.entries[i].name==name));
        let area=cx.area;
        let width=self.column_width;
        let mut draw_entry=|ui: &mut Ui,index:usize,striped:bool|{
                        let e=&self.entries[index];
                        let path=&e.path;
                        let name=e.name.as_str();
                        let selected=self.selected_files.contains(name);
                        let response=if grid {
                            if !e.directory && is_image(path) {
                                retain.insert(path.clone());
                                if !self.textures.contains_key(path)&&self.pending_previews.insert(path.clone()) {
                                    if let Some(disk)=&self.disk {let _=disk.tx.send(Request::Preview(path.clone(),self.preview_size));}
                                }
                            }
                            tile(ui, name, if e.directory {"Folder"} else {extension(path)},self.textures.get(path).and_then(Option::as_ref),self.preview_size,selected)
                        } else {
                            if !self.details.contains_key(path)&&self.pending_details.insert(path.clone()) {
                                if let Some(disk)=&self.disk {let _=disk.tx.send(Request::Detail(path.clone()));}
                            }
                            let row_width=if horizontal{width}else{name_width};
                            let symbol=if e.directory{"FILE_FOLDER"}else if extension(path).eq_ignore_ascii_case("blend"){"FILE_BLEND"}else{"FILE"};
                            let bounds=egui::Rect::from_min_size(ui.next_widget_position(),vec2(
                                if horizontal{row_width}else{ui.available_width()},h));
                            let r=ui.interact(bounds,ui.id().with(index),egui::Sense::click());
                            if selected||r.hovered()||striped {
                                let fill=if selected{ui.visuals().selection.bg_fill}
                                    else if r.hovered(){egui::Color32::from_white_alpha(24)}
                                    else{egui::Color32::from_white_alpha(4)};
                                ui.painter().rect_filled(bounds,0.,fill);
                            }
                            let name_rect=egui::Rect::from_min_size(bounds.min,vec2(row_width,h));
                            let mut row=ui.new_child(egui::UiBuilder::new().id_salt(index).max_rect(name_rect)
                                .layout(egui::Layout::left_to_right(egui::Align::Center)));
                            row.set_clip_rect(ui.clip_rect().intersect(name_rect));
                            row.add_space(6.);
                            icons::labeled(&mut row,symbol,name,egui::Label::new(name).truncate(),egui::Sense::hover());
                            ui.allocate_space(vec2(row_width,h));
                            if !horizontal {
                                let detail=self.details.get(path);
                                let date=detail.and_then(|d|d.modified).map(|time|{
                                    let t:chrono::DateTime<chrono::Local>=time.into();
                                    if t.date_naive()==now {t.format("Today %H:%M").to_string()}
                                    else {t.format("%Y-%m-%d %H:%M").to_string()}
                                });
                                ui.add_sized([date_width,h],egui::Label::new(date.as_deref().unwrap_or("")).truncate());
                                let size=detail.and_then(|d|d.size).map(file_size);
                                ui.add_sized([size_width,h],egui::Label::new(size.as_deref().unwrap_or("")).truncate());
                            }
                            r
                        };
                        if response.clicked(){
                            let mods=ui.input(|i|i.modifiers);
                            cx.client.op_in("file.select",json!({"open":false,"extend":mods.command,"fill":mods.shift}),
                                OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",
                                    members:json!({"event":{"entry_name":name,"directory":self.cwd.to_string_lossy(),"value":"RELEASE"}})});
                            if !mods.command&&!mods.shift{self.selected_files.clear();}
                            if !mods.command||!self.selected_files.remove(name){self.selected_files.insert(name.to_owned());}
                            self.file=Some(path.clone());
                        }
                        if response.double_clicked()||self.single_click_folders&&e.directory&&response.clicked()
                            &&!ui.input(|i|i.modifiers.any())
                        {to_open=Some((path.clone(),e.directory));}
                        if response.secondary_clicked()&&!selected {
                            cx.client.op_in("file.select",json!({"open":false,"deselect_all":true}),
                                OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",
                                    members:json!({"event":{"entry_name":name,"directory":self.cwd.to_string_lossy(),"value":"RELEASE"}})});
                            self.selected_files.clear();
                            self.selected_files.insert(name.to_owned());
                            self.file=Some(path.clone());
                        }
                        response.context_menu(|ui| {
                            if ui.button("Copy Path").clicked(){ui.ctx().copy_text(path.to_string_lossy().into_owned());ui.close();}
                            if ui.add_enabled(name!="..",egui::Button::new("Rename…")).clicked() {
                                cx.client.op_in("file.rename",json!({}),OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",
                                    members:json!({"event":{"entry_name":name,"directory":self.cwd.to_string_lossy()}})});
                                ui.close();
                            }
                            if ui.add_enabled(name!="..",egui::Button::new("Move to Trash…")).clicked() {
                                cx.client.op_in("file.delete",json!({}),OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",
                                    members:json!({"event":{"entry_name":name,"directory":self.cwd.to_string_lossy()}})});
                                ui.close();
                            }
                        });
        };
        if horizontal {
            let spacing=ui.spacing().item_spacing;
            let stride=width+spacing.x;
            let rows=((ui.available_height()-h+spacing.y)/(h+spacing.y)).floor().max(1.) as usize;
            let columns=visible.len().div_ceil(rows);
            let mut scroll=ScrollArea::horizontal().id_salt(("file-columns",area));
            if let Some(index)=position{scroll=scroll.horizontal_scroll_offset((index/rows) as f32*stride);}
            scroll.show_viewport(ui,|ui,view|{
                let start=(view.min.x/stride).floor().max(0.) as usize;
                let end=((view.max.x/stride).ceil().max(0.) as usize).min(columns);
                ui.set_min_width(columns as f32*stride);
                ui.horizontal_top(|ui|{
                    if start>0{ui.add_space((start as f32*stride-spacing.x).max(0.));}
                    for column in start..end {
                        let first=column*rows;
                        ui.vertical(|ui|for &index in &visible[first..(first+rows).min(visible.len())] {
                            draw_entry(ui,index,false);
                        });
                    }
                });
            });
        }else{
            let mut scroll=ScrollArea::vertical().id_salt(("file-list",area));
            if let Some(index)=position{
                let row_height=header+ui.spacing().item_spacing.y;
                scroll=scroll.vertical_scroll_offset((index/cols) as f32*row_height);
            }
            if !grid{ui.spacing_mut().item_spacing.y=0.;}
            scroll.show_rows(ui,header,visible.len().div_ceil(cols),|ui,range|{
                for row in range{
                    let first=row*cols;
                    ui.push_id(row,|ui|ui.horizontal(|ui|for &index in &visible[first..(first+cols).min(visible.len())]{
                        draw_entry(ui,index,!grid&&row%2==1);
                    }));
                }
            });
        }
        self.textures.retain(|path,_|retain.contains(path));
        self.pending_previews.retain(|path|retain.contains(path));
        if let Some((path,folder))=to_open {
            if folder {self.navigate(path,true);} else {open_file(cx,&path);}
        }
    }

    fn places(&mut self,ui: &mut Ui,cx: &mut Cx<'_>,document:&Path) {
        let entry=|ui:&mut Ui,label:&str,path:&Path,icon:&str,selected:bool,valid:bool| {
            ui.add_enabled(valid,egui::Button::selectable(selected,icons::rich(ui,icon,label)).frame(selected)
                .right_text("").truncate().min_size(vec2(ui.available_width(),ui.spacing().interact_size.y)))
                .on_hover_text(path.display().to_string()).clicked()
        };
        let mut jump=None;
        place_panel(ui,"Bookmarks",|ui| {
            let allowed=!self.cwd.as_os_str().is_empty()&&self.native_directory==self.cwd;
            if ui.add_enabled(allowed,egui::Button::new(icons::rich(ui,"ADD","Add Bookmark"))
                .min_size(vec2(ui.available_width(),ui.spacing().interact_size.y))).clicked(){
                cx.client.op("file.bookmark_add",json!({}),cx.area);
            }
            self.bookmarks(ui,cx);
        });
        place_panel(ui,"System",|ui| {
            if let Some(path)=document.parent().filter(|path|!path.as_os_str().is_empty())
                && entry(ui,"Current File",path,"CURRENT_FILE",self.cwd==path,true) {
                jump=Some(path.to_owned());
            }
            static FOLDERS: LazyLock<Vec<(&'static str,&'static str,PathBuf,bool)>>=LazyLock::new(system_locations);
            for (label,icon,path,available) in FOLDERS.iter() {
                if entry(ui,label,path,icon,self.cwd==*path,*available){jump=Some(path.clone());}
            }
        });
        place_panel(ui,"Volumes",|ui| {
            static VOLUMES: LazyLock<Vec<PathBuf>>=LazyLock::new(volumes);
            for path in VOLUMES.iter() {
                let label=path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                if entry(ui,&label,path,"DISK_DRIVE",self.cwd==*path,true){jump=Some(path.clone());}
            }
        });
        place_panel(ui,"Recent",|ui| {
            let recent=ui.data(|data|data.get_temp::<Arc<Vec<String>>>(egui::Id::new("studio.recent"))).unwrap_or_default();
            let mut paths=HashSet::new();
            for path in recent.iter().filter_map(|file|Path::new(file).parent()).filter(|path|paths.insert(*path)) {
                let label=path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                if entry(ui,&label,path,"FILE_FOLDER",self.cwd==path,true){jump=Some(path.to_owned());}
            }
        });
        if let Some(path)=jump{self.navigate(path,true);}
    }

    fn bookmarks(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        let area=cx.area;
        let key=format!("files:bookmarks:{area}");
        let code=format!("return {}.studio_bookmarks",fields::space(area));
        let Some(bookmarks)=query(cx,&key,&code,Value::Null).and_then(Value::as_array) else{return;};
        let mut jump=None;
        let mut remove=None;
        ui.vertical(|ui|for (i,row) in bookmarks.iter().enumerate() {
            let Some(path)=row[1].as_str().map(Path::new) else{continue;};
            let label=row[0].as_str().map_or_else(||path.file_name().unwrap_or(path.as_os_str()).to_string_lossy(),std::borrow::Cow::Borrowed);
            let selected=self.cwd==path;
            let response=ui.add(egui::Button::selectable(selected,icons::rich(ui,"BOOKMARKS",&label)).frame(selected)
                .right_text("").truncate().min_size(vec2(ui.available_width(),ui.spacing().interact_size.y)))
                .on_hover_text(path.display().to_string());
            if response.clicked(){jump=Some(path.to_owned());}
            response.context_menu(|ui|if ui.button("Remove Bookmark").clicked(){remove=Some(i);ui.close();});
        });
        if let Some(path)=jump{self.navigate(path,true);}
        if let Some(index)=remove{cx.client.op("file.bookmark_delete",json!({"index":index}),area);}
    }

    fn edit_file_name(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        let Some(edit)=self.name_edit.as_mut() else{return;};
        let mut open=true;
        let mut submit=false;
        let mut cancel=ui.input(|i|i.key_pressed(egui::Key::Escape));
        let title=if edit.source.is_some(){"Rename"}else{"New Folder"};
        egui::Window::new(title).id(egui::Id::new(("file-name",cx.area))).open(&mut open).collapsible(false).resizable(false).show(ui.ctx(),|ui| {
            let response=ui.text_edit_singleline(&mut edit.input);
            let valid=!edit.input.is_empty()&&!matches!(edit.input.as_str(),"."|"..")&&!edit.input.contains(['/','\\','\0']);
            submit=valid&&response.lost_focus()&&ui.input(|i|i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                if ui.add_enabled(valid,egui::Button::new(title)).clicked(){submit=true;}
                if ui.button("Cancel").clicked(){cancel=true;}
            });
        });
        if !open||cancel {
            if let Some(source)=edit.source.as_deref(){
                cx.client.set(&fields::space(cx.area),"studio_settings",json!({"cancel_rename":source,"directory":edit.directory}));
            }
            self.name_edit=None;return;
        }
        if !submit{return;}
        let edit=self.name_edit.take().unwrap();
        let (id,args,members)=if let Some(source)=edit.source {
            ("file.rename",json!({}),json!({"event":{"entry_name":source,"text":edit.input,"directory":edit.directory}}))
        }else{
            ("file.directory_new",json!({"directory":edit.directory.join(edit.input),"open":false,"confirm":false}),Value::Null)
        };
        cx.client.op_in(id,args,OpContext {area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members});
    }

    fn asset_library(&mut self,name: &str) {
        self.lib=name.to_owned();
        self.asset=None;
        self.catalog.clear();
        self.catalog_id.clear();
        self.catalog_edit=None;
        self.inventory=None;
    }

    fn assets(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        let area=cx.area;
        self.asset_jobs(ui,cx);
        let Some(preferences)=query(cx,&format!("assets:libraries:{area}"),
            "const p=C.preferences; return [Array.from(p.filepaths._studio_asset_libraries,l=>[l.name,l._studio_asset_path??l.path,l.use_remote_url,l.enabled,l.import_method,l.use_relative_path]),p.system.use_online_access,p.extensions.use_online_access_handled]",
            Value::Null) else{ui.spinner();return;};
        let Some(folders)=preferences[0].as_array().cloned() else{ui.spinner();return;};
        let offline=preferences[1]!=true&&preferences[2]!=true&&self.inventory.as_ref().is_some_and(|(_,listed)|
            listed["assets"].as_array().is_some_and(|rows|!rows.is_empty()))&&
            (matches!(self.lib.as_str(),"ALL"|"ONLINE_ESSENTIALS")||folders.iter().any(|row|row[0]==self.lib&&row[2]==true));
        let key=format!("assets:inventory:{area}");
        let basics=[("","Current File"),("ALL","All Libraries"),("ESSENTIALS","Essentials"),("ONLINE_ESSENTIALS","Online Essentials")];
        let mut pick=None;
        let mut refresh=false;
        let catalog_width=cx.client.side_region_width("TOOLS").unwrap_or(240.).min(ui.available_width()*0.75);
        ui.horizontal(|ui| {
            ui.add_space(8.);
            let label=basics.iter().find(|(id,_)|*id==self.lib).map_or(self.lib.as_str(),|(_,title)|*title);
            egui::ComboBox::from_id_salt("asset_libraries").width((catalog_width-40.).max(60.)).selected_text(label).show_ui(ui,|ui| {
                for (id,title) in basics {
                    if ui.selectable_label(self.lib==id,title).clicked(){pick=Some(id);}
                }
                for item in &folders {
                    let name=item[0].as_str().unwrap_or_default();
                    if item[3]!=false&&!name.is_empty()&&ui.selectable_label(self.lib==name,name).clicked(){pick=Some(name);}
                }
            });
            refresh=ui.button(icons::rich(ui,"FILE_REFRESH","")).on_hover_text("Refresh Asset Library").clicked();
            if offline {
                let note="Internet access disabled, only showing assets that are available offline.";
                ui.add_space(6.);
                icons::label(ui,"INTERNET_OFFLINE",note);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui| {
                    if ui.button(icons::rich(ui,"CHECKMARK","Allow Online Access")).clicked() {
                        cx.client.op("extensions.userpref_allow_online",json!({}),area);
                    }
                    if ui.button(icons::rich(ui,"X","Continue Offline")).clicked() {
                        cx.client.set("C.preferences.extensions","use_online_access_handled",json!(true));
                    }
                });
            }
        });
        if let Some(lib)=pick.filter(|lib|*lib!=self.lib) {
            self.asset_library(lib);
            cx.client.set(&fields::space(area),"studio_settings",json!({"library":lib}));
            cx.client.invalidate(&key);
        }
        let all=self.lib=="ALL";
        let local=self.lib.is_empty()||all;
        let mut roots=Vec::new();
        if (all||self.lib=="ESSENTIALS") && let Some(root)=essentials_root(){roots.push(("ESSENTIALS",root,"ESSENTIALS"));}
        for item in &folders {
            if let (Some(name),Some(path))=(item[0].as_str(),item[1].as_str()) && item[2]!=true&&item[3]!=false
                && !path.is_empty()&&(all||self.lib==name)
            {roots.push((name,Path::new(path),"CUSTOM"));}
        }
        let online=if all {Some("")}else if self.lib=="ONLINE_ESSENTIALS" {Some("ESSENTIALS")}
            else{folders.iter().find(|l|l[0]==self.lib&&l[2]==true&&l[3]!=false).and_then(|l|l[0].as_str())};
        if refresh {
            cx.client.invalidate(&key);
            self.inventory=None;
            self.external_previews.clear();
            for (query,_) in self.preview_queries.drain(){cx.client.invalidate(&query);}
            for (name,root,_) in &roots {
                cx.client.invalidate(&library_query_key(area,name,root));
                if self.library_files.get(*root).is_some_and(Option::is_some){self.library_files.remove(*root);}
            }
            if let Some(online)=online {
                cx.client.op_in("asset.library_reload_listing",json!({}),OpContext {area,region:"WINDOW",exec:"EXEC_DEFAULT",
                    members:json!({"asset_library_reference":{"asset_library_type":if all{"ALL"}else if online=="ESSENTIALS"{"ONLINE_ESSENTIALS"}else{"CUSTOM"},
                        "asset_library_identifier":online}})});
                self.watch_asset_jobs();
            }
        }
        let mut pending=false;
        let revision=cx.client.revision();
        for (_,root,_) in roots.iter().copied() {
            if !self.library_files.contains_key(root) && let Some(disk)=&self.disk {
                self.library_files.insert(root.to_owned(),None);
                let _=disk.tx.send(Request::AssetPaths(root.to_owned()));
                cx.client.invalidate(&key);
                self.inventory=None;
            }
        }
        for (library,root,_) in roots.iter().copied() {
            match self.library_files.get(root).and_then(Option::as_ref) {
                Some(Ok(_))=>{}
                Some(Err(error))=>{ui.weak(format!("{library}: {error}"));}
                None=>pending=true,
            }
        }
        if pending{ui.spinner();return;}
        if self.inventory.as_ref().is_none_or(|(version,_)|*version!=revision) {
            match cx.client.query_versioned(&key,ASSET_INVENTORY,json!({"local":local,"online":online,
                "preferences":folders,"source":&self.lib})) {
                Some((version,Ok(value))) if version==revision&&value["source"]==self.lib=>{
                    let mut assets=value["assets"].as_array().cloned().unwrap_or_default();
                    let mut catalogs=HashMap::new();
                    let mut errors=Vec::new();
                    let mut loading=false;
                    for (library,root,kind) in roots {
                        let Some(Ok(files))=self.library_files.get(root).and_then(Option::as_ref) else {continue;};
                        let query=library_query_key(area,library,root);
                        let args=cx.client.library_stale(&query).then(||json!({"files":files,"root":root,"library":library,"library_type":kind}));
                        match cx.client.query_library(&query,DISK_ASSETS,args,root) {
                            Some(Ok(list))=>{
                                let prefs=folders.iter().find(|pref|pref[0]==library);
                                for asset in list["assets"].as_array().into_iter().flatten() {
                                    let mut asset=asset.clone();
                                    asset["library_import_method"]=if kind=="ESSENTIALS"{json!("PACK")}else{prefs.map_or(Value::Null,|p|p[4].clone())};
                                    asset["relative_path"]=prefs.map_or(Value::Null,|p|p[5].clone());
                                    assets.push(asset);
                                }
                                for catalog in list["catalogs"].as_array().into_iter().flatten() {
                                    if let Some(id)=catalog["id"].as_str(){catalogs.insert(id.to_owned(),catalog.clone());}
                                }
                                errors.extend(list["errors"].as_array().into_iter().flatten().cloned());
                            }
                            Some(Err(error))=>errors.push(json!(error)),
                            _=>loading=true,
                        }
                    }
                    if loading{ui.spinner();return;}
                    self.inventory=Some((version,Arc::new(json!({"assets":assets,"catalogs":catalogs.into_values().collect::<Vec<_>>(),"errors":errors}))));
                }
                Some((_,Ok(value))) if value["source"]!=self.lib=>{
                    cx.client.invalidate(&key);
                    ui.ctx().request_repaint();
                    ui.spinner();
                    return;
                }
                Some((version,Err(error))) if version==revision=>{ui.label(error);return;}
                _=>{ui.spinner();return;}
            }
        }
        let inventory=Arc::clone(&self.inventory.as_ref().unwrap().1);
        if let Some(errors)=inventory["errors"].as_array().filter(|list|!list.is_empty()){
            ui.weak(format!("{} files could not be read",errors.len()))
                .on_hover_text(errors.iter().filter_map(Value::as_str).take(5).collect::<Vec<_>>().join("\n"));
        }
        let rows=inventory["assets"].as_array().map(Vec::as_slice).unwrap_or_default();
        let root=fields::space(area);
        let revision=cx.client.revision();
        let catalog_key=format!("assets:catalogs:{area}");
        let catalog_code=format!("const s={root};const state=s.studio_state;const c=state?.library===params.library?s.studio_asset_catalogs:null;\
            const r=C.window.screen.areas[params.area]?.regions.find(r=>r.type==='WINDOW');\
            return c&&{{...c,collapsed:r?._studio_view_states.find(v=>v.id===params.view)?.collapsed??{{}}}}");
        let catalog_state=cx.client.query_versioned(&catalog_key,&catalog_code,json!({"library":&self.lib,"area":area,"view":CATALOG_VIEW}));
        let native=catalog_state.and_then(|(version,result)|(version==revision).then(||result.as_ref().ok()).flatten())
            .filter(|value|value.is_object()).cloned();
        let editable=native.as_ref().is_some_and(|state|state["edit"]==true);
        let defined_catalogs=native.as_ref().and_then(|v|v["rows"].as_array()).map(Vec::as_slice).unwrap_or_default();
        let other_catalogs=if editable{&[][..]}else{inventory["catalogs"].as_array().map(Vec::as_slice).unwrap_or_default()};
        let definitions=||other_catalogs.iter().chain(defined_catalogs);
        let ids:HashMap<_,_>=definitions().filter_map(|r|Some((r["id"].as_str()?,r["path"].as_str()?))).collect();
        let catalog_path=|row|asset_catalog_path(row,&ids,editable,native.is_some());
        if let Some(path)=ids.get(self.catalog_id.as_str()){
            self.catalog=(*path).to_owned();
        }else if editable&&!self.catalog_id.is_empty(){
            self.select_catalog(cx,"",None);
        }
        let mut catalogs=BTreeSet::new();
        for path in rows.iter().map(catalog_path).chain(definitions().map(|row|text(row,"path"))).filter(|s|!s.is_empty()) {
            let mut prefix=path;
            loop {catalogs.insert(prefix);if let Some((parent,_))=prefix.rsplit_once('/') {prefix=parent;}else{break;}}
        }
        ui.horizontal_top(|ui| {
            if self.catalog_sidebar&&(native.is_some()||!catalogs.is_empty()) {
                let width=catalog_width;
                ui.vertical(|ui| {
                    ui.set_width(width);
                    if ui.add_sized([width,theme::UNIT],egui::Button::selectable(self.catalog.is_empty(),"All")
                        .shortcut_text("")).clicked(){self.select_catalog(cx,"",None);}
                    let id_of=|path: &str|definitions().find(|r|r["path"]==path).and_then(|r|r["id"].as_str());
                    let view=editable.then(||{
                        let items=catalogs.iter().filter_map(|&path|{
                            Some(json!({"path":id_of(path)?,"name":path.rsplit('/').next(),"parent":catalog_parent(path).and_then(id_of),
                                "has_children":catalogs.iter().any(|&child|catalog_parent(child)==Some(path))}))
                        }).collect::<Vec<_>>();
                        json!({"id":CATALOG_VIEW,"kind":"ASSET_CATALOG","items":items,"active":&self.catalog_id,
                            "library":native.as_ref().and_then(|v|v["library"].as_str()).unwrap_or_default()})
                    });
                    let parents:HashSet<_>=catalogs.iter().filter_map(|path|catalog_parent(path)).collect();
                    let view_op=|cx: &mut Cx<'_>,op: &str,args: Value,mut event: Value,drag: Value|{
                        let Some(view)=view.as_ref() else{return;};
                        event["value"]=json!("PRESS");
                        let mut members=json!({"ui_view":view,"ui_view_owner":Client::rna_path(&root),"event":event});
                        if !drag.is_null(){members["ui_view_drag"]=drag;}
                        cx.client.op_in(op,args,OpContext {area,region:"WINDOW",exec:"INVOKE_DEFAULT",members});
                    };
                    let tree=ScrollArea::vertical().id_salt(("asset-catalog-tree",area)).show(ui,|ui|for &path in &catalogs {
                        let collapsed=|path:&str|if editable {
                            id_of(path).is_some_and(|id|native.as_ref().is_some_and(|v|v["collapsed"][id]==true))
                        }else{!self.expanded_catalogs.contains(path)};
                        let mut at=path;
                        let mut hidden=false;
                        while let Some(parent)=catalog_parent(at){hidden|=collapsed(parent);at=parent;}
                        if hidden{continue;}
                        let id=id_of(path);
                        let depth=path.bytes().filter(|c|*c==b'/').count() as f32;
                        let title=path.rsplit('/').next().unwrap_or(path);
                        let closed=collapsed(path);
                        ui.horizontal(|ui|{
                            ui.add_space(12.+depth*theme::UNIT);
                            if parents.contains(path) {
                                let icon=if closed{"RIGHTARROW"}else{"DOWNARROW_HLT"};
                                if ui.add(egui::Button::new(icons::rich(ui,icon,"")).frame_when_inactive(false))
                                    .on_hover_text(if closed{"Expand"}else{"Collapse"}).clicked()
                                {
                                    if let Some(id)=id.filter(|_|editable) {
                                        cx.client.edit("Toggle Catalog",
                                            "C.window.screen.areas[params.area].regions.find(r=>r.type==='WINDOW').studio_view_collapse(params.view,params.path,params.closed)",
                                            json!({"area":area,"view":CATALOG_VIEW,"path":id,"closed":!closed}));
                                    }else if closed{self.expanded_catalogs.insert(path.to_owned());}
                                    else{self.expanded_catalogs.remove(path);}
                                }
                            }else{ui.add_space(theme::UNIT);}
                            let button=egui::Button::selectable(self.catalog==path,title).frame_when_inactive(false)
                                .shortcut_text("").sense(egui::Sense::click_and_drag());
                            let response=ui.add_sized([ui.available_width(),theme::UNIT],button);
                            if response.clicked(){
                                self.catalog=path.to_owned();
                                match id.filter(|_|editable) {
                                    Some(id)=>{
                                        self.catalog_id=id.to_owned();
                                        view_op(cx,"ui.view_item_select",json!({}),json!({"item_path":id}),Value::Null);
                                    }
                                    None=>self.select_catalog(cx,path,id),
                                }
                            }
                            if editable&&let Some(id)=id {
                                if response.double_clicked(){self.catalog_edit=Some((id.to_owned(),title.to_owned()));}
                                response.dnd_set_drag_payload(CatalogDrag(id.to_owned()));
                                if let Some(source)=response.dnd_release_payload::<CatalogDrag>().filter(|source|source.0!=id) {
                                    view_op(cx,"ui.view_drop",json!({}),json!({"item_path":id,"source_path":&source.0}),Value::Null);
                                }
                                response.context_menu(|ui| {
                                    if ui.button("Rename Catalog").clicked(){self.catalog_edit=Some((id.to_owned(),title.to_owned()));ui.close();}
                                    if ui.button("New Subcatalog").clicked(){cx.client.op("asset.catalog_new",json!({"parent_path":path}),area);ui.close();}
                                    if ui.button("Delete Catalog").clicked(){cx.client.op("asset.catalog_delete",json!({"catalog_id":id}),area);ui.close();}
                                });
                            }
                        });
                    });
                    if ui.selectable_label(self.catalog=="/","Unassigned").clicked(){self.select_catalog(cx,"/",None);}
                    if editable&&!ui.ctx().egui_wants_keyboard_input()&&ui.rect_contains_pointer(tree.inner_rect) {
                        let key=|key|ui.input_mut(|i|i.consume_key(egui::Modifiers::NONE,key));
                        for (pressed,direction) in [(key(egui::Key::ArrowUp),"UP"),(key(egui::Key::ArrowDown),"DOWN"),
                            (key(egui::Key::ArrowLeft),"LEFT"),(key(egui::Key::ArrowRight),"RIGHT")]
                        {
                            if pressed{view_op(cx,"ui.view_item_navigate",json!({"direction":direction}),json!({}),Value::Null);}
                        }
                        if key(egui::Key::Delete)|key(egui::Key::X) {
                            view_op(cx,"ui.view_item_delete",json!({}),json!({"item_path":&self.catalog_id}),Value::Null);
                        }
                        if key(egui::Key::F2)&&let Some(path)=ids.get(self.catalog_id.as_str()) {
                            self.catalog_edit=Some((self.catalog_id.clone(),path.rsplit('/').next().unwrap_or(path).to_owned()));
                        }
                    }
                    if let Some(native)=native.as_ref().filter(|_|editable) {
                        if ui.button("New Catalog").clicked(){cx.client.op("asset.catalog_new",json!({"parent_path":""}),area);}
                        if ui.add_enabled(native["undo"]==true,egui::Button::new("Undo Catalog Edit")).clicked(){cx.client.op("asset.catalog_undo",json!({}),area);}
                        if ui.add_enabled(native["redo"]==true,egui::Button::new("Redo Catalog Edit")).clicked(){cx.client.op("asset.catalog_redo",json!({}),area);}
                        if ui.add_enabled(native["save"]==true,egui::Button::new("Save Catalogs")).clicked(){cx.client.op("asset.catalogs_save",json!({}),area);}
                    }
                });
                ui.separator();
            }
            let needle=self.search.to_lowercase();
            let catalog=&self.catalog;
            let mut filtered: Vec<_>=rows.iter().filter(|item| {
                let cat=catalog_path(item);
                (catalog.is_empty()||if catalog=="/"{cat.is_empty()}else{cat==catalog||cat.strip_prefix(catalog.as_str()).is_some_and(|c|c.starts_with('/'))})
                    && (needle.is_empty()||["name","type","description","author"].iter().any(|k|text(item,k).to_lowercase().contains(&needle)))
            }).collect();
            filtered.sort_unstable_by(|a,b|{
                let a_cat=catalog_path(a);let b_cat=catalog_path(b);
                a_cat.is_empty().cmp(&b_cat.is_empty())
                    .then_with(||browser_natural_cmp(a_cat,b_cat))
                    .then_with(||browser_natural_cmp(text(a,"name"),text(b,"name")))
                    .then_with(||browser_natural_cmp(text(a,"asset_library_identifier"),text(b,"asset_library_identifier")))
            });
            let width=ui.available_width();
            ui.vertical(|ui| {
                ui.set_width(width);
                self.asset_rows(ui,cx,&filtered,if local{defined_catalogs}else{&[]});
            });
        });
        self.catalog_name_editor(ui,cx);
    }

    fn select_catalog(&mut self,cx: &mut Cx<'_>,path: &str,id: Option<&str>) {
        self.catalog=path.to_owned();
        self.catalog_id=id.unwrap_or_default().to_owned();
        let visibility=if path=="/" {2}else if id.is_some(){1}else{0};
        cx.client.set(&fields::space(cx.area),"studio_asset_catalog",json!({"id":id,"visibility":visibility}));
    }

    fn catalog_name_editor(&mut self,ui: &Ui,cx: &mut Cx<'_>) {
        let Some((id,name))=self.catalog_edit.as_mut() else{return;};
        let mut open=true;
        let mut done=false;
        let cancel=ui.input(|i|i.key_pressed(egui::Key::Escape));
        egui::Window::new("Rename Catalog").id(egui::Id::new(("asset-catalog-name",cx.area))).open(&mut open).collapsible(false).show(ui.ctx(),|ui| {
            let input=ui.text_edit_singleline(name);
            let valid=!name.trim().is_empty()&&!name.contains(['/','\\',':','\0']);
            done=valid&&(ui.button("Rename").clicked()||input.lost_focus()&&ui.input(|i|i.key_pressed(egui::Key::Enter)));
        });
        if done&&!cancel{cx.client.set(&fields::space(cx.area),"studio_asset_catalog",json!({"id":id,"name":name}));}
        if !open||done||cancel{self.catalog_edit=None;}
    }

    fn watch_asset_jobs(&mut self) {
        let now=Instant::now();
        self.job_states.retain(|_,status|status=="RUNNING");
        self.poll_jobs_at=Some(now);
        self.poll_jobs_until=Some(now+Duration::from_secs(3));
    }

    fn asset_jobs(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        let now=Instant::now();
        const KEY: &str="assets:jobs";
        if self.poll_jobs_at.is_some_and(|time|now>=time) {
            cx.client.invalidate(KEY);
            self.poll_jobs_at=Some(now+Duration::from_millis(400));
        }
        let Some(answer)=query(cx,KEY,"return D.remote_asset_jobs??[]",json!({})) else {
            if let Some(at)=self.poll_jobs_at {ui.ctx().request_repaint_after(at.saturating_duration_since(now));}
            return;
        };
        let mut running=false;
        let mut refresh=false;
        for job in answer.as_array().into_iter().flatten() {
            let id=text(job,"id");
            let status=text(job,"status");
            let prior=self.job_states.insert(id.to_owned(),status.to_owned());
            if status=="RUNNING" {
                running=true;
            }else if prior.as_deref()!=Some(status) {
                refresh|=matches!(text(job,"kind"),"EXTERNAL_EDIT"|"LISTING"|"DOWNLOAD");
            }
        }
        if refresh {
            let area=cx.area;
            cx.client.invalidate(&format!("assets:inventory:{area}"));
            self.inventory=None;
            self.external_previews.clear();
            for (key,_) in self.preview_queries.drain(){cx.client.invalidate(&key);}
        }
        if running {
            self.poll_jobs_at.get_or_insert(now+Duration::from_millis(400));
        }else if self.poll_jobs_until.is_none_or(|until|now>=until) {
            self.poll_jobs_at=None;
        }
        if let Some(at)=self.poll_jobs_at {ui.ctx().request_repaint_after(at.saturating_duration_since(now));}
    }

    fn asset_rows(&mut self,ui: &mut Ui,cx: &mut Cx<'_>,rows: &[&Value],catalogs: &[Value]) {
        if rows.is_empty(){ui.weak("No matching assets");}
        let h=ui.spacing().interact_size.y;
        let pad=0.15*theme::UNIT;
        let cell=self.preview_size as f32+4.*pad;
        let grid=self.display==Display::Thumbnails;
        let mut retain=HashSet::new();
        let mut external=HashSet::new();
        if self.asset_details {
            let width=260.0_f32.min(ui.available_width()*0.5);
            let details=egui::Panel::right(egui::Id::new(("asset-details",cx.area))).resizable(true)
                .default_size(width).show_inside(ui,|ui|{
            let Some(active)=self.asset.as_deref().and_then(|key|rows.iter().copied().find(|e|asset_key(e)==key))else{return;};
            let name=text(active,"name");
            let ty=text(active,"type");
            ui.strong(name);
            if !text(active,"description").is_empty(){ui.label(text(active,"description"));}
            if !text(active,"author").is_empty(){ui.weak(text(active,"author"));}
            let key=format!("preview:{}",asset_key(active));
            let preview=if text(active,"asset_library_type")=="LOCAL" {
                let path=fields::named(&format!("D.{ty}"),name);
                retain.insert(key.clone());
                self.preview_texture(ui,cx,&key,&path,"image")
            }else{
                self.external_textures(ui,cx,&[active],"image",&mut external);
                self.external_previews.get(&(asset_key(active),"image")).and_then(Option::as_ref)
            };
            if let Some(image)=preview {
                let size=image.size_vec2();
                let limit=ui.available_width().min(ui.available_height()*0.30);
                if limit>0. {ui.image((image.id(),size*(limit/size.max_elem()).min(1.)));}
            }
            });
            cx.register_region("TOOL_PROPS",details.response.rect);
        }
        let cols=if grid{((ui.available_width()-pad*2.)/cell).floor().max(1.) as usize}else{1};
        let grid_row=cell+2.*(ui.text_style_height(&egui::TextStyle::Body)+1.);
        ui.spacing_mut().item_spacing.y=0.;
        ScrollArea::vertical().id_salt(("asset-list",cx.area)).show_rows(ui,if grid{grid_row}else{h},rows.len().div_ceil(cols),|ui,range| {
            if grid {
                self.external_textures(ui,cx,&rows[range.start*cols..(range.end*cols).min(rows.len())],"icon",&mut external);
            }
            for y in range {
                ui.horizontal(|ui|{
                    ui.spacing_mut().item_spacing.x=0.;
                    for &row in &rows[y*cols..((y+1)*cols).min(rows.len())] {
                    let name=text(row,"name");
                    let ty=text(row,"type");
                    let key=asset_key(row);
                    let path=(text(row,"asset_library_type")=="LOCAL").then(||fields::named(&format!("D.{ty}"),name));
                    let desc=text(row,"description");
                    let chosen=self.asset.as_ref()==Some(&key);
                    let response=if grid {
                        let size=self.preview_size;
                        let preview=if let Some(path)=&path {
                            retain.insert(key.clone());
                            self.preview_texture(ui,cx,&key,path,"icon")
                        }else{
                            self.external_previews.get(&(key.clone(),"icon")).and_then(Option::as_ref)
                        };
                        asset_tile(ui,name,ty,preview,size as f32,cell,grid_row,pad,chosen)
                    }else{ui.add(egui::Button::selectable(chosen,name).sense(egui::Sense::click_and_drag()))};
                    let mut select=response.clicked();
                    if response.double_clicked()&&path.is_none(){self.import_asset(cx,row);}
                    if response.drag_started() && let Some(drag)=AssetDrag::new(row,self.asset_import_method(row),self.import_flags) {
                        egui::DragAndDrop::set_payload(ui.ctx(),drag);
                        select=true;
                    }
                    let response=response.on_hover_text(desc);
                    response.context_menu(|ui| {
                        if let Some(path)=path.as_ref() {
                            let target=Client::rna_path(path);
                            if !catalogs.is_empty() {
                                ui.menu_button("Assign Catalog",|ui| {
                                    let mut assign=None;
                                    if ui.button("Unassigned").clicked(){assign=Some(("00000000-0000-0000-0000-000000000000",""));}
                                    for cat in catalogs {
                                        if ui.button(text(cat,"path")).clicked(){assign=Some((text(cat,"id"),text(cat,"simple_name")));}
                                    }
                                    if let Some((id,name))=assign {
                                        cx.client.edit("Assign Asset Catalog",&format!("const entry={path}; if(!entry?.asset_data) throw Error('Asset no longer exists'); entry.asset_data.catalog_id=params.id; entry.asset_data.catalog_simple_name=params.name;"),json!({"id":id,"name":name}));
                                        ui.close();
                                    }
                                });
                            }
                            if ui.button("Capture Screenshot Preview").clicked(){self.capture=Some(Capture::Select {asset:target.clone(),first:None});ui.close();}
                            if ui.button("Generate Preview").clicked(){
                                cx.client.op_in("ed.lib_id_generate_preview",json!({}),OpContext {area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members:json!({"id":target,"asset":Client::rna_path(path)})});
                                self.local_previews.remove(&key);ui.close();
                            }
                        } else {
                            let download=row["needs_download"]==true;
                            let label=if download{"Download"}else{match self.asset_import_method(row){0=>"Link",3=>"Pack",_=>"Append"}};
                            if ui.button(label).clicked(){
                                self.import_asset(cx,row);ui.close();
                            }
                            let blend=text(row,"full_library_path");
                            if blend.ends_with(".asset.blend") && row["is_online"]!=true
                                && ui.button("Capture Screenshot Preview").clicked()
                            {
                                let asset=json!({"full_library_path":blend,"id_type":blend_group(ty).unwrap_or_default(),"name":name});
                                self.capture=Some(Capture::Select {asset,first:None});ui.close();
                            }
                        }
                    });
                    if select{self.asset=Some(key);}
                    }
                });
            }
        });
        self.local_previews.retain(|key,_|retain.contains(key));
        self.local_queries.retain(|key,query| {
            let needed=retain.contains(key)&&!self.local_previews.contains_key(key);
            if !needed{cx.client.invalidate(query);}
            needed
        });
        self.external_previews.retain(|key,_|external.contains(key));
        self.preview_queries.retain(|key,rows| {
            let needed=rows.iter().any(|row|external.contains(row)&&!self.external_previews.contains_key(row));
            if !needed{cx.client.invalidate(key);}
            needed
        });
    }

    fn preview_texture(&mut self,ui: &Ui,cx: &mut Cx<'_>,key: &str,path: &str,scale: &str) -> Option<&TextureHandle> {
        let revision=cx.client.revision();
        if !self.local_previews.get(key).is_some_and(|(r,_)|*r==revision) {
            let query=self.local_queries.entry(key.to_owned()).or_insert_with(||format!("asset-preview:{}:{path}:{scale}",cx.area));
            if let Some(preview)=local_preview(cx,query,path,scale,revision) {
                self.local_previews.insert(key.to_owned(),(revision,preview.map(|image|ui.ctx().load_texture(key,image,TextureOptions::LINEAR))));
            }
        }
        self.local_previews.get(key).and_then(|(_,image)|image.as_ref())
    }

    fn external_textures(&mut self,ui: &Ui,cx: &mut Cx<'_>,rows: &[&Value],scale: &'static str,visible: &mut HashSet<(String,&'static str)>) {
        use std::collections::BTreeMap;
        let rev=cx.client.revision();
        let mut by_path=BTreeMap::<&str,Vec<(&Value,&str,String)>>::new();
        for &row in rows {
            if row["needs_download"]==true {continue;}
            let file=text(row,"full_library_path");
            let ty=text(row,"type");
            let kind=if row["is_online"]==true {online_collection(ty)}else{Some(ty)};
            let Some(kind)=kind else {continue;};
            let key=asset_key(row);
            if file.is_empty(){continue;}
            visible.insert((key.clone(),scale));
            if !self.external_previews.contains_key(&(key.clone(),scale)) {
                by_path.entry(file).or_default().push((row,kind,key));
            }
        }
        for (path,assets) in by_path {
            for assets in assets.chunks(128) {
                let requests:Vec<_>=assets.iter().map(|(row,ty,_)|json!({"type":ty,"name":text(row,"name"),"scale":scale})).collect();
                let cache_key=format!("assets:previews:{}:{path}:{requests:?}",cx.area);
                self.preview_queries.entry(cache_key.clone()).or_insert_with(||assets.iter().map(|(_,_,key)|(key.clone(),scale)).collect());
                let code="return D.libraries.previews(params.path,params.requests)";
                let args=json!({"path":path,"requests":requests});
                let answer=if let Some(root)=assets.first().and_then(|(row,_,_)|row["library_root"].as_str()){
                    cx.client.query_library(&cache_key,code,Some(args),Path::new(root))
                }else{cx.client.query_versioned(&cache_key,code,args).filter(|(version,_)|*version==rev).map(|(_,reply)|reply)};
                let Some(Ok(answer))=answer else {continue;};
                for ((_,_,key),record) in assets.iter().zip(answer.as_array().into_iter().flatten()) {
                    let preview=decode_preview(record).map(|image|ui.ctx().load_texture(format!("{scale}:{key}"),image,TextureOptions::LINEAR));
                    self.external_previews.insert((key.clone(),scale),preview);
                }
            }
        }
    }

    fn asset_import_method(&self,row: &Value) -> i64 {
        match self.import_method {
            3=>row["preferred_import_method"].as_i64().filter(|m|(0..=3).contains(m))
                .or_else(||match row["library_import_method"].as_str(){
                    Some("LINK")=>Some(0),Some("APPEND")=>Some(1),Some("APPEND_REUSE")=>Some(2),Some("PACK")=>Some(3),_=>None,
                }).unwrap_or(2),
            4=>3,
            0..=2=>self.import_method,
            _=>2,
        }
    }

    fn import_asset(&mut self,cx: &mut Cx<'_>,row: &Value) {
        if row["needs_download"]==true {
            cx.client.op("asset.asset_download",json!({
                "asset_library_type":row["asset_library_type"],"asset_library_identifier":row["asset_library_identifier"],
                "relative_asset_identifier":row["relative_asset_identifier"],
            }),cx.area);
            self.watch_asset_jobs();
            return;
        }
        let path=Path::new(text(row,"full_library_path"));
        if path.as_os_str().is_empty(){return;}
        let ty=text(row,"type");
        let name=text(row,"name");
        let group=if row["is_online"]==true {
            text(row,"relative_asset_identifier").strip_suffix(name).and_then(|p|p.strip_suffix('/')).and_then(|p|p.rsplit('/').next())
        }else{blend_group(ty)};
        let Some(group)=group else {return;};
        let directory=path.join(group);
        let method=self.asset_import_method(row);
        let link=matches!(method,0|3);
        let id=if link{"wm.link"}else{"wm.append"};
        let args=json!({"directory":format!("{}/",directory.display()),"filename":name,
            "filepath":directory.join(name).to_string_lossy(),"pack":method==3,
            "relative_path":row["relative_path"]!=false,"do_reuse_local_id":method==2,"clear_asset_data":!link,
            "instance_collections":self.import_flags&(if link{1}else{2})!=0});
        if let Some(root)=row["library_root"].as_str(){
            cx.client.queue_operator(id,json!([{"id":id,"args":args}]),OpContext {
                area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members:Value::Null
            },Some(PathBuf::from(root)),None);
        }else{cx.client.op(id,args,cx.area);}
    }

    fn screenshot(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        let Some(capture)=self.capture.take() else {return;};
        match capture {
            Capture::Select {asset,mut first}=> {
                if ui.input(|i|i.key_pressed(egui::Key::Escape)){return;}
                let ctx=ui.ctx();
                let window=ctx.viewport_rect();
                let mut picked=None;
                egui::Area::new(egui::Id::new(("asset-screenshot",cx.area))).order(egui::Order::Foreground)
                    .movable(false).fixed_pos(window.min).constrain(false).show(ctx,|ui| {
                        let (rect,response)=ui.allocate_exact_size(window.size(),egui::Sense::drag());
                        let painter=ui.painter_at(rect);
                        let color=ui.visuals().selection.stroke.color;
                        if response.drag_started() {
                            first=response.interact_pointer_pos().map(|p|p-response.drag_delta());
                        }
                        if let (Some(a),Some(b))=(first,response.interact_pointer_pos()) {
                            let selected=Rect::from_two_pos(a,b).intersect(window);
                            painter.rect_stroke(selected,0.,egui::Stroke::new(1.5,color),egui::StrokeKind::Inside);
                            if response.drag_stopped()&&selected.width()>0.&&selected.height()>0. {
                                picked=Some(([a,b],ui.input(|i|i.modifiers.shift)));
                            }
                        }
                        painter.text(rect.center_top()+vec2(0.,16.),egui::Align2::CENTER_TOP,
                            "Drag a preview region · Shift: square · Esc: cancel",egui::FontId::proportional(14.),ui.visuals().text_color());
                    });
                self.capture=if let Some((points,square))=picked {ctx.request_repaint();Some(Capture::Request {asset,points,window,square})}
                    else {Some(Capture::Select {asset,first})};
            }
            Capture::Request {asset,points,window,square}=> {
                let (send,payload)=mpsc::channel();
                let ctx=ui.ctx().clone();
                ui.ctx().request_screenshot(move|pixels| {
                    let ctx=ctx.clone();
                    std::thread::spawn(move|| {
                        let _=send.send(encode_capture(&pixels,points,window,square));
                        ctx.request_repaint();
                    });
                });
                self.capture=Some(Capture::Wait {asset,payload});
            }
            Capture::Wait {asset,payload}=>match payload.try_recv() {
                Ok(Ok(p))=>{
                    let external=asset["full_library_path"].is_string();
                    cx.client.op_in("asset.screenshot_preview",json!({"p1":p.p1,"p2":p.p2,"force_square":p.square}),
                        OpContext {area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members:json!({"asset":asset,"window_capture":{
                            "width":p.width,"height":p.height,"rgba":p.rgba,
                        }})});
                    if external {self.watch_asset_jobs();}
                }
                Ok(Err(error))=>{ui.weak(error);}
                Err(mpsc::TryRecvError::Empty)=>self.capture=Some(Capture::Wait {asset,payload}),
                Err(mpsc::TryRecvError::Disconnected)=>{ui.weak("The window capture did not return pixels");}
            },
        }
    }
}

pub(crate) struct AssetDrag {
    name:String,
    kind:String,
    operator:&'static str,
    placement:Value,
    source:Option<(String,PathBuf,Value)>,
}

impl AssetDrag {
    fn new(row:&Value,method:i64,flags:i64)->Option<Self> {
        let kind=text(row,"type");
        let local=text(row,"asset_library_type")=="LOCAL";
        let mut placement=json!({});
        let operator=match kind {
            "objects" if local=>"object.add_named",
            "objects"=>"object.transform_to_mouse",
            "collections" if local=>"object.collection_instance_add",
            "collections"=>{
                placement["use_instance"]=Value::Bool(flags&(if matches!(method,0|3){1}else{2})!=0);
                "object.collection_external_asset_drop"
            }
            "materials"=>"object.drop_named_material",
            "worlds"=>"view3d.drop_world",
            "node_groups"=>{
                placement["show_datablock_in_modifier"]=Value::Bool(local);
                "object.drop_geometry_nodes"
            }
            "images"=>"object.empty_image_add",
            _=>{
                placement["type"]=match kind {
                    "armatures"=>"ARMATURE","cameras"=>"CAMERA","curves"=>"CURVE","hair_curves"=>"CURVES",
                    "grease_pencils"=>"GREASEPENCIL_V3","lattices"=>"LATTICE","lights"=>"LIGHT",
                    "lightprobes"=>"LIGHT_PROBE","meshes"=>"MESH","metaballs"=>"META",
                    "pointclouds"=>"POINTCLOUD","speakers"=>"SPEAKER","volumes"=>"VOLUME",
                    _=>return None,
                }.into();
                "object.data_instance_add"
            }
        };
        let name=text(row,"name");
        let source=if local {None} else {
            let path=row["full_library_path"].as_str().filter(|path|!path.is_empty()&&row["needs_download"]!=true)?;
            let root=PathBuf::from(row["library_root"].as_str().or_else(||Path::new(path).parent()?.to_str())?);
            let linked=matches!(method,0|3);
            let mut options=json!({"link":linked,"pack":method==3,"relative":row["relative_path"]!=false,
                "reuse_local":method==2,"clear_asset_data":!linked});
            options[kind]=json!([name]);
            Some((path.to_owned(),root,options))
        };
        Some(Self{name:name.to_owned(),kind:kind.to_owned(),operator,placement,source})
    }

    pub(crate) fn label(&self)->&str {&self.name}

    pub(crate) fn drop_in_view(&self,client:&mut Client,area:u64,event:Value) {
        let code=r#"
const w=C.window, a=w?.screen?.areas.find(a=>a.session_uid===params.area);
const r=a?.regions.find(r=>r.type==="WINDOW");
if (a?.type!=="VIEW_3D"||!r) throw Error("The asset drop target is no longer a 3D Viewport");
return C.temp_override({window:w,area:a,region:r,event:params.event},()=>{
    const kind=params.kind;
    const s=w.screen;
    s._studio_history=false;
    const id=params.path
        ? D.libraries.load(params.path,params.options)[kind]?.[0]
        : D[kind]?.get(params.name);
    if (!id) throw Error(`Asset '${params.name}' is no longer available`);
    if (params.path&&(kind==="objects"||kind==="collections")) {
        const layer=C.view_layer;
        const active=layer.active_layer_collection.collection;
        for (const ob of C.selected_objects) ob.select_set(false);
        if (kind==="objects") {
            if (!Array.from(active.objects).some(ob=>ob.session_uid===id.session_uid)) active.objects.link(id);
            id.select_set(true);
            layer.objects.active=id;
        } else if (!params.placement.use_instance) {
            if (!Array.from(active.children).some(child=>child.session_uid===id.session_uid)) active.children.link(id);
            const objects=Array.from(id.all_objects);
            for (const ob of objects) ob.select_set(true);
            if (objects.length) layer.objects.active=objects[0];
        }
    }
    const [category,name]=params.operator.split(".");
    const op=bpy.ops[category][name];
    const args={session_uid:id.session_uid,...params.placement};
    if (["object.add_named","object.collection_instance_add","object.collection_external_asset_drop","object.data_instance_add"].includes(params.operator)) {
        args.drop_x=Math.round(params.event.x);
        args.drop_y=Math.round(params.event.y);
    }
    if (![...op("EXEC_DEFAULT",args)].includes("FINISHED")) {
        throw Error(`Cannot drop '${params.name}' here`);
    }
    s._studio_history=true;
});
"#;
        let (path,root,options)=self.source.as_ref().map_or((None,None,None),|(path,root,options)|
            (Some(path),Some(root.clone()),Some(options)));
        client.submit("Drop Asset",code,json!({"area":area,"event":event,"kind":self.kind,"name":self.name,
            "path":path,"options":options,"operator":self.operator,"placement":self.placement}),root);
    }
}

fn asset_tile(ui: &mut Ui,name: &str,kind: &str,preview: Option<&TextureHandle>,
    size: f32,width: f32,height: f32,pad: f32,selected: bool) -> egui::Response
{
    let (rect,response)=ui.allocate_exact_size(vec2(width,height),egui::Sense::click_and_drag());
    let card=rect.shrink(pad);
    if selected||response.hovered() {
        let fill=if selected{ui.visuals().selection.bg_fill}else{egui::Color32::from_white_alpha(22)};
        ui.painter().rect_filled(card,3.,fill);
    }
    let symbol=match kind {
        "brushes"=>"BRUSH_DATA","node_groups"=>"NODETREE","materials"=>"MATERIAL",
        "worlds"=>"WORLD","objects"=>"OBJECT_DATA","collections"=>"OUTLINER_COLLECTION",
        _=>"ASSET_MANAGER",
    };
    let (center,preview_rect) = {
        let center=card.center_top()+vec2(0.,pad+size/2.);
        (center,egui::Rect::from_center_size(center,vec2(size,size)))
    };
    if let Some(image)=preview {
        let extent=image.size_vec2()*(size/image.size_vec2().max_elem());
        ui.painter().image(image.id(),egui::Rect::from_center_size(center,extent),
            egui::Rect::from_min_max(egui::Pos2::ZERO,egui::pos2(1.,1.)),egui::Color32::WHITE);
    }else if let Some(image)=icons::image(ui,symbol){
        image.paint_at(ui,egui::Rect::from_center_size(center,vec2(32.,32.)));
    }
    if let Some(image)=icons::image(ui,symbol){
        image.paint_at(ui,egui::Rect::from_min_size(preview_rect.left_bottom()-vec2(0.,16.),vec2(16.,16.)));
    }
    let text=egui::Label::new(name).truncate().halign(egui::Align::Center);
    let label_rect=egui::Rect::from_min_max(egui::pos2(card.left(),preview_rect.bottom()),card.right_bottom());
    ui.put(label_rect,text);
    response
}

fn tile(ui: &mut Ui,name: &str,kind: &str,preview: Option<&TextureHandle>,size: u32,selected: bool) -> egui::Response {
    ui.vertical(|ui| {
        ui.set_max_width(size as f32);
        let image=if let Some(handle)=preview {
            let scale=(size as f32-2.)/handle.size_vec2().max_elem();
            egui::Button::image(egui::Image::new((handle.id(),scale*handle.size_vec2()))).selected(selected)
        }else {
            let icon=match kind {
                "brushes"=>"BRUSH_DATA","node_groups"=>"NODETREE","materials"=>"MATERIAL",
                "worlds"=>"WORLD","objects"=>"OBJECT_DATA","collections"=>"OUTLINER_COLLECTION",
                _=>"ASSET_MANAGER",
            };
            egui::Button::selectable(selected,icons::rich(ui,icon,""))
        }.frame_when_inactive(false);
        let r=ui.add_sized([size as f32,size as f32],image);
        let name=ui.add_sized([size as f32,ui.spacing().interact_size.y],egui::Button::selectable(selected,name).frame_when_inactive(false).truncate());
        r.union(name)
    }).inner
}

fn asset_catalog_path<'a>(row: &'a Value,ids: &HashMap<&str,&'a str>,editable: bool,has_native: bool) -> &'a str {
    ids.get(text(row,"catalog_id")).copied().unwrap_or_else(|| {
        if editable||has_native&&text(row,"asset_library_type")=="LOCAL"{""}else{text(row,"catalog")}
    })
}

fn asset_key(row: &Value) -> String {
    format!("{}:{}:{}:{}",text(row,"asset_library_identifier"),text(row,"full_library_path"),text(row,"type"),
        row["relative_asset_identifier"].as_str().unwrap_or_else(||text(row,"name")))
}

fn local_preview(cx: &mut Cx<'_>,key: &str,path: &str,scale: &str,revision: u64) -> Option<Option<ColorImage>> {
    let code=format!("const p={path}.preview;if(!p)return null;return [Array.from(p.{scale}_size),Array.from(p.{scale}_pixels)]");
    let (version,record)=cx.client.query_versioned(key,&code,Value::Null)?;
    if version!=revision {return None;}
    Some(record.as_ref().ok().and_then(decode_preview))
}

pub(crate) fn decode_preview(record: &Value) -> Option<ColorImage> {
    let (w,h)=(record[0][0].as_u64()? as usize,record[0][1].as_u64()? as usize);
    let pixels=record[1].as_array()?;
    if w==0||h==0||w.checked_mul(h)!=Some(pixels.len()){return None;}
    let mut result=Vec::with_capacity(w*h);
    for line in pixels.chunks_exact(w).rev() {
        for v in line {
            let packed=v.as_i64().unwrap_or_default() as u32;
            let [r,g,b,a]=packed.to_le_bytes();
            result.push(egui::Color32::from_rgba_unmultiplied(r,g,b,a));
        }
    }
    Some(ColorImage::new([w,h],result))
}

fn encode_capture(image: &ColorImage,points: [Pos2;2],window: Rect,square: bool) -> Result<CapturePayload,&'static str> {
    let [width,height]=image.size();
    if width==0||height==0||window.width()<=0.||window.height()<=0. {
        return Err("The window capture has no pixels");
    }
    let [p1,p2]=points.map(|p|[
        (width as f32*(p.x-window.min.x)/window.width()).round().clamp(0.,(width-1) as f32) as u32,
        (height as f32*(window.max.y-p.y)/window.height()).round().clamp(0.,(height-1) as f32) as u32,
    ]);
    Ok(CapturePayload {p1,p2,width,height,square,rgba:base64_pixels(image)})
}

fn base64_pixels(image: &ColorImage) -> String {
    const ALPHABET: &[u8;64]=b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out=String::with_capacity(image.pixels().len().saturating_mul(4).div_ceil(3).saturating_mul(4));
    let mut bytes=image.pixels().iter().flat_map(|p|p.to_srgba_unmultiplied());
    while let Some(a)=bytes.next(){
        let b=bytes.next();
        let c=bytes.next();
        out.push(ALPHABET[(a>>2) as usize] as char);
        out.push(ALPHABET[(((a&3)<<4)|(b.unwrap_or_default()>>4)) as usize] as char);
        out.push(b.map_or('=',|b|ALPHABET[(((b&15)<<2)|(c.unwrap_or_default()>>6)) as usize] as char));
        out.push(c.map_or('=',|c|ALPHABET[(c&63) as usize] as char));
    }
    out
}

fn open_file(cx: &mut Cx<'_>,path: &Path) {
    if is_image(path) {
        if let (Some(dir),Some(name))=(path.parent(),path.file_name()){
            cx.client.op("image.open",json!({"directory":dir.to_string_lossy(),"files":[{"name":name.to_string_lossy()}]}),cx.area);
        }
    }else if extension(path)=="blend" {
        cx.client.op("wm.open_mainfile",json!({"filepath":path.to_string_lossy()}),cx.area);
    }
}

fn place_panel(ui:&mut Ui,title:&str,content:impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(ui.visuals().panel_fill).corner_radius(3)
        .stroke(egui::Stroke::new(1.,egui::Color32::from_white_alpha(16))).inner_margin(egui::Margin::same(6))
        .show(ui,|ui| {
            egui::CollapsingHeader::new(title).default_open(true).show_unindented(ui,|ui| {
                egui::Frame::new().inner_margin(egui::Margin::symmetric(5,4))
                    .fill(ui.visuals().faint_bg_color).corner_radius(3).show(ui,content);
            });
        });
    ui.add_space(3.);
}

fn system_locations() -> Vec<(&'static str,&'static str,PathBuf,bool)> {
    let Some(home)=ba_protocol::platform::home_dir() else{return Vec::new();};
    let config=std::env::var_os("XDG_CONFIG_HOME").filter(|v|!v.is_empty())
        .map_or_else(||home.join(".config"),PathBuf::from);
    let raw=std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    let xdg=raw.lines().filter_map(|line|{
        let (key,value)=line.trim().split_once('=')?;
        Some((key,value.trim().strip_prefix('"')?.strip_suffix('"')?))
    }).collect::<HashMap<_,_>>();
    let mut paths=vec![("Home","HOME",home.clone(),true)];
    for (key,label,icon) in [("DESKTOP","Desktop","DESKTOP"),("DOCUMENTS","Documents","DOCUMENTS"),
        ("DOWNLOAD","Downloads","IMPORT"),("VIDEOS","Videos","FILE_MOVIE"),
        ("PICTURES","Pictures","FILE_IMAGE"),("MUSIC","Music","FILE_SOUND")] {
        let setting=format!("XDG_{key}_DIR");
        let path=match xdg.get(setting.as_str()).copied() {
            Some("$HOME")=>home.clone(),
            Some(value) if value.starts_with("$HOME/")=>home.join(&value[6..]),
            Some(value) if Path::new(value).is_absolute()=>PathBuf::from(value),
            _=>home.join(label),
        };
        if paths.iter().any(|(_,_,existing,_)|*existing==path){continue;}
        let exists=path.is_dir();
        paths.push((label,icon,path,exists));
    }
    paths
}

fn volumes() -> Vec<PathBuf> {
    #[cfg(target_os="linux")]
    if let Ok(table)=fs::read_to_string("/proc/self/mounts") {
        let mut paths:Vec<_>=table.lines().filter_map(|line| {
            let mut fields=line.split_ascii_whitespace();
            let device=fields.next()?;
            let mount=fields.next()?;
            if !device.starts_with("/dev/")||device.starts_with("/dev/loop"){return None;}
            let path=PathBuf::from(mount.replace("\\040"," ").replace("\\011","\t").replace("\\012","\n").replace("\\134","\\"));
            (!path.starts_with("/boot")&&!path.starts_with("/efi")).then_some(path)
        }).collect();
        paths.sort_unstable();
        paths.dedup();
        if !paths.is_empty(){return paths;}
    }
    #[cfg(target_os="macos")]
    if let Ok(entries)=fs::read_dir("/Volumes") {
        let mut paths:Vec<_>=entries.filter_map(Result::ok).map(|entry|entry.path()).collect();
        paths.sort_unstable();
        if !paths.is_empty(){return paths;}
    }
    #[cfg(target_os="windows")]
    return ('A'..='Z').map(|drive|PathBuf::from(format!("{drive}:\\"))).filter(|path|path.is_dir()).collect();
    #[cfg(not(target_os="windows"))]
    vec![PathBuf::from("/")]
}

fn extension(path: &Path) -> &str {path.extension().and_then(|e|e.to_str()).unwrap_or_default()}
fn is_image(path: &Path) -> bool {["png","jpg","jpeg","webp"].into_iter().any(|known|extension(path).eq_ignore_ascii_case(known))}

fn file_size(n: u64) -> String {
    if n<1024 {format!("{n} B")}
    else if n<1024*1024{format!("{:.1} KiB",n as f64/1024.)}
    else if n<1024*1024*1024{format!("{:.1} MiB",n as f64/(1024.*1024.))}
    else{format!("{:.1} GiB",n as f64/(1024.*1024.*1024.))}
}

fn online_collection(kind: &str) -> Option<&'static str> {
    Some(match kind.to_ascii_uppercase().as_str() {
        "ACTION"=>"actions","ARMATURE"=>"armatures","BRUSH"=>"brushes","CAMERA"=>"cameras","COLLECTION"=>"collections",
        "CURVE"=>"curves","CURVES"=>"hair_curves","GREASEPENCIL"=>"grease_pencils","IMAGE"=>"images","LATTICE"=>"lattices",
        "LIGHT"=>"lights","MATERIAL"=>"materials","MESH"=>"meshes","NODETREE"=>"node_groups","OBJECT"=>"objects",
        "POINTCLOUD"=>"pointclouds","SCENE"=>"scenes","SOUND"=>"sounds","TEXT"=>"texts","TEXTURE"=>"textures",
        "VOLUME"=>"volumes","WORLD"=>"worlds",_=>return None,
    })
}

fn blend_group(group: &str) -> Option<&'static str> {
    Some(match group {
        "actions"=>"Action","armatures"=>"Armature","brushes"=>"Brush","cameras"=>"Camera","collections"=>"Collection",
        "curves"=>"Curve","grease_pencils"=>"GreasePencil","images"=>"Image","lattices"=>"Lattice","lights"=>"Light",
        "materials"=>"Material","meshes"=>"Mesh","node_groups"=>"NodeTree","objects"=>"Object","pointclouds"=>"PointCloud",
        "scenes"=>"Scene","sounds"=>"Sound","texts"=>"Text","textures"=>"Texture","volumes"=>"Volume","worlds"=>"World",_=>return None,
    })
}
