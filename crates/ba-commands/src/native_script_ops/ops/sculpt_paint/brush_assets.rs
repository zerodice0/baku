use super::*;
use super::super::data_blocks::operator_string;
use ba_blend::Blend;
use ba_core::brush_essentials::{ESSENTIALS,Essentials};
use ba_core::dom::screen_session::{OperatorFormField, ScreenEditorOptions, ScreenEditorRequest, ScreenEditorRequestKind};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

fn builtin(path: &str) -> Option<&'static Essentials> { ESSENTIALS.iter().find(|b| b.path == path) }

pub(in crate::native_script_ops) struct ImageBrushAsset {
    pub name:&'static str,
    pub category:&'static str,
    pub path:String,
    pub preview:Option<([usize;2],String)>,
}

pub(in crate::native_script_ops) fn image_brush_assets() -> Rna<&'static [ImageBrushAsset]> {
    use base64::{Engine as _,engine::general_purpose::STANDARD};
    static SHELF: LazyLock<Option<Vec<ImageBrushAsset>>> = LazyLock::new(|| {
        let brushes=ESSENTIALS.iter().find(|b| b.slot=="imapaint")?;
        let file=brushes.file.as_ref()?;
        let mut assets=Vec::new();
        for brush in file.ids("BR").filter(|b| b.ptr("id.lib")==0&&b.int("ob_mode")&brushes.mode!=0) {
            let Some(metadata)=brush.follow("id.asset_data") else{continue;};
            let icon=brush.follow("preview").and_then(|p|{
                let size=|field,scale|usize::try_from(p.field(field)?.at(scale)?.int("")).ok();
                [1,0].into_iter().find_map(|scale|{
                    let (w,h)=(size("w",scale)?,size("h",scale)?);
                    let rect=p.field("rect")?.at(scale)?.ptr("");
                    let length=w.checked_mul(h)?.checked_mul(4)?;
                    let pixels=p.local_payload(rect)?.get(..length)?;
                    if w==0||h==0{return None;}
                    // PreviewImage stores its rows bottom first. Sample the shelf-size image.
                    let (width,height)=(w.min(54),h.min(54));
                    let mut rgba=Vec::with_capacity(width*height*4);
                    for y in 0..height {
                        for x in 0..width {
                            let from=((h-1-y*h/height)*w+x*w/width)*4;
                            rgba.extend_from_slice(&pixels[from..from+4]);
                        }
                    }
                    Some(([width,height],STANDARD.encode(rgba)))
                })
            });
            let name=brush.id_name();
            let catalog=metadata.string("catalog_simple_name").rsplit('-').next().unwrap_or_default();
            assets.push(ImageBrushAsset{name,category:catalog,path:format!("{}/Brush/{name}",brushes.path),preview:icon});
        }
        assets.sort_by_cached_key(|asset|asset.name.to_ascii_lowercase());
        Some(assets)
    });
    SHELF.as_deref().ok_or_else(||ShimError::invalid("cannot read bundled image brushes"))
}
fn category(e: &NativeEngine,t: &Targets) -> &'static Essentials {
    let slot = brush::paint_slot(e,t);
    ESSENTIALS.iter().find(|b|b.slot == slot).expect("paint slot has Essentials brushes")
}
fn identity(e: &NativeEngine, h: Handle) -> Option<(String,String)> {
    let brush = e.value(h).ok()?;
    let weak=brush.follow("id.library_weak_reference");
    let raw=brush.follow("id.lib").or(weak)?;
    let raw=if brush.ptr("id.lib")!=0 {raw.string("filepath")}else{raw.string("library_filepath")};
    let path = if let Some(rel) = raw.strip_prefix("//") {
        Path::new(&e.file_path()).parent()?.join(rel).to_str()?.to_owned()
    } else { raw.to_owned() };
    let name=weak.and_then(|r|r.string("library_id_name").strip_prefix("BR")).unwrap_or(brush.id_name());
    Some((path,name.to_owned()))
}
fn existing(e: &NativeEngine, path: &str, name: &str) -> Option<Handle> {
    e.items(Kind::Brush).into_iter().find(|&b| {
        identity(e,b).is_some_and(|(p,n)|p==path && n==name)
    })
}
fn import(e: &mut NativeEngine, file: &Blend<'_>, path: &str, name: &str) -> Rna<Option<Handle>> {
    let Some(v) = file.ids("BR").find(|v|v.id_name() == name && v.ptr("id.lib") == 0 && v.ptr("id.asset_data") != 0) else {return Ok(None);};
    e.append_builtin_brush(file, path, v.old()).map(Some)
}
fn load_builtin(e: &mut NativeEngine, b: &'static Essentials, name: &str, reuse: bool) -> Rna<Option<Handle>> {
    if reuse && let Some(h) = existing(e,b.path,name) {return Ok(Some(h));}
    let file = b.file.as_ref()
        .ok_or_else(|| ShimError::invalid("cannot open bundled Essentials brushes"))?;
    import(e,file,b.path,name)
}

fn saved_essentials(reference: ba_blend::Value<'_>) -> Option<(&'static Essentials, &str)> {
    let path = reference.string("relative_asset_identifier");
    let (file, name) = path.rsplit_once("/Brush/").or_else(|| path.rsplit_once("\\Brush\\"))?;
    let file = file.strip_prefix("brushes/").or_else(|| file.strip_prefix("brushes\\"))?;
    (reference.int("asset_library_type") == 3).then_some(())?;
    Some((ESSENTIALS.iter().find(|b| b.path.strip_prefix("brushes/") == Some(file))?, name))
}

/// The second value says the file predates per-brush unified sizes, which loading turns on.
pub(super) fn default_essentials_settings(e: &NativeEngine, t: &Targets) -> Option<(ba_blend::Value<'static>, bool)> {
    let b = category(e, t);
    let (asset, name) = match e.paint_asset_reference(t.scene(e).ok()?, b.slot).ok()? {
        Some(reference) => saved_essentials(reference)?,
        None => (b, b.default),
    };
    let file = asset.file.as_ref()?;
    let legacy = (file.header().version, file.ids("GLOB").next().map_or(0, |g| g.int("subversion"))) < (503, 16);
    let brush = file.ids("BR").find(|v| v.id_name() == name && v.ptr("id.lib") == 0 && v.ptr("id.asset_data") != 0)?;
    Some((brush, legacy))
}

pub(super) fn essentials(e: &mut NativeEngine, t: &Targets, name: &str) -> Rna<Option<Handle>> {
    let b = category(e,t);
    load_builtin(e,b,if name.is_empty() { b.default } else { name },true)
}

pub(in crate::native_script_ops::ops) fn ensure_active(e: &mut NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    if let Some(brush) = brush::brush(e, t)? {
        return Ok(Some(brush));
    }
    let b = category(e, t);
    let scene = t.scene(e)?;
    let brush = match e.paint_asset_reference(scene, b.slot)? {
        Some(reference) if reference.int("asset_library_type") == 1 => {
            let path = reference.string("relative_asset_identifier");
            path.strip_prefix("Brush/").or_else(|| path.strip_prefix("Brush\\"))
                .and_then(|name| e.find(Kind::Brush, name).ok())
        }
        Some(reference) => {
            let Some((asset, name)) = saved_essentials(reference) else { return Ok(None); };
            let name = name.to_owned();
            load_builtin(e, asset, &name, true)?
        }
        None => load_builtin(e, b, b.default, true)?,
    };
    if let Some(brush) = brush {
        e.paint_bind_resolved_brush(scene, b.slot, brush)?;
    }
    Ok(brush)
}
fn text_path(p: &Path) -> Rna<&str> { p.to_str().ok_or_else(|| ShimError::value("invalid brush asset path")) }
fn read(run: &Run<'_>, path: &Path) -> Rna<Vec<u8>> {
    run.jail.read_bytes("brush_asset_read",text_path(path)?,0,None,run.max_heap_bytes,run.max_heap_bytes).map_err(ShimError::invalid)
}
fn write(run: &mut Run<'_>, path: &Path, bytes: &[u8]) -> Rna<()> {
    let files = run.commands.files();
    let mut tracked = None;
    let result = run.jail.write("brush_asset_write",text_path(path)?,bytes,&mut |target| {
        tracked = files.before_write(target)?;
        Ok(())
    });
    if let Some(key) = &tracked {files.after_write(key);}
    let path = result.map_err(ShimError::invalid)?.to_string_lossy().into_owned();
    if !run.files.contains(&path) {run.files.push(path);}
    Ok(())
}
fn load_external(run: &mut Run<'_>, path: &Path, name: &str, reuse: bool) -> Rna<Option<Handle>> {
    let path=run.jail.resolve("brush_asset_read",text_path(path)?,false).map_err(ShimError::invalid)?;
    if !path.is_file(){return Ok(None);}
    if reuse && let Some(h)=existing(run.engine,text_path(&path)?,name){return Ok(Some(h));}
    let bytes = read(run,&path)?;
    let file = Blend::parse_with_limit(&bytes,run.max_heap_bytes as usize).map_err(ShimError::invalid)?;
    link_external(run,&file,&path,name)
}
fn link_external(run:&mut Run<'_>,file:&Blend<'_>,path:&Path,name:&str)->Rna<Option<Handle>> {
    let Some(root)=file.ids("BR").find(|v|v.id_name()==name && v.ptr("id.lib")==0 && v.ptr("id.asset_data")!=0)
        else{return Ok(None);};
    let jail=&run.jail;
    let limit=run.max_heap_bytes;
    run.engine.link_editable_brush(file,text_path(path)?,root.old(),
        |name|jail.read_bytes("brush_asset_dependency",name,0,None,limit,limit).map_err(ShimError::invalid)).map(Some)
}
fn target_library(e: &NativeEngine, path: &Path) -> Rna<Option<(String,PathBuf)>> {
    Ok(e.user_asset_libraries()?.into_iter().map(|(n,p)|(n,PathBuf::from(p)))
        .filter(|(_,root)|path.starts_with(root)).max_by_key(|(_,r)|r.components().count()))
}
fn reference(e: &NativeEngine, h: Handle) -> Rna<(i64,String,String)> {
    if let Some((path,name)) = identity(e,h) {
        if builtin(&path).is_some() { return Ok((3,String::new(),format!("{path}/Brush/{name}"))); }
        if let Some((library,root)) = target_library(e,Path::new(&path))? {
            let rel = Path::new(&path).strip_prefix(root).unwrap();
            return Ok((100,library,format!("{}/Brush/{name}",text_path(rel)?.replace('\\',"/"))));
        }
    }
    Ok((1,String::new(),format!("Brush/{}",e.value(h)?.id_name())))
}
fn workspace_tool(brush:ba_blend::Value<'_>,slot:&str)->(i64,&'static str) {
    let (mode,tool)=match slot{
        "curves_sculpt"=>(22,match brush.int("curves_sculpt_brush_type"){
            1=>"builtin_brush.delete",3=>"builtin_brush.add",5=>"builtin_brush.selection_paint",
            9=>"builtin_brush.density",_=>"builtin.brush",
        }),
        "sculpt"=>(11,match brush.int("sculpt_tool"){
            15=>"builtin_brush.simplify",19=>"builtin_brush.mask",27=>"builtin_brush.draw_face_sets",
            28=>"builtin_brush.paint",31=>"builtin_brush.displacement_eraser",32=>"builtin_brush.displacement_smear",
            _=>"builtin.brush",
        }),
        "imapaint"=>(14,match brush.int("image_brush_type"){
            1=>"builtin_brush.soften",2=>"builtin_brush.smear",3=>"builtin_brush.clone",
            4=>"builtin_brush.fill",5=>"builtin_brush.mask",_=>"builtin.brush",
        }),
        "gp_paint"=>(23,match brush.int("gpencil_brush_type"){
            1=>"builtin_brush.Fill",2=>"builtin_brush.Erase",_=>"builtin.brush",
        }),
        "gp_sculptpaint"=>(24,match brush.int("gpencil_sculpt_brush_type"){
            8=>"builtin_brush.clone",_=>"builtin.brush",
        }),
        slot=>{
            let (mode,kind)=match slot{
                "vpaint"=>(13,brush.int("vertex_brush_type")),
                "wpaint"=>(12,brush.int("weight_brush_type")),
                "gp_weightpaint"=>(25,brush.int("gpencil_weight_brush_type")),
                _=>(26,match brush.int("gpencil_vertex_brush_type"){4=>3,5=>4,i@1..=2=>i,_=>0}),
            };
            (mode,match kind{
                1=>"builtin_brush.blur",2=>"builtin_brush.average",3=>"builtin_brush.smear",
                4=>"builtin_brush.replace",_=>"builtin.brush",
            })
        }
    };
    (mode,tool)
}

fn bind(e: &mut NativeEngine,t: &Targets,h: Handle) -> Rna<bool> {
    let b = category(e,t);
    let active = t.active(e).and_then(|o|e.value(o).ok()).map_or(0,|o|o.int("mode"));
    let texture_editor = b.mode == 16 && super::super::uv_image::space(e,t)
        .and_then(|s|e.value(s).ok()).is_some_and(|v|v.int("mode") == 1);
    if (active != b.mode && !texture_editor) || e.value(h)?.int("ob_mode") & b.mode == 0 {return Ok(false);}
    let (kind,library,id) = reference(e,h)?;
    let (mode,tool)=workspace_tool(e.value(h)?,b.slot);
    if let Some(workspace)=t.member("workspace").or_else(||e.screen_workspace(t.member("window"))){
        let (space,mode)=if texture_editor {(6,1)} else {(1,mode)};
        e.paint_set_workspace_tool(workspace,space,mode,tool)?;
    }
    let brush_type=tool.strip_prefix("builtin_brush.").map(str::to_ascii_uppercase);
    e.paint_set_asset_brush(t.scene(e)?,b.slot,Some(h),Some((kind,&library,&id)),brush_type.as_deref())?;
    Ok(true)
}
fn default_brush(e: &mut NativeEngine,t: &Targets) -> Rna<()> {
    if let Some(brush) = essentials(e,t,"")? { bind(e,t,brush)?; }
    else { e.paint_set_asset_brush(t.scene(e)?,category(e,t).slot,None,None,None)?; }
    Ok(())
}
fn active(e: &NativeEngine,t: &Targets) -> Option<Handle> {
    brush::brush(e,t).ok().flatten().filter(|&h|e.value(h).is_ok_and(|v|v.ty() == "Brush"))
}
fn asset(e: &NativeEngine,t: &Targets) -> Option<Handle> {
    active(e,t).filter(|&h|e.value(h).is_ok_and(|v|v.ptr("id.asset_data") != 0))
}
fn writable_source(e: &NativeEngine,h: Handle) -> Option<(PathBuf,String,PathBuf)> {
    let (path,name) = identity(e,h)?;
    let path = PathBuf::from(path);
    if !path.file_name()?.to_str()?.ends_with(".asset.blend") {return None;}
    let (_,root) = target_library(e,&path).ok()??;
    Some((path,name,root))
}
fn external_existing(run: &Run<'_>, path: &Path, name: &str) -> Rna<bool> {
    let bytes = read(run,path)?;
    let file = Blend::parse_with_limit(&bytes,run.max_heap_bytes as usize).map_err(ShimError::invalid)?;
    if !file.ids("GLOB").next().is_some_and(|g|g.int("fileflags") & (1 << 29) != 0) {
        return Ok(false);
    }
    let mut assets=file.blocks().iter().filter_map(|b| {
        if b.code[2]!=0 || b.code[3]!=0 {return None;}
        file.get(b.old).filter(|v|v.ptr("id.lib")==0 && v.ptr("id.asset_data")!=0)
            .map(|v|(b.code,v))
    });
    Ok(assets.next().is_some_and(|(code,v)|code==[b'B',b'R',0,0] && v.id_name()==name)
        && assets.next().is_none())
}

pub(super) fn any(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
pub(super) fn save_as_poll(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    if active(e,t).is_none() {
        // Blender binds the Essentials default on entering a paint mode; here it is bound on use.
        let mode=category(e,t).mode;
        return t.active(e).and_then(|o|e.value(o).ok()).is_some_and(|o|o.int("mode")==mode);
    }
    t.scene(e).and_then(|s|e.paint_has_asset_reference(s,category(e,t).slot)).unwrap_or(false)
}
pub(super) fn edit_poll(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    asset(e,t).is_some_and(|h| identity(e,h).is_none() || writable_source(e,h).is_some())
}
pub(super) fn delete_poll(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    active(e,t).is_some_and(|h| identity(e,h).is_none() || writable_source(e,h).is_some())
}
pub(super) fn save_poll(e: &NativeEngine,t: &Targets,_: &str) -> bool { asset(e,t).is_some_and(|h|writable_source(e,h).is_some()) }
pub(super) fn revert_poll(e: &NativeEngine,t: &Targets,_: &str) -> bool { asset(e,t).is_some_and(|h|identity(e,h).is_some()) }

pub(super) fn activate(run: &mut Run<'_>,k: &Keywords,t: &Targets,reports: &mut Vec<String>) -> Status {
    let kind = choice(k,"asset_library_type","LOCAL", &["LOCAL","ALL","CUSTOM","ESSENTIALS","ONLINE_ESSENTIALS"])?;
    let library = operator_string(k,"asset_library_identifier","")?;
    let relative = operator_string(k,"relative_asset_identifier","")?;
    run.engine.seed_user_asset_libraries(&run.config.filepaths.asset_libraries)?;
    let toggle = operator_bool(k,"use_toggle",false)?;
    let found = if relative.is_empty() {
        if let Some(h)=t.member("asset"){
            let v=run.engine.value(h)?;
            if v.ty()!="Brush"{return Err(ShimError::value(format!("Asset '{}' is not a brush",v.id_name())));}
            (v.ptr("id.asset_data")!=0).then_some(h)
        }else if let Some(asset)=t.member_value("asset"){
            let name=asset.get("name").and_then(Value::as_str).unwrap_or("");
            if asset.get("id_type").and_then(Value::as_str).is_some_and(|ty|!ty.eq_ignore_ascii_case("BRUSH")){
                return Err(ShimError::value(format!("Asset '{name}' is not a brush")));
            }
            if asset.get("is_online").and_then(Value::as_bool)==Some(true){
                return Err(ShimError::value(format!("Brush '{name}' needs downloading before it can be used (check context menu)")));
            }
            if let Some(path)=asset.get("full_library_path").and_then(Value::as_str){
                load_external(run,Path::new(path),name,true)?
            }else{run.engine.find(Kind::Brush,name).ok()}
        }else{None}
    } else if kind == "LOCAL" {
        let name = relative.strip_prefix("Brush/").unwrap_or(relative);
        run.engine.find(Kind::Brush,name).ok().filter(|&h|run.engine.value(h).is_ok_and(|v|v.ptr("id.asset_data") != 0))
    } else if let Some((file,name)) = relative.rsplit_once("/Brush/") {
        if let Some(b) = builtin(file).filter(|_| matches!(kind,"ALL"|"ESSENTIALS")) {
            load_builtin(run.engine,b,name,true)?
        } else if let Some(root) = run.engine.user_asset_library_path(library)? {
            let path = root.join(file);
            if Path::new(file).is_absolute() || Path::new(file).components().any(|c| c == std::path::Component::ParentDir) {
                return Ok("CANCELLED");
            }
            load_external(run,&path,name,true)?
        } else {None}
    } else {None};
    let Some(mut brush) = found else {return Err(ShimError::value(format!("No asset found at path {relative:?}")));};
    let scene = t.scene(run.engine)?;
    let slot = category(run.engine,t).slot;
    let current = active(run.engine,t);
    if toggle && current == Some(brush) && let Some(previous) = run.engine.paint_previous_brush(scene,slot) {
        brush = previous;
    }
    if bind(run.engine,t,brush)? {
        if !toggle {run.engine.paint_set_previous_brush(scene,slot,None);}
        else if found != current {run.engine.paint_set_previous_brush(scene,slot,current);}
    } else {reports.push("Unable to activate brush, wrong object mode".into());}
    Ok("FINISHED")
}

fn catalog(run: &mut Run<'_>, brush: Handle, root: Option<&Path>, catalog: &str) -> Rna<Option<(PathBuf,Vec<u8>)>> {
    if catalog.is_empty() {return Ok(None);}
    let Some(root) = root else {
        run.engine.asset_ensure_catalog_path("",brush,catalog)?;
        return Ok(None);
    };
    let file = run.jail.output("brush_asset_catalog",text_path(&root.join("blender_assets.cats.txt"))?)
        .map_err(ShimError::invalid)?;
    let key = text_path(root)?;
    let disk = if file.exists() {String::from_utf8(read(run,&file)?).map_err(ShimError::invalid)?} else {String::new()};
    run.engine.asset_catalog_load(key,&disk)?;
    run.engine.asset_ensure_catalog_path(key,brush,catalog)?;
    Ok(Some((file,run.engine.asset_catalog_save_bytes(key,&disk)?)))
}
fn encode(run: &Run<'_>, brush: Handle, path: &Path, name: &str) -> Rna<Vec<u8>> {
    run.engine.brush_asset_encode(brush,text_path(path)?,name,|p|read(run,Path::new(p)))
}
fn catalog_path(run:&Run<'_>,h:Handle)->Rna<String> {
    let root=identity(run.engine,h).and_then(|(path,_)|target_library(run.engine,Path::new(&path)).ok().flatten());
    let disk=root.and_then(|(_,root)|{
        let p=root.join("blender_assets.cats.txt");
        read(run,&p).ok().and_then(|bytes|String::from_utf8(bytes).ok())
    });
    Ok(run.engine.brush_catalog_from_metadata(h,disk.as_deref())?.unwrap_or_default())
}

fn field(key:&'static str,label:&'static str,multiline:bool)->OperatorFormField {
    OperatorFormField{key,label,choices:Vec::new(),multiline}
}

fn form(e:&mut NativeEngine,t:&Targets,name:&str,options:ScreenEditorOptions)->Status {
    e.request_screen_editor(ScreenEditorRequest{
        kind:ScreenEditorRequestKind::Editor,name:name.to_owned(),position:None,area:t.area,options,
    });
    Ok("INTERFACE")
}

fn confirm_target(e:&NativeEngine,t:&Targets,h:Handle)->Rna<()> {
    if let Some(uid)=t.member_value("brush_asset_uid").and_then(Value::as_u64)
        && uid!=e.id_session_uid(h)?
    {
        return Err(ShimError::invalid("The active brush changed while the dialog was open"));
    }
    Ok(())
}

fn save_current(run: &mut Run<'_>,h: Handle,path: &Path,name: &str) -> Rna<()> {
    run.engine.paint_set_brush_unsaved(h,false)?;
    let bytes = encode(run,h,path,name)?;
    write(run,path,&bytes)
}

pub(super) fn save_as(run: &mut Run<'_>,k: &Keywords,t: &Targets,reports: &mut Vec<String>) -> Status {
    run.engine.seed_user_asset_libraries(&run.config.filepaths.asset_libraries)?;
    // Blender resolves the target library before it touches the brush: the enum
    // names no library until one is chosen.
    if !t.invoked() {
        let lib = operator_string(k,"asset_library_reference","")?;
        if lib != "LOCAL" && run.engine.user_asset_library_path(lib)?.is_none() {return Ok("CANCELLED");}
    }
    if active(run.engine,t).is_none() {default_brush(run.engine,t)?;}
    let Some(original) = active(run.engine,t) else {return Ok("CANCELLED");};
    confirm_target(run.engine,t,original)?;
    if t.invoked() {
        let mut args=k.clone();
        let choices:Vec<_>=run.engine.user_asset_libraries()?.into_iter().map(|(name,_)|(name.clone(),name))
            .chain(std::iter::once(("Current File".into(),"LOCAL".into()))).collect();
        let current=identity(run.engine,original).and_then(|(p,_)|target_library(run.engine,Path::new(&p)).ok().flatten()).map(|(n,_)|n);
        let name=run.engine.value(original)?.id_name();
        args.insert("name".into(),json!(name));
        if !args.contains_key("asset_library_reference") {
            args.insert("asset_library_reference".into(),json!(current.as_ref().unwrap_or(&choices[0].1)));
        }
        if !args.contains_key("catalog_path") {args.insert("catalog_path".into(),json!(catalog_path(run,original)?));}
        let fields=vec![field("name","Name",false),
            OperatorFormField{key:"asset_library_reference",label:"Asset Library",choices,multiline:false},
            field("catalog_path","Catalog",false)];
        return form(run.engine,t,"brush.asset_save_as",ScreenEditorOptions::OperatorForm{
            title:"Save Brush Asset",submit:"Save",fields,properties:args,region:t.region,target:Some(original)});
    }
    let lib = operator_string(k,"asset_library_reference","")?;
    let root = if lib == "LOCAL" {None} else {
        let Some(root) = run.engine.user_asset_library_path(lib)? else {return Ok("CANCELLED");};
        Some(root)
    };
    let name = operator_string(k,"name","")?;
    let name = if name.is_empty() {run.engine.value(original)?.id_name().to_owned()} else {name.to_owned()};
    let cat = operator_string(k,"catalog_path","")?;
    if run.engine.value(original)?.ptr("id.asset_data")==0{run.engine.asset_mark(original)?;}
    let copy = run.engine.copy_id(original)?;
    run.engine.apidata_rename(copy,&name,"NEVER")?;
    run.engine.paint_set_brush_unsaved(copy,false)?;
    let definition = catalog(run,copy,root.as_deref(),cat)?;
    let brush = if let Some(root) = root {
        let dir = run.jail.output("brush_asset_directory",text_path(&root.join("Saved/Brushes"))?)
            .map_err(ShimError::invalid)?;
        let stem: String = name.chars().map(|c|if c.is_control() || "\\/:*?\"<>|".contains(c) {'_'} else {c}).collect();
        let path = std::iter::once(dir.join(format!("{stem}.asset.blend")))
            .chain((1..).map(|i|dir.join(format!("{stem}_{i}.asset.blend"))))
            .find(|p|!p.exists()).ok_or_else(||ShimError::invalid("cannot assign asset path"))?;
        let path = run.jail.output("brush_asset_save_as",text_path(&path)?).map_err(ShimError::invalid)?;
        let bytes = encode(run,copy,&path,&name)?;
        let file = Blend::parse(&bytes).map_err(ShimError::invalid)?;
        let actual_name = file.ids("BR").next().ok_or_else(||ShimError::missing("saved brush asset"))?.id_name();
        write(run,&path,&bytes)?;
        if let Some((file,bytes)) = definition {write(run,&file,&bytes)?;}
        run.engine.remove(copy)?;
        link_external(run,&file,&path,actual_name)?.ok_or_else(||ShimError::missing("saved brush asset"))?
    } else {
        run.engine.paint_clear_brush_source(copy)?;
        copy
    };
    if !bind(run.engine,t,brush)? {reports.push("Unable to activate just-saved brush asset".into());}
    Ok("FINISHED")
}

pub(super) fn save(run: &mut Run<'_>,_: &Keywords,t: &Targets,_: &mut Vec<String>) -> Status {
    let Some(h) = active(run.engine,t) else {return Ok("CANCELLED");};
    let Some((path,name,_)) = writable_source(run.engine,h) else {return Ok("CANCELLED");};
    if !external_existing(run,&path,&name)? {return Ok("CANCELLED");}
    save_current(run,h,&path,&name)?;
    Ok("FINISHED")
}

pub(super) fn edit(run: &mut Run<'_>,k: &Keywords,t: &Targets,_: &mut Vec<String>) -> Status {
    let Some(h) = asset(run.engine,t) else {return Ok("CANCELLED");};
    confirm_target(run.engine,t,h)?;
    let external = writable_source(run.engine,h);
    if let Some((p,n,_)) = &external && !external_existing(run,p,n)? {return Ok("CANCELLED");}
    let meta = run.engine.ptr(h,"asset_data")?.ok_or_else(||ShimError::missing("brush asset metadata"))?;
    if t.invoked() {
        let mut args=k.clone();
        for key in ["author","description"] {
            if !args.contains_key(key) {args.insert(key.into(),run.engine.get_json(meta,key)?);}
        }
        if !args.contains_key("catalog_path") {args.insert("catalog_path".into(),json!(catalog_path(run,h)?));}
        let fields=vec![field("catalog_path","Catalog",false),field("author","Author",false),
            field("description","Description",true)];
        return form(run.engine,t,"brush.asset_edit_metadata",ScreenEditorOptions::OperatorForm{
            title:"Edit Brush Metadata",submit:"Apply",fields,properties:args,region:t.region,target:Some(h)});
    }
    for field in ["author","description"] {run.engine.set_json(meta,field,json!(operator_string(k,field,"")?))?;}
    let definition = catalog(run,h,external.as_ref().map(|(_,_,r)|r.as_path()),operator_string(k,"catalog_path","")?)?;
    if let Some((p,n,_)) = external {save_current(run,h,&p,&n)?;}
    if let Some((p,bytes)) = definition {write(run,&p,&bytes)?;}
    Ok("FINISHED")
}

pub(super) fn preview(run: &mut Run<'_>,k: &Keywords,t: &Targets,_: &mut Vec<String>) -> Status {
    let Some(h) = asset(run.engine,t) else {return Ok("CANCELLED");};
    confirm_target(run.engine,t,h)?;
    let path = operator_string(k,"filepath","")?;
    if path.is_empty() {
        if !t.invoked() {return Ok("CANCELLED");}
        form(run.engine,t,"brush.asset_load_preview",ScreenEditorOptions::OperatorFile {
            title:"Load Brush Preview Image",properties:k.clone(),region:t.region,target:h
        })?;
        return Ok("RUNNING_MODAL");
    }
    let external = writable_source(run.engine,h);
    if let Some((p,n,_)) = &external && !external_existing(run,p,n)? {return Ok("CANCELLED");}
    let bytes = read(run,Path::new(path))?;
    run.engine.editor_preview_load(h,&bytes)?;
    if let Some((p,n,_)) = external {save_current(run,h,&p,&n)?;}
    Ok("FINISHED")
}

pub(super) fn delete(run: &mut Run<'_>,k: &Keywords,t: &Targets,_: &mut Vec<String>) -> Status {
    let Some(h) = active(run.engine,t) else {return Ok("CANCELLED");};
    confirm_target(run.engine,t,h)?;
    if t.invoked() {
        let title=if run.engine.value(h)?.ptr("id.lib")!=0 {"Permanently delete the brush asset file?"}
            else{"Permanently delete the brush?"};
        return form(run.engine,t,"brush.asset_delete",ScreenEditorOptions::OperatorForm {
            title,submit:"Delete",fields:Vec::new(),properties:k.clone(),region:t.region,target:Some(h),
        });
    }
    if let Some((path,name,_)) = writable_source(run.engine,h) {
        if !external_existing(run,&path,&name)? {return Ok("CANCELLED");}
        let path = run.jail.output("brush_asset_delete",text_path(&path)?).map_err(ShimError::invalid)?;
        let files = run.commands.files();
        let tracked = files.before_write(&path).map_err(ShimError::invalid)?;
        let result = std::fs::remove_file(path);
        if let Some(key) = &tracked {files.after_write(key);}
        result.map_err(ShimError::invalid)?;
    }
    run.engine.remove_paint_brush(h)?;
    default_brush(run.engine,t)?;
    Ok("FINISHED")
}

pub(super) fn revert(run: &mut Run<'_>,_: &Keywords,t: &Targets,reports: &mut Vec<String>) -> Status {
    let Some(h) = asset(run.engine,t) else {return Ok("CANCELLED");};
    let Some((path,name)) = identity(run.engine,h) else {return Ok("CANCELLED");};
    run.engine.remove_paint_brush(h)?;
    let result = if let Some(b) = builtin(&path) {
        load_builtin(run.engine,b,&name,false)
    } else {load_external(run,Path::new(&path),&name,false)};
    match result {
        Ok(Some(new)) => {if !bind(run.engine,t,new)? {default_brush(run.engine,t)?;}},
        Ok(None) => default_brush(run.engine,t)?,
        Err(e) => {reports.push(e.message); default_brush(run.engine,t)?;}
    }
    Ok("FINISHED")
}
