use super::*;
use std::collections::{HashMap,HashSet};
use std::path::Component;

pub(super) fn relative(base: &Path, dest: &Path) -> String {
    let mut base = base.components().peekable();
    let mut dest_parts = dest.components().peekable();
    while base.peek().is_some() && base.peek() == dest_parts.peek() { base.next(); dest_parts.next(); }
    if matches!(base.peek(),Some(Component::Prefix(_) | Component::RootDir)) { return dest.to_string_lossy().into_owned(); }
    let result: PathBuf = base.map(|_| Component::ParentDir).chain(dest_parts).collect();
    format!("//{}",result.to_string_lossy().replace(std::path::MAIN_SEPARATOR,"/"))
}

fn source(run: &Run<'_>, entry: &ba_core::dom::ExternalPath) -> Rna<PathBuf> {
    let raw=run.engine.blender_project().filter(|_|entry.path.contains(['{','}']))
        .map(|p|p.resolve_path_template(&entry.path)).transpose()?;
    let raw=raw.as_deref().unwrap_or(&entry.path);
    if let Some(library)=&entry.library && let Some(relative)=raw.strip_prefix("//") {
        let lib=resolve_blender(library,run.engine);
        return Ok(lib.parent().unwrap_or_else(||Path::new("")).join(relative));
    }
    Ok(resolve_blender(raw,run.engine))
}

pub(super) fn report(run: &mut Run<'_>, _: &Kw, _: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    for entry in run.engine.project_external_paths(true) {
        let input=source(run,&entry)?;
        if let Ok(path) = checked_resolved_path(run,"exists",&input,false) && !path.exists() {
            if let Some(library)=&entry.library {
                w.push(format!("Path '{}' not found, from linked data-block '{}' (from library '{}')",
                    path.display(),entry.owner_name,resolve_blender(library,run.engine).display()));
            } else {
                w.push(format!("Path '{}' not found, from local data-block '{}'",path.display(),entry.owner_name));
            }
        }
    }
    Ok(FINISHED)
}

pub(super) fn find(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() {
        session::queue(run,"FILE_SELECTOR","file.find_missing_files","Find Missing Files","directory","",k);
        return Ok(MODAL);
    }
    let directory = checked_path(run,"list",string(k,"directory","")?,false)?;
    let find_all = flag(k,"find_all",false)?;
    let paths = run.engine.project_external_paths(false);
    let mut choices: HashMap<String, (u64,Option<PathBuf>)> = HashMap::new();
    let mut entries = Vec::new();
    for entry in paths {
        if entry.library.is_some() {continue;}
        let old=source(run,&entry)?;
        if !find_all && checked_resolved_path(run,"exists",&old,false).is_ok_and(|p| p.exists()) {continue;}
        let Some(name) = old.file_name().and_then(|s| s.to_str()) else { continue; };
        entries.push((name.to_owned(),entry));
        choices.entry(name.to_owned()).or_insert((0,None));
    }
    if choices.is_empty() { return Ok(FINISHED); }
    let mut stack = vec![(directory.clone(),0)];
    let mut visited = HashSet::new();
    while let Some((dir,depth)) = stack.pop() {
        if !visited.insert(dir.clone()) { continue; }
        let Ok(list) = fs::read_dir(&dir) else { continue; };
        for item in list.flatten() {
            let path = item.path();
            let Ok(meta) = fs::metadata(&path) else { continue; };
            if meta.is_dir() && depth <= 16 {
                if let Ok(path) = checked_resolved_path(run,"list",&path,false) { stack.push((path,depth+1)); }
            } else if meta.is_file() && let Some(name) = item.file_name().to_str()
                && let Some((size, best)) = choices.get_mut(name) && (best.is_none() || meta.len() > *size)
                && let Ok(candidate) = checked_resolved_path(run,"read",&path,false)
            {
                *size = meta.len();
                *best = Some(candidate);
            }
        }
    }
    let opened = run.engine.file_path();
    let base = Path::new(&opened).parent().filter(|p| p.is_absolute());
    let mut replacements = Vec::new();
    let mut libraries = Vec::new();
    for (name,mut entry) in entries {
        if let Some(path) = &choices[&name].1 {
            let was_relative = entry.path.starts_with("//");
            if run.engine.kind(entry.block).ok()==Some(Kind::Library)
                && run.engine.document().linked_ids_from(entry.block.old()).next().is_some()
            {
                libraries.push((run.engine.value(entry.block)?.id_name().to_owned(),path.to_string_lossy().into_owned(),was_relative));
            } else {
                entry.path = if was_relative && let Some(base) = base { relative(base,path) } else { path.to_string_lossy().into_owned() };
                replacements.push(entry);
            }
        } else { w.push(format!("Could not find '{name}' in '{}'",directory.display())); }
    }
    run.engine.project_replace_paths(replacements)?;
    let jail=run.jail.clone();
    let array_limit=run.max_array_length;
    let heap_limit=run.max_heap_bytes;
    for (name,path,relative) in libraries {
        let Ok(library)=run.engine.find(Kind::Library,&name) else {continue;};
        let relocated=run.engine.library_relocate(library,std::slice::from_ref(&path),relative,|path| {
            jail.read_bytes("read_bytes",path,0,None,array_limit,heap_limit).map_err(|e|ShimError::value(e.message))
        });
        match relocated {
            Ok(0) => w.push(format!("Could not relink any data-blocks from '{path}'")),
            Err(e) => w.push(format!("Could not relink '{path}': {}",e.message)),
            _ => (),
        }
    }
    Ok(FINISHED)
}

fn stale_bake_files(run: &Run<'_>, directory: &Path, keep: &HashSet<PathBuf>) -> Rna<(Vec<PathBuf>,Vec<PathBuf>)> {
    let mut dirs=Vec::new();
    let mut files=Vec::new();
    let mut stack=vec![directory.join("meta"),directory.join("blobs")];
    while let Some(dir)=stack.pop() {
        let path=checked_resolved_path(run,"write",&dir,true)?;
        if dir!=path && dir.canonicalize().is_ok_and(|p|p!=dir) {
            return Err(ShimError::value("cache directory aliases another path"));
        }
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>continue,
            Err(e)=>return Err(io(e)),
            Ok(m) if !m.is_dir()=>return Err(ShimError::value("cache path is not a directory")),
            _=>(),
        }
        for entry in fs::read_dir(&dir).map_err(io)? {
            let entry=entry.map_err(io)?;
            let ty=entry.file_type().map_err(io)?;
            let path=entry.path();
            if ty.is_dir() { stack.push(path); }
            else if !ty.is_file() {return Err(ShimError::value("cache directory contains a non-regular entry"));}
            else if !keep.contains(&path) {files.push(checked_resolved_path(run,"write",&path,true)?);}
        }
        dirs.push(dir);
    }
    Ok((files,dirs))
}

pub(super) fn unpack<const ITEM: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let kinds = [Kind::Image,Kind::Font,Kind::Sound,Kind::Volume];
    let method = choice(k,"method","USE_LOCAL",if ITEM { &["USE_LOCAL","WRITE_LOCAL","USE_ORIGINAL","WRITE_ORIGINAL"] } else { &["USE_LOCAL","WRITE_LOCAL","USE_ORIGINAL","WRITE_ORIGINAL","KEEP","REMOVE"] })?;
    let ids = if ITEM {
        let code = integer(k,"id_type",i32::from(u16::from_le_bytes(*b"IM")))? as u16;
        let Some(kind) = kinds.iter().copied().find(|kind| kind.code().as_bytes() == code.to_le_bytes()) else { return Ok(CANCELLED); };
        let name = string(k,"id_name","")?;
        let Some(id) = run.engine.items(kind).into_iter().find(|&id| run.engine.value(id).is_ok_and(|v| v.id_name()==name && v.ptr("id.lib")==0)) else { return Ok(CANCELLED); };
        vec![(kind,id)]
    } else {
        kinds.into_iter().flat_map(|k| run.engine.items(k).into_iter().filter(|&h| run.engine.value(h).is_ok_and(|v| v.ptr("id.lib")==0)).map(move |h| (k,h))).collect()
    };
    let node_bakes = if ITEM { Vec::new() } else { run.engine.project_packed_node_bakes() };
    if t.invoked() {
        if !node_bakes.is_empty() || ids.iter().any(|(_,id)| run.engine.project_packed_entries(*id).is_ok_and(|entries| !entries.is_empty())) { return Ok(INTERFACE); }
        if !ITEM { run.engine.set_use_autopack(false)?; }
        w.push("No packed files to unpack".into());
        return Ok(CANCELLED);
    }
    if method != "KEEP" {
        for (kind,id) in ids {
            let data = run.engine.project_packed_entries(id)?;
            if data.is_empty() { continue; }
            let name = run.engine.value(id)?.id_name().to_owned();
            let mut changes = Vec::new();
            for item in data.iter().rev() {
                let dir = match kind { Kind::Image=>"textures",Kind::Font=>"fonts",Kind::Sound=>"sounds",_=>"volumes" };
                let leaf = Path::new(item.path).file_name().and_then(|s| s.to_str()).unwrap_or(&name);
                let local = format!("//{dir}/{}",child(leaf)?);
                let rep = match method {
                    "REMOVE" => item.path.to_owned(),
                    "USE_ORIGINAL"|"WRITE_ORIGINAL" => if item.path.is_empty() { local } else { item.path.to_owned() },
                    _ => local,
                };
                if method != "REMOVE" {
                    let full = checked_path(run,"write",&rep,true)?;
                    if method.starts_with("WRITE_") || !full.is_file() {
                        let jail = &run.jail;
                        let journal = run.commands.files();
                        let mut key = None;
                        let saved = jail.write("write",&full.to_string_lossy(),item.bytes,&mut |path| { key = journal.before_write(path)?; Ok(()) })
                            .map_err(|e| io(e.message))?;
                        if let Some(key) = key { journal.after_write(&key); }
                        run.files.push(saved.to_string_lossy().into_owned());
                    }
                    changes.push((item.path.to_owned(),rep));
                }
            }
            run.engine.project_unpack_entries(id,&changes)?;
        }
    }
    for bake in node_bakes {
        if run.engine.file_path().is_empty() {
            w.push("Can only unpack bake if the current .blend file is saved".into());
            continue;
        }
        let local = method.ends_with("_LOCAL") || bake.target.disk.is_none();
        if !matches!(method,"KEEP"|"REMOVE") {
            let dir = if local { resolve_blender(&bake.local,run.engine) } else { bake.target.disk.clone().unwrap() };
            let dir=checked_path(run,"write",&dir.to_string_lossy(),true)?;
            let meta = checked_path(run,"write",&dir.join("meta").to_string_lossy(),true)?;
            let reuse = method.starts_with("USE_") && fs::read_dir(meta).is_ok_and(|mut iter| iter.next().is_some());
            if !reuse {
                let unpack=run.engine.project_node_bake_entries(&bake.target)?;
                let keep=unpack.iter().map(|(folder,entry)|Ok(dir.join(folder).join(child(entry.path)?)))
                    .collect::<Rna<HashSet<_>>>()?;
                let (stale,dirs)=stale_bake_files(run,&dir,&keep)?;
                let journal=run.commands.files();
                let keys=stale.iter().map(|p|journal.before_write(p).map_err(|e|io(e.message))).collect::<Rna<Vec<_>>>()?;
                for (folder,entry) in unpack {
                    let file = dir.join(folder).join(child(entry.path)?);
                    let full = checked_path(run,"write",&file.to_string_lossy(),true)?;
                    let journal = run.commands.files();
                    let mut key = None;
                    let saved = run.jail.write("write",&full.to_string_lossy(),entry.bytes,&mut |p| {
                        key = journal.before_write(p)?;
                        Ok(())
                    }).map_err(|e|io(e.message))?;
                    if let Some(key) = key { journal.after_write(&key); }
                    run.files.push(saved.to_string_lossy().into_owned());
                }
                for (path,key) in stale.into_iter().zip(keys) {
                    fs::remove_file(path).map_err(io)?;
                    if let Some(key)=key { run.commands.files().after_write(&key); }
                }
                for dir in dirs.into_iter().rev() {
                    match fs::remove_dir(dir) {
                        Err(e) if e.kind()==std::io::ErrorKind::DirectoryNotEmpty=>(),
                        Err(e)=>return Err(io(e)),
                        Ok(())=>(),
                    }
                }
            }
        }
        run.engine.project_finish_node_unpack(&bake.target,method=="KEEP",
            (local && !matches!(method,"KEEP"|"REMOVE")).then_some(bake.local.as_str()))?;
    }
    if !ITEM { run.engine.set_use_autopack(false)?; }
    Ok(FINISHED)
}

pub(super) fn freestyle_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.member("view_layer").or_else(||e.view_layer().ok()).is_some_and(|layer| e.value(layer).is_ok_and(|l| l.int("freestyle_config.mode")==1))
}

pub(super) fn freestyle(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok(MODAL); }
    let Some(module) = t.freestyle_module.or_else(||t.member("freestyle_module")) else { return Ok(CANCELLED); };
    let value = string(k,"filepath","")?;
    let path = checked_path(run,"read",value,false)?;
    let text = run.jail.read(&path.to_string_lossy()).map_err(|e| io(e.message))?;
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("Freestyle Style Module");
    let text = run.engine.create_text(name,&text)?;
    if !flag(k,"make_internal",true)? { run.engine.set_text_filepath(text,&path.to_string_lossy())?; }
    run.engine.project_set_freestyle_script(module,text)?;
    Ok(FINISHED)
}