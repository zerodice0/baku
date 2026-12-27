use super::*;
use ba_blend::linker;
use std::collections::{HashMap,HashSet};

#[derive(Clone)]
struct Asset {
    key:String,
    name:String,
    kind:String,
    description:String,
    author:String,
    tags:Vec<String>,
    catalog_id:String,
    catalog:String,
    size:u64,
    modified:Option<SystemTime>,
}

fn catalogs(engine:&NativeEngine,run:&Run<'_>,key:&str,root:Option<&Path>) -> HashMap<String,String> {
    if let Some(rows)=engine.asset_browser_catalog_paths(key) {return rows.into_iter().collect();}
    let Some(root)=root else {return HashMap::new();};
    let Some(path)=root.join("blender_assets.cats.txt").to_str().map(str::to_owned) else {return HashMap::new();};
    let Ok(text)=run.jail.read(&path) else {return HashMap::new();};
    text.lines().filter_map(|row| {
        let (id,rest)=row.split_once(':')?;
        let (path,_)=rest.split_once(':')?;
        (id.len()==36 && !path.is_empty()).then(||(id.to_ascii_lowercase(),path.to_owned()))
    }).collect()
}

fn assets(file:&ba_blend::Blend<'_>,namespace:&str,paths:&HashMap<String,String>,size:u64,modified:Option<SystemTime>) -> Vec<Asset> {
    linker::inspect(file,true).into_iter().filter(|entry|!entry.linked).map(|entry| {
        let catalog=paths.get(&entry.catalog_id).cloned().unwrap_or_default();
        Asset{key:format!("{namespace}/{}/{}",entry.code,entry.name),name:entry.name,kind:entry.code,
            author:entry.author,description:entry.description,tags:entry.tags,catalog_id:entry.catalog_id,catalog,size,modified}
    }).collect()
}

fn disk_rows(run:&Run<'_>,root:&Path,remaining:&mut u64,out:&mut Vec<Asset>) -> Rna<()> {
    let Ok(root)=checked_resolved_path(run,"list",root,false) else {return Ok(());};
    let catalog=catalogs(run.engine,run,&root.to_string_lossy(),Some(&root));
    let mut dirs=vec![root];
    while let Some(dir)=dirs.pop() {
        for entry in fs::read_dir(dir).map_err(io)? {
            let entry=entry.map_err(io)?;
            let kind=entry.file_type().map_err(io)?;
            if kind.is_dir() {dirs.push(entry.path());continue;}
            if !kind.is_file() {continue;}
            let path=entry.path();
            if !extension(&path.to_string_lossy()).is_some_and(|ext|ext.eq_ignore_ascii_case("blend")) {continue;}
            let Some(path)=path.to_str() else {continue;};
            let metadata=entry.metadata().map_err(io)?;
            if metadata.len()>*remaining {continue;}
            *remaining-=metadata.len();
            let Ok(bytes)=run.jail.read_bytes("read_bytes",path,0,None,run.max_heap_bytes,run.max_heap_bytes) else {continue;};
            let limit=usize::try_from(run.max_heap_bytes).unwrap_or(usize::MAX);
            let Ok(blend)=ba_blend::Blend::parse_with_limit(&bytes,limit) else {continue;};
            out.extend(assets(&blend,path,&catalog,metadata.len(),metadata.modified().ok()));
        }
    }
    Ok(())
}

fn custom(engine:&NativeEngine,index:i64) -> Rna<Option<(String,Option<PathBuf>)>> {
    let Ok(index)=usize::try_from(index) else {return Ok(None);};
    let (user,len)=engine.with_user_preferences(|u| {
        let list=||u.list(u.root(),"asset_libraries");
        let row=list().nth(index).and_then(|addr| {
            let name=u.text(addr,"name")?.to_owned();
            let flag=u.int(addr,"flag").unwrap_or(0);
            if flag&2!=0 {return None;}
            let path=if flag&4!=0 {None} else {u.text(addr,"resolved_dirpath").filter(|p|!p.is_empty())
                .or_else(||u.text(addr,"dirpath")).filter(|p|!p.is_empty()).map(PathBuf::from)};
            Some((name,path))
        });
        Ok((row,list().count()))
    })?;
    if index<len {return Ok(user);}
    let Some(project)=engine.blender_project() else {return Ok(None);};
    let Some(entry)=project.list("asset_libraries").get(index-len) else {return Ok(None);};
    use ba_core::dom::ProjectValue;
    if !project.asset_library_enabled(entry) {return Ok(None);}
    let Some(name)=entry.get("name").and_then(ProjectValue::as_str) else {return Ok(None);};
    let path=entry.get("path").and_then(ProjectValue::as_str).map(|p|project.resolve_path_template(p)).transpose()?
        .map(|p|project.root.join(p));
    Ok(Some((name.to_owned(),path)))
}

pub(super) fn entries(editor:&Editor,run:&Run<'_>) -> Rna<Vec<Entry>> {
    let params=run.engine.value(editor.params)?;
    let library=params.int("asset_library_ref.type");
    let access=params.int("asset_access");
    let selection=if library>=100 {custom(run.engine,params.int("asset_library_ref.custom_library_index"))?} else {None};
    let mut rows=Vec::new();
    if access!=1 {
        if matches!(library,0..=2) {
            let saved=run.engine.file_path();
            let root=(!saved.is_empty()).then(||Path::new(&saved).parent()).flatten();
            rows.extend(assets(run.engine.document(),"LOCAL",&catalogs(run.engine,run,"",root),0,None));
        }
        let mut remaining=run.max_heap_bytes;
        let mut seen=HashSet::new();
        if library==2 {
            for (_,path,_) in run.engine.editor_asset_libraries()? {
                if seen.insert(path.clone())&&path.is_dir() {disk_rows(run,&path,&mut remaining,&mut rows)?;}
            }
        } else if let Some((_,Some(root)))=&selection {
            if root.is_dir() {disk_rows(run,root,&mut remaining,&mut rows)?;}
        }
    }
    if access!=2 && (matches!(library,2..=4) || selection.as_ref().is_some_and(|(_,path)|path.is_none())) && !run.policy.confined() {
        let online=crate::native_script_ops::ops::library_outliner::browser_listing(run)?;
        for entry in online.as_array().into_iter().flatten() {
            let text=|key|entry[key].as_str().unwrap_or_default();
            let id=text("asset_library_identifier");
            let allow=library==2 || matches!(library,3|4)&&id=="ESSENTIALS" || selection.as_ref().is_some_and(|(name,_)|name==id);
            if !allow {continue;}
            let meta=&entry["metadata"]["meta"];
            let value=|key|meta[key].as_str().unwrap_or_default().to_owned();
            let tags=meta["tags"].as_array().into_iter().flatten().filter_map(|t|t.as_str().or_else(||t["name"].as_str())).map(str::to_owned).collect();
            rows.push(Asset{key:format!("REMOTE/{id}/{}",text("relative_asset_identifier")),name:text("name").into(),kind:text("id_type").into(),
                description:value("description"),author:value("author"),tags,catalog_id:value("catalog_id"),catalog:text("catalog_path").into(),size:0,modified:None});
        }
    }
    let visibility=params.int("asset_catalog_visibility");
    let uuid=run.engine.asset_browser_catalog(editor.params)?;
    if visibility==1 {
        let path=rows.iter().find(|a|a.catalog_id==uuid && !a.catalog.is_empty()).map(|a|a.catalog.clone()).or_else(|| {
            let key=selection.as_ref().and_then(|(_,path)|path.as_ref()).map(|p|p.to_string_lossy()).unwrap_or_default();
            let saved=run.engine.file_path();
            let root=if key.is_empty() {(!saved.is_empty()).then(||Path::new(&saved).parent()).flatten()} else {Some(Path::new(key.as_ref()))};
            catalogs(run.engine,run,&key,root).remove(&uuid)
        });
        rows.retain(|a|a.catalog_id==uuid || path.as_ref().is_some_and(|p|a.catalog==*p || a.catalog.strip_prefix(p).is_some_and(|s|s.starts_with('/'))));
    } else if visibility==2 {rows.retain(|a|a.catalog.is_empty());}
    let search=params.string("base_params.filter_search").trim();
    if !search.is_empty() {
        let pattern=format!("*{}*",search.trim_matches('*'));
        let matches=|text:&str|glob_match(pattern.as_bytes(),text.as_bytes(),true);
        rows.retain(|a|matches(&a.name)||matches(&a.author)||matches(&a.description)||a.tags.iter().any(|tag|matches(tag)));
    }
    let sort=params.int("base_params.sort");
    let invert=params.int("base_params.flag")&2048!=0;
    rows.sort_unstable_by(|a,b| {
        let order=match sort {
            2=>a.kind.cmp(&b.kind),3=>b.modified.cmp(&a.modified),4=>b.size.cmp(&a.size),
            0|5=>a.catalog.is_empty().cmp(&b.catalog.is_empty()).then_with(||natural(&a.catalog,&b.catalog)),
            _=>Ordering::Equal,
        }.then_with(||natural(&a.name,&b.name)).then_with(||a.key.cmp(&b.key));
        if invert {order.reverse()} else {order}
    });
    Ok(rows.into_iter().map(|a|Entry{name:a.name,asset_id:Some(a.key),is_dir:false,size:a.size,modified:a.modified}).collect())
}
