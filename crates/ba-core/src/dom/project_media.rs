use super::{Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value;

pub struct ExternalPath {
    pub block: Handle,
    pub path: String,
    pub owner_name: String,
    pub library: Option<String>,
    field: ExternalPathField,
    tile_template: Option<String>,
}

enum ExternalPathField {
    Fixed(&'static str),
    Allocated(&'static str),
    StripElement { data: Key, array: Key, index: usize },
    NodeBake(i64),
}

fn path_record(
    engine: &NativeEngine, paths: &mut Vec<ExternalPath>, owner: Value<'_>,
    key: Key, field: ExternalPathField, path: &str,
) {
    if path.is_empty() || path=="<builtin>" { return; }
    if let Ok(block)=engine.handle(key) {
        let library=owner.follow("id.lib").map(|lib|lib.string("filepath").to_owned());
        paths.push(ExternalPath{block,path:path.into(),owner_name:owner.string("id.name").into(),library,field,tile_template:None});
    }
}

pub struct PackedNodeBake {
    pub target: super::SimzoneTarget,
    pub local: String,
}

pub struct PackedEntry<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
}

fn packed<'a>(v: Value<'a>, path: &'a str) -> Option<PackedEntry<'a>> {
    let p = v.follow("packedfile")?;
    let size = usize::try_from(p.int("size")).ok()?;
    let bytes = if size == 0 { &[] } else { p.data("data")?.get(..size)? };
    Some(PackedEntry { path, bytes })
}

impl NativeEngine {
    pub fn project_external_paths(&self, skip_packed: bool) -> Vec<ExternalPath> {
        use ExternalPathField::{Allocated,Fixed,NodeBake,StripElement};
        let mut paths = Vec::new();
        let file = self.document();
        for code in ["LI","IM","VO","VF","SO","CF","TX","MC","CA","ME","OB","SC","NT","MA","WO","LA","TE","LS"] {
            for owner in file.ids(code) {
                if skip_packed && (owner.ptr("packedfile")!=0 || owner.ptr("packedfiles.first")!=0) { continue; }
                let id=Key::id(owner.old());
                let data=|v: Value<'_>| Key::data(owner.old(),v.old());
                let mut fixed=|v: Value<'_>,key,field|path_record(self,&mut paths,owner,key,Fixed(field),v.string(field));
                match code {
                    "OB" => {
                        for md in owner.list("modifiers") {
                            match md.ty() {
                                "FluidsimModifierData" => if let Some(v)=md.follow("fss") { fixed(v,data(v),"surfdataPath"); },
                                "FluidModifierData" => if let Some(v)=md.follow("domain") { fixed(v,data(v),"cache_directory"); },
                                "ClothModifierData" => for v in md.list("ptcaches").filter(|v|v.int("flag")&64!=0) {
                                    fixed(v,data(v),"path");
                                },
                                "OceanModifierData" => fixed(md,data(md),"cachepath"),
                                "MeshCacheModifierData" => fixed(md,data(md),"filepath"),
                                _=>(),
                            }
                        }
                        if let Some(soft)=owner.follow("soft").and_then(|v|v.follow("shared")) {
                            for v in soft.list("ptcaches").filter(|v|v.int("flag")&64!=0) {fixed(v,data(v),"path");}
                        }
                        for particles in owner.list("particlesystem") {
                            if particles.follow("part").is_some_and(|p|p.int("type")==2) && particles.int("flag")&4==0 {continue;}
                            for v in particles.list("ptcaches").filter(|v|v.int("flag")&512!=0) {fixed(v,data(v),"path");}
                        }
                        for md in owner.list("modifiers").filter(|m|m.ty()=="NodesModifierData") {
                            let mut common=false;
                            for bake in md.array("bakes").take(md.int("bakes_num").max(0) as usize) {
                                if skip_packed && bake.ptr("packed")!=0 {continue;}
                                if bake.int("flag")&2!=0 {
                                    path_record(self,&mut paths,owner,data(md),NodeBake(bake.int("id")),bake.string("directory"));
                                } else {common=true;}
                            }
                            if common {path_record(self,&mut paths,owner,data(md),Allocated("bake_directory"),md.string("bake_directory"));}
                        }
                    }
                    "SC" => {
                        let mut stacks: Vec<_>=owner.follow("ed").into_iter().collect();
                        while let Some(container)=stacks.pop() {
                            for strip in container.list("seqbase") {
                                let ty=strip.int("type");
                                if ty==1 {stacks.push(strip);}
                                if !matches!(ty,0|3|4|5) {continue;}
                                let Some(storage)=strip.follow("data") else {continue;};
                                let directory=storage.string("dirpath");
                                let count=if ty==0 { storage.int("stripdata_num").max(0) as usize } else if matches!(ty,3|4) {1} else {0};
                                if count==0 || storage.ptr("stripdata")==0 {
                                    path_record(self,&mut paths,owner,data(storage),Fixed("dirpath"),directory);
                                }
                                for (index,elem) in storage.array("stripdata").take(count).enumerate() {
                                    let name=elem.string("filename");
                                    if name.is_empty() {continue;}
                                    let path=if directory.is_empty() {name.to_owned()} else {
                                        format!("{}{}{}",directory,if directory.ends_with(['/','\\']) {""} else {"/"},name)
                                    };
                                    path_record(self,&mut paths,owner,data(storage),StripElement{
                                        data:data(storage),array:Key::data(owner.old(),storage.ptr("stripdata")),index,
                                    },&path);
                                }
                            }
                        }
                    }
                    "ME" => if let Some(v)=owner.follow("corner_data.external") {fixed(v,data(v),"filepath");},
                    "CA" => fixed(owner,id,"custom_filepath"),
                    "TX" => path_record(self,&mut paths,owner,id,Allocated("filepath"),owner.string("filepath")),
                    "IM" => {
                        if !matches!(owner.int("source"),1|2|3|6) {continue;}
                        let filename=owner.string("filepath");
                        let tile=owner.list("tiles").next().map_or(1001,|v|v.int("tile_number"));
                        let resolved=if owner.int("source")==6 && filename.contains("<UDIM>") {
                            Some(filename.replace("<UDIM>",&tile.to_string()))
                        } else if owner.int("source")==6 && filename.contains("<UVTILE>") {
                            Some(filename.replace("<UVTILE>",&format!("u{}_v{}",(tile-1001).rem_euclid(10)+1,(tile-1001).div_euclid(10)+1)))
                        } else {None};
                        let before=paths.len();
                        path_record(self,&mut paths,owner,id,Fixed("filepath"),resolved.as_deref().unwrap_or(filename));
                        if paths.len()!=before && resolved.is_some() {
                            paths.last_mut().unwrap().tile_template=filename.rsplit(['/','\\']).next().map(str::to_owned);
                        }
                        for view in owner.list("views").filter(|v|v.string("filepath") != filename) {
                            path_record(self,&mut paths,owner,data(view),Fixed("filepath"),view.string("filepath"));
                        }
                    }
                    "NT"|"MA"|"WO"|"LA"|"TE"|"LS" => {
                        let tree=if code=="NT" {Some(owner)} else {owner.follow("nodetree")};
                        if let Some(tree)=tree {
                            for node in tree.list("nodes") {
                                if let Some(v)=node.follow("storage")
                                    && matches!(v.ty(),"NodeShaderScript"|"NodeShaderTexIES") && v.int("mode")==1 {
                                    fixed(v,data(v),"filepath");
                                }
                                if tree.int("type")==3 {
                                    for socket in node.list("inputs") {
                                        if let Some(v)=socket.follow("default_value")
                                            && v.ty()=="bNodeSocketValueString" && v.int("subtype")==1 {
                                            fixed(v,data(v),"value");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => fixed(owner,id,"filepath"),
                }
            }
        }
        paths
    }

    pub fn project_replace_paths(&mut self, mut paths: Vec<ExternalPath>) -> Result<()> {
        for path in &mut paths {
            self.writable(path.block)?;
            if let Some(tile)=path.tile_template.take() {
                let split=path.path.rfind(['/','\\']).map_or(0,|i|i+1);
                path.path.replace_range(split..,&tile);
            }
        }
        let mut bakes=Vec::new();
        self.edit(|edit| {
            for change in paths {
                let key=change.block.key;
                let path=change.path;
                match change.field {
                    ExternalPathField::Fixed(field)=>edit.string(key,field,&path)?,
                    ExternalPathField::Allocated(field)=>{
                        let old=edit.value(key)?.ptr(field);
                        let mut bytes=path.into_bytes();
                        bytes.push(0);
                        let addr=edit.raw(key.owner,&bytes)?;
                        edit.ptr(key,field,addr.old)?;
                        if old!=0 { edit.delete(Key::data(key.owner,old))?; }
                    }
                    ExternalPathField::StripElement{data,array,index}=>{
                        let split=path.rfind(['/','\\']).map_or(0,|i|i+1);
                        let (parent,name)=path.split_at(split);
                        let sdna=edit.file.dna().find("StripElem").ok_or_else(||ShimError::missing("StripElem"))?;
                        let field=edit.file.dna().field(sdna,"filename").ok_or_else(||ShimError::missing("StripElem.filename"))?;
                        let size=field.size;
                        let offset=edit.file.dna().structure(sdna).unwrap().size*index+field.offset;
                        if name.len()>=size {return Err(ShimError::range("strip filename is too long"));}
                        let buf=edit.bytes_mut(array)?.get_mut(offset..offset+size).ok_or_else(||ShimError::range("strip file element"))?;
                        buf.fill(0);
                        buf[..name.len()].copy_from_slice(name.as_bytes());
                        edit.string(data,"dirpath",parent)?;
                    }
                    ExternalPathField::NodeBake(id)=>bakes.push((change.block,id,path)),
                }
            }
            Ok(())
        })?;
        for (modifier,id,path) in bakes {
            self.simzone_modifier_option(modifier,&format!("bakes.{id}.directory"),&serde_json::json!(path))?;
        }
        Ok(())
    }

    pub fn project_packed_entries(&self, h: Handle) -> Result<Vec<PackedEntry<'_>>> {
        let v = self.value(h)?;
        let path = v.string("filepath");
        let mut entries = Vec::new();
        if v.ty() == "Image" {
            entries.extend(v.list("packedfiles").filter_map(|entry| packed(entry, entry.string("filepath"))));
        }
        if entries.is_empty() { entries.extend(packed(v,path)); }
        Ok(entries)
    }

    pub fn project_unpack_entries(&mut self, h: Handle, changes: &[(String,String)]) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        if v.ty() == "Image" {
            let views: Vec<_> = v.list("views").filter_map(|view| {
                changes.iter().find(|(from,_)| from == view.string("filepath"))
                    .map(|(_,to)| (view.old(),to))
            }).collect();
            let tiled = v.int("source") == 6;
            let path = changes.first().map(|(_,s)| {
                let mut path = s.clone();
                if tiled && !path.contains("<UDIM>") && let Some(i) = path.rfind('.') {
                    let prefix = &path[..i];
                    if let Some(j) = prefix.rfind('.') && prefix[j+1..].parse::<u16>().is_ok_and(|n| n >= 1001) {
                        path.replace_range(j+1..i,"<UDIM>");
                    }
                }
                path
            });
            self.edit(|edit| {
                for (view,path) in views { edit.string(Key::data(h.old(),view),"filepath",path)?; }
                Ok(())
            })?;
            self.remove_image_packed_bytes(h)?;
            if let Some(path) = path { self.set_image_filepath(h,&path)?; }
        } else {
            let Some(packed) = v.follow("packedfile") else { return Ok(()); };
            let old = packed.old();
            let data = packed.ptr("data");
            self.edit(|e| {
                if let Some((_,path)) = changes.first() { e.string(h.key,"filepath",path)?; }
                e.ptr(h.key,"packedfile",0)?;
                e.delete(Key::data(h.old(),old))?;
                if data != 0 { e.delete(Key::data(h.old(),data))?; }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn project_packed_node_bakes(&self) -> Vec<PackedNodeBake> {
        let file = self.document();
        let home = self.file_path();
        let cache = std::path::Path::new(&home).file_stem().unwrap_or_default().to_string_lossy();
        let escape = |name: &str| {
            use std::fmt::Write;
            let mut out = String::new();
            for b in name.bytes() {
                if b.is_ascii_alphabetic() { out.push(char::from(b)); } else { write!(out,"{}",b as i8).unwrap(); }
            }
            out
        };
        let mut result = Vec::new();
        for object in file.ids("OB").filter(|o|o.ptr("id.lib")==0) {
            for md in object.list("modifiers").filter(|m|m.ty()=="NodesModifierData") {
                let Ok(modifier) = self.handle(Key::data(object.old(),md.old())) else { continue; };
                for row in md.array("bakes").take(md.int("bakes_num").max(0) as usize).filter(|r|r.ptr("packed")!=0) {
                    let id = row.int("id") as i32;
                    let disk = std::path::Path::new(&home).parent().and_then(|base|crate::blend_bridge::simzone_disk_dir(md,row,base));
                    let local = format!("//blendcache_{cache}/{}_{}/{id}",escape(object.id_name()),escape(md.string("modifier.name")));
                    result.push(PackedNodeBake { target: super::SimzoneTarget { modifier,id,first:0,last:0,simulation:false,disk,packed:true },local });
                }
            }
        }
        result
    }

    pub fn project_node_bake_entries(&self, target: &super::SimzoneTarget) -> Result<Vec<(&'static str,PackedEntry<'_>)>> {
        let md = self.value(target.modifier)?;
        let row = md.array("bakes").take(md.int("bakes_num").max(0) as usize)
            .find(|r|r.int("id")==i64::from(target.id)).ok_or_else(||ShimError::missing("bake record"))?;
        let packed = row.follow("packed").ok_or_else(||ShimError::missing("packed node bake"))?;
        let mut files = Vec::new();
        for (dir,array,count) in [("meta","meta_files","meta_files_num"),("blobs","blob_files","blob_files_num")] {
            for row in packed.array(array).take(packed.int(count).max(0) as usize) {
                let p = row.follow("packed_file").ok_or_else(||ShimError::missing("packed bake file"))?;
                let size = usize::try_from(p.int("size")).map_err(|_|ShimError::range("invalid packed file size"))?;
                let bytes = if size==0 { &[] } else { p.data("data").and_then(|b|b.get(..size)).ok_or_else(||ShimError::invalid("truncated packed bake file"))? };
                files.push((dir,PackedEntry {path:row.string("name"),bytes}));
            }
        }
        Ok(files)
    }

    pub fn project_finish_node_unpack(&mut self, target: &super::SimzoneTarget, keep: bool, local: Option<&str>) -> Result<()> {
        self.transaction(|engine| {
            if !keep { engine.simzone_clear_packed(std::slice::from_ref(target))?; }
            let prefix = format!("bakes.{}.",target.id);
            if let Some(path) = local {
                engine.simzone_modifier_option(target.modifier,&format!("{prefix}directory"),&serde_json::json!(path))?;
                engine.simzone_modifier_option(target.modifier,&format!("{prefix}use_custom_path"),&serde_json::json!(true))?;
            }
            engine.simzone_modifier_option(target.modifier,&format!("{prefix}bake_target"),&serde_json::json!("DISK"))?;
            Ok(())
        })
    }

    pub fn project_set_freestyle_script(&mut self, module: Handle, text: Handle) -> Result<()> {
        if self.value(module)?.ty() != "FreestyleModuleConfig" || self.value(text)?.ty() != "Text" {
            return Err(ShimError::value("expected a Freestyle module and Text"));
        }
        self.writable(module)?;
        self.edit(|e| e.ptr(module.key,"script",text.old()))
    }
}
