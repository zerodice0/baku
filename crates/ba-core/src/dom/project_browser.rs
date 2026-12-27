use super::{Handle, Key, NativeEngine, Result, ShimError};
use std::{cmp::Ordering, collections::{BTreeSet, HashMap, VecDeque}, path::{Path,PathBuf}};

pub fn browser_file_type(name:&str) -> i64 {
    let Some(ext)=Path::new(name).extension().and_then(|s|s.to_str()) else{return 0;};
    match ext.to_ascii_lowercase().as_str() {
        "blend"|"ble" => 1<<2,
        s if s.strip_prefix("blend").is_some_and(|n|!n.is_empty()&&n.bytes().all(|c|c.is_ascii_digit()))=>1<<3,
        "png"|"jpg"|"jpeg"|"jpe"|"jp2"|"j2c"|"bmp"|"dds"|"sgi"|"rgb"|"rgba"|"tga"|"tif"|"tiff"|
        "exr"|"hdr"|"cin"|"dpx"|"psd"|"webp"|"avif"|"heic"|"jxl"|"qoi"|"gif"=>1<<4,
        "mov"|"avi"|"mp4"|"mpg"|"mpeg"|"webm"|"mkv"|"dv"|"flv"|"m4v"|"m2ts"|"mts"|"wmv"=>1<<5,
        "py"=>1<<6,
        "ttf"|"pfb"|"otf"|"woff"|"woff2"=>1<<7,
        "wav"|"mp3"|"ogg"|"oga"|"opus"|"flac"|"aac"|"m4a"|"aif"|"aiff"|"ac3"|"wma"=>1<<8,
        "txt"|"glsl"|"osl"|"data"|"pov"|"ini"|"mcr"|"inc"|"fountain"|"toml"=>1<<9,
        "zip"=>1<<10,
        "btx"=>1<<12,
        "app"|"download" if cfg!(target_os="macos")=>1<<15,
        "abc"=>1<<16,
        "obj"|"mtl"|"3ds"|"fbx"|"glb"|"gltf"|"svg"|"pdf"|"ply"|"stl"=>1<<17,
        "usd"|"usda"|"usdc"|"usdz"=>1<<18,
        "vdb"=>1<<19,
        _=>0,
    }
}

pub fn browser_natural_cmp(a: &str,b: &str) -> Ordering {
    let (mut a,mut b)=(a.as_bytes(),b.as_bytes());
    while let (Some(&x),Some(&y))=(a.first(),b.first()) {
        if x.is_ascii_digit()&&y.is_ascii_digit(){
            let an=a.iter().take_while(|x|x.is_ascii_digit()).count();
            let bn=b.iter().take_while(|x|x.is_ascii_digit()).count();
            let ar=&a[a[..an].iter().take_while(|&&x|x==b'0').count()..an];
            let br=&b[b[..bn].iter().take_while(|&&x|x==b'0').count()..bn];
            let cmp=ar.len().cmp(&br.len()).then_with(||ar.cmp(br)).then_with(||an.cmp(&bn));
            if cmp!=Ordering::Equal{return cmp;}
            a=&a[an..];b=&b[bn..];continue;
        }
        let cmp=x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
        if cmp!=Ordering::Equal{return cmp;}
        a=&a[1..];b=&b[1..];
    }
    a.len().cmp(&b.len())
}

pub fn browser_glob_match(pattern: &[u8],text: &[u8],fold: bool) -> bool {
    let normalize=|c:u8|if fold{c.to_ascii_lowercase()}else{c};
    let (mut p,mut t,mut star,mut retry)=(0,0,None,0);
    while t<text.len(){
        match pattern.get(p){
            Some(b'*')=>{star=Some(p);p+=1;retry=t;continue;}
            Some(b'[')=>match glob_class(&pattern[p+1..],normalize(text[t]),normalize){
                Some((stop,true))=>{p+=stop+2;t+=1;continue;}
                None if text[t]==b'['=>{p+=1;t+=1;continue;}
                _=>{}
            },
            Some(b'\\') if pattern.get(p+1).is_some_and(|&c|normalize(c)==normalize(text[t]))=>{p+=2;t+=1;continue;}
            Some(&c) if c==b'?'||normalize(c)==normalize(text[t])=>{p+=1;t+=1;continue;}
            _=>{}
        }
        let Some(s)=star else{return false;};
        retry+=1;t=retry;p=s+1;
    }
    pattern[p..].iter().all(|&c|c==b'*')
}

fn glob_class(pattern:&[u8],value:u8,normalize:impl Fn(u8)->u8) -> Option<(usize,bool)> {
    let neg=pattern.first().is_some_and(|b|matches!(b,b'!'|b'^'));
    let mut i=usize::from(neg);
    let mut matches=false;
    let start=i;
    loop {
        let c=*pattern.get(i)?;
        if c==b']'&&i>start{return Some((i,matches!=neg));}
        if pattern.get(i+1)==Some(&b'-')&&let Some(&end)=pattern.get(i+2)&&end!=b']'{
            matches|=(normalize(c)..=normalize(end)).contains(&value);
            i+=3;
        }else{matches|=normalize(c)==value;i+=1;}
    }
}

#[derive(Clone, Default)]
pub struct FileBrowserState {
    pub previous: Vec<PathBuf>,
    pub next: Vec<PathBuf>,
    pub selected: BTreeSet<String>,
    pub asset_selection_active: Option<String>,
    pub focus: Option<&'static str>,
    pub filter: String,
    pub selector: Option<&'static str>,
    temporary_area: Option<Handle>,
    pub selector_properties: serde_json::Map<String, serde_json::Value>,
    pub select_gesture: Option<FileSelectGesture>,
    pub scroll_timer: Option<u64>,
    pub scroll_serial: u64,
}

#[derive(Clone)]
pub struct FileSelectGesture {
    pub position: (i64,i64),
    pub button: String,
    pub properties: serde_json::Map<String,serde_json::Value>,
}

#[derive(Clone)]
pub struct FileTrashConfirmation {
    pub space: Handle,
    pub directory: PathBuf,
    pub names: BTreeSet<String>,
}

#[derive(Clone)]
pub struct FileEditorRequest {
    pub kind: &'static str,
    pub operator: &'static str,
    pub properties: serde_json::Map<String, serde_json::Value>,
    pub title: &'static str,
    pub mode: &'static str,
    pub filepath: String,
}

#[derive(Clone, Default)]
pub(super) struct BrowserStates {
    spaces: HashMap<Handle, FileBrowserState>,
    requests: VecDeque<FileEditorRequest>,
    pending_paths: HashMap<&'static str, (Handle, String)>,
    pending_trash: Option<FileTrashConfirmation>,
    recent_blends: Vec<String>,
}

impl NativeEngine {
    pub fn cancel_file_editor_request(&mut self, operator: &str) {
        self.browser_states.pending_paths.remove(operator);
        if operator=="file.delete" { self.browser_states.pending_trash=None; }
        for state in self.browser_states.spaces.values_mut() {
            if matches!((state.selector,operator),
                (Some("open"),"wm.open_mainfile") | (Some("save"),"wm.save_mainfile") |
                (Some("save_as"),"wm.save_as_mainfile") | (Some("recover"),"wm.recover_auto_save") |
                (Some("spz"),"wm.spz_import")
            ) {
                state.selector=None;
                state.selector_properties.clear();
            }
        }
    }

    pub fn file_trash_pending(&self) -> bool { self.browser_states.pending_trash.is_some() }
    pub fn set_file_trash_confirmation(&mut self, confirmation: FileTrashConfirmation) {
        self.browser_states.pending_trash=Some(confirmation);
    }
    pub fn take_file_trash_confirmation(&mut self) -> Option<FileTrashConfirmation> {
        self.browser_states.pending_trash.take()
    }
    pub(super) fn clear_file_editor_state(&mut self) {
        self.session_jobs_clear();
        self.asset_job_history.clear();
        let recent_blends=std::mem::take(&mut self.browser_states.recent_blends);
        self.browser_states=BrowserStates{recent_blends,..BrowserStates::default()};
    }

    pub fn recent_blend_files(&self) -> &[String] { &self.browser_states.recent_blends }

    pub fn set_recent_blend_files(&mut self, paths: Vec<String>) {
        self.browser_states.recent_blends = paths;
    }

    pub fn pending_file_dialog_path(&self, operator: &'static str) -> bool {
        self.browser_states.pending_paths.get(operator).is_some_and(|(handle,_)|self.value(*handle).is_ok())
    }

    pub fn push_file_editor_request(&mut self, request: FileEditorRequest) {
        self.browser_states.requests.push_back(request);
    }

    pub fn take_file_editor_request(&mut self) -> Option<FileEditorRequest> {
        self.browser_states.requests.pop_front()
    }

    pub fn file_dialog_path_target(&mut self, operator: &'static str, handle: Handle, property: &str) {
        self.browser_states.pending_paths.insert(operator,(handle,property.to_owned()));
    }

    pub fn take_file_dialog_path_target(&mut self, operator: &'static str) -> Option<(Handle,String)> {
        let (handle, property) = self.browser_states.pending_paths.remove(operator)?;
        self.value(handle).ok()?;
        Some((handle,property))
    }
}

impl NativeEngine {
    pub fn file_browser_state(&self, space: Handle) -> Option<&FileBrowserState> {
        self.browser_states.spaces.get(&space)
    }

    pub fn file_browser_state_mut(&mut self, space: Handle) -> &mut FileBrowserState {
        self.browser_states.spaces.entry(space).or_default()
    }

    pub fn show_temporary_file_browser(&mut self, area: Handle) -> Result<Handle> {
        let row = self.value(area)?;
        let active = Key::data(area.owner(), row.ptr("spacedata.first"));
        let regions = [row.ptr("regionbase.first"), row.ptr("regionbase.last")];
        let (width, height) = (row.int("winx"), row.int("winy"));
        let space = self.edit(|e| {
            let space = e.add(area.owner(), "SpaceFile", 1)?;
            let region = e.add(area.owner(), "ARegion", 1)?;
            e.int(space, "spacetype", 5)?;
            e.int(region, "regiontype", 0)?;
            e.int(region, "winx", width)?;
            e.int(region, "winy", height)?;
            e.prepend(area.key, "spacedata", space)?;
            e.ptr(active, "regionbase.first", regions[0])?;
            e.ptr(active, "regionbase.last", regions[1])?;
            e.ptr(area.key, "regionbase.first", region.old)?;
            e.ptr(area.key, "regionbase.last", region.old)?;
            e.int(area.key, "spacetype", 5)?;
            Ok(space)
        })?;
        let space = self.handle(space)?;
        self.file_browser_state_mut(space).temporary_area = Some(area);
        Ok(space)
    }

    pub fn close_file_browser_selector(&mut self, space: Handle) -> Result<()> {
        let Some(area) = self.file_browser_state(space).and_then(|state| state.temporary_area) else {
            let state = self.file_browser_state_mut(space);
            state.selector = None;
            state.selector_properties.clear();
            return Ok(());
        };
        let row = self.value(area)?;
        let browser = row.follow("spacedata.first").filter(|s| s.old() == space.old())
            .ok_or_else(|| ShimError::missing("temporary file browser"))?;
        let old = browser.follow("next").ok_or_else(|| ShimError::missing("previous editor"))?;
        let previous = Key::data(area.owner(), old.old());
        let previous_type = old.int("spacetype");
        let regions = [old.ptr("regionbase.first"), old.ptr("regionbase.last")];
        let parts = [row.ptr("regionbase.first"), browser.ptr("params")];
        self.edit(|e| {
            e.unlink(area.key, "spacedata", space.key)?;
            e.ptr(previous, "regionbase.first", 0)?;
            e.ptr(previous, "regionbase.last", 0)?;
            e.ptr(area.key, "regionbase.first", regions[0])?;
            e.ptr(area.key, "regionbase.last", regions[1])?;
            e.int(area.key, "spacetype", previous_type)?;
            for address in parts.into_iter().filter(|&p| p != 0) {
                e.delete(Key::data(area.owner(), address))?;
            }
            e.delete(space.key)
        })?;
        self.browser_states.spaces.remove(&space);
        Ok(())
    }

    pub fn file_browser_params(&self, space: Handle) -> Result<Option<Handle>> {
        let value = self.value(space)?;
        if value.ty() != "SpaceFile" { return Err(ShimError::value("expected a file browser")); }
        self.ptr(space, if value.int("browse_mode") == 0 { "params" } else { "asset_params" })
    }

    pub fn ensure_file_browser_params(&mut self, space: Handle) -> Result<Handle> {
        if let Some(p) = self.file_browser_params(space)? { return Ok(p); }
        let assets = self.value(space)?.int("browse_mode") != 0;
        let field = if assets { "asset_params" } else { "params" };
        let ty = if assets { "FileAssetSelectParams" } else { "FileSelectParams" };
        let base = if assets { "base_params." } else { "" };
        let key = self.edit(|e| {
            let key = e.add(space.key.owner, ty, 1)?;
            e.ptr(space.key, field, key.old())?;
            for (name, n) in [("active_file",-1),("highlight_file",-1),("sel_first",-1),("sel_last",-1),("flag",8),("thumbnail_size",96),("list_thumbnail_size",16),("list_column_size",240),("sort",1),("display",if assets {3} else {1}),("details_flags",3)] {
                e.int(key, &format!("{base}{name}"), n)?;
            }
            if assets {
                e.int(key,"asset_library_ref.type",2)?;
                e.int(key,"asset_library_ref.custom_library_index",-1)?;
                e.int(key,"import_method",3)?;
                e.int(key,"import_flags",1)?;
            }
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn file_browser_view_rect(&mut self, region: Handle, rect: [f32;4]) -> Result<()> {
        if self.value(region)?.ty()!="ARegion" {return Err(ShimError::value("expected a file browser region"));}
        self.edit(|edit|{
            for (field,v) in ["v2d.cur.xmin","v2d.cur.xmax","v2d.cur.ymin","v2d.cur.ymax"].into_iter().zip(rect) {
                edit.floats(region.key,field,&[v])?;
            }
            Ok(())
        })
    }

    pub fn studio_file_browser_state(&self, space: Handle) -> Result<serde_json::Value> {
        use serde_json::json;
        let assets=self.value(space)?.int("browse_mode")!=0;
        let Some(params)=self.file_browser_params(space)? else{return Ok(serde_json::Value::Null);};
        let record=self.value(params)?;
        let base=if assets {record.field("base_params").unwrap_or(record)}else{record};
        let session=self.file_browser_state(space);
        let flags=base.int("flag");
        let ty=record.int("asset_library_ref.type");
        let custom=usize::try_from(record.int("asset_library_ref.custom_library_index")).ok();
        let library=match ty {
            2=>"ALL".to_owned(),3=>"ESSENTIALS".to_owned(),4=>"ONLINE_ESSENTIALS".to_owned(),
            100.. =>self.with_user_preferences(|u|Ok(custom.and_then(|i|u.list(u.root(),"asset_libraries").nth(i))
                .and_then(|r|u.text(r,"name")).map(str::to_owned).unwrap_or_default()))?,
            _=>String::new(),
        };
        Ok(json!({"directory":base.string("dir"),"file":base.string("file"),"search":base.string("filter_search"),
            "display":base.int("display"),"sort":base.int("sort"),"size":base.int("thumbnail_size"),"column_width":base.int("list_column_size"),
            "descending":flags&2048!=0,"hidden":flags&8==0,"blends":flags&256!=0&&base.int("filter")==((1<<2)|(1<<11)),
            "folders_only":flags&128!=0,"filter_mask":if flags&256!=0{base.int("filter")}else{0},"filter_glob":base.string("filter_glob"),
            "rename":(base.int("rename_flag")==2).then(||base.string("renamefile")),
            "selected":session.map(|state|&state.selected),"library":library,
            "import_method":record.int("import_method"),"import_flags":record.int("import_flags"),
            "asset_catalog_visibility":record.int("asset_catalog_visibility"),"catalog_id":assets.then(||super::assets::catalog_id(record))}))
    }

    pub fn studio_file_browser_settings(&mut self, space: Handle, update: &serde_json::Value) -> Result<()> {
        let assets=self.value(space)?.int("browse_mode")!=0;
        let params=self.ensure_file_browser_params(space)?;
        let record=self.value(params)?;
        let base=if assets {record.field("base_params").unwrap_or(record)}else{record};
        let mut flags=base.int("flag");
        let prefix=if assets {"base_params."}else{""};
        let mut ints=Vec::<(String,i64)>::new();
        for (key,field) in [("display","display"),("sort","sort"),("size","thumbnail_size"),("column_width","list_column_size")] {
            if let Some(n)=update[key].as_i64().filter(|n|*n!=base.int(field)) {ints.push((format!("{prefix}{field}"),n));}
        }
        for (key,mask,negate) in [("descending",2048,false),("hidden",8,true),("blends",256,false)] {
            if let Some(value)=update[key].as_bool() {
                if value^negate{flags|=mask;}else{flags&=!mask;}
                if key=="blends"&&value&&base.int("filter")!=((1<<2)|(1<<11)){
                    ints.push((format!("{prefix}filter"),(1<<2)|(1<<11)));
                }
            }
        }
        if flags!=base.int("flag"){ints.push((format!("{prefix}flag"),flags));}
        if assets {
            if let Some(lib)=update["library"].as_str() {
                let (kind,index)=match lib {
                    ""=>(1,-1),"ALL"=>(2,-1),"ESSENTIALS"=>(3,-1),"ONLINE_ESSENTIALS"=>(4,-1),
                    name=>{
                        let index=self.with_user_preferences(|u|Ok(u.list(u.root(),"asset_libraries").position(|r|u.text(r,"name")==Some(name))))?
                            .ok_or_else(||ShimError::missing("asset library"))?;
                        (100,index as i64)
                    }
                };
                if record.int("asset_library_ref.type")!=kind||record.int("asset_library_ref.custom_library_index")!=index {
                    ints.extend([("asset_library_ref.type".into(),kind),("asset_library_ref.custom_library_index".into(),index),
                        ("asset_catalog_visibility".into(),0)]);
                }
            }
            if let Some(value)=update["import_method"].as_i64().filter(|n|(0..=4).contains(n)&&*n!=record.int("import_method")) {
                ints.push(("import_method".to_owned(),value));
            }
            if let Some(value)=update["import_flags"].as_i64().filter(|n|(0..=3).contains(n)&&*n!=record.int("import_flags")){
                ints.push(("import_flags".to_owned(),value));
            }
        }
        let search=update["search"].as_str().filter(|s|*s!=base.string("filter_search"));
        let cancel_rename=!assets&&update["cancel_rename"].as_str().is_some_and(|name|name==base.string("renamefile")&&base.int("rename_flag")==2)
            &&update["directory"].as_str()==Some(base.string("dir"));
        if search.is_none()&&ints.is_empty()&&!cancel_rename{return Ok(());}
        self.edit(|e|{
            if let Some(search)=search{e.string(params.key,&format!("{prefix}filter_search"),search)?;}
            if cancel_rename{
                e.string(params.key,"renamefile","")?;
                e.int(params.key,"rename_flag",0)?;
            }
            for (field,value) in ints{e.int(params.key,&field,value)?;}
            Ok(())
        })
    }

    pub fn file_browser_edit_fields(&mut self, block: Handle, strings: &[(&str, &str)], ints: &[(&str, i64)]) -> Result<()> {
        self.value(block)?;
        self.edit(|e| {
            for &(field, value) in strings { e.string(block.key, field, value)?; }
            for &(field, value) in ints { e.int(block.key, field, value)?; }
            Ok(())
        })
    }

    pub fn properties_pin(&mut self, space: Handle, target: Option<Handle>) -> Result<()> {
        let current = self.value(space)?.int("flag");
        let pointer = target.map(Handle::old).unwrap_or(0);
        self.edit(|e| {
            e.int(space.key, "flag", current ^ 2)?;
            e.ptr(space.key, "pinid", pointer)
        })
    }
}
