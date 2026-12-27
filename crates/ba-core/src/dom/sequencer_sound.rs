use super::{Handle,Key,Kind,NativeEngine,Result,ShimError};
use ba_blend::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub type AudioBake = HashMap<u64, SceneAudioBake>;

pub struct SceneAudioBake {
    pub start: i32,
    pub frames: Vec<ba_anim::action::Values>,
    pub speakers: HashMap<u64, Vec<AudioPose>>,
    pub listener: Vec<AudioPose>,
}

#[derive(Clone, Copy)]
pub struct AudioPose {
    pub location: glam::Vec3,
    pub rotation: glam::Quat,
    pub pitch: f32,
    pub volume: f32,
}

impl Default for AudioPose {
    fn default() -> Self {
        Self { location: glam::Vec3::ZERO, rotation: glam::Quat::IDENTITY, pitch: 1., volume: 1. }
    }
}

impl SceneAudioBake {
    pub fn frame(&self, frame: i32) -> Option<&ba_anim::action::Values> {
        let i = self.index(frame)?;
        self.frames.get(i)
    }

    pub fn pose(&self, object: Option<u64>, frame: i32) -> Option<AudioPose> {
        let poses = if let Some(object) = object { self.speakers.get(&object)? } else { &self.listener };
        poses.get(self.index(frame)?).copied()
    }

    fn index(&self, frame: i32) -> Option<usize> {
        usize::try_from(i64::from(frame) - i64::from(self.start)).ok()
    }
}

pub fn packed_sound_bytes(sound:Value<'_>)->Option<&[u8]>{
    let p=sound.follow("packedfile")?;
    p.data("data")?.get(..usize::try_from(p.int("size")).ok()?)
}
impl NativeEngine {
    pub fn vse_store_audio_bake(&self, bake: AudioBake) {
        let mut cache = self.doc.cache.sequencer_audio_bake.lock().unwrap_or_else(|e| e.into_inner());
        *cache = Some((self.doc.plan_rev, Arc::new(bake)));
    }

    pub fn vse_audio_bake(&self) -> Option<Arc<AudioBake>> {
        let cache = self.doc.cache.sequencer_audio_bake.lock().unwrap_or_else(|e| e.into_inner());
        cache.as_ref().filter(|(revision, _)| *revision == self.doc.plan_rev).map(|(_, bake)| Arc::clone(bake))
    }

    pub fn vse_sound_options(&mut self,strip:Handle,mono:bool,cache:bool)->Result<()> {
        self.writable(strip)?;
        let sound=self.value(strip)?.follow("sound").ok_or_else(||ShimError::missing("strip sound"))?;
        let flags=sound.int("flags");
        let options=(i64::from(mono)<<5)|(i64::from(cache)<<4);
        let next=(flags&!((1<<5)|(1<<4)))|options;
        if flags==next{return Ok(());}
        let key=Key::id(sound.old());
        self.edit(|e|e.int(key,"flags",next))
    }
    pub fn vse_sound_open(&mut self,name:&str,path:&str,mono:bool,cache:bool,keep_user:bool)->Result<Handle>{
        use std::path::{Component, Path, PathBuf};
        let normalize = |raw: &str, blend: &str| {
            let relative;
            let path = if let Some(raw) = raw.strip_prefix("//") {
                relative = Path::new(blend).parent().unwrap_or(Path::new("")).join(raw);
                relative.as_path()
            } else {
                Path::new(raw)
            };
            let mut out = PathBuf::new();
            for part in path.components() {
                match part {
                    Component::CurDir => {}
                    Component::ParentDir if out.file_name().is_some_and(|name| name != "..") => { out.pop(); }
                    _ => out.push(part),
                }
            }
            out
        };
        let file = self.file_path();
        let path_abs = normalize(path, &file);
        let flags = (i64::from(mono)<<5)|(i64::from(cache)<<4);
        let existing = self.document().ids("SO").find_map(|s| {
            if s.int("stream_index") != 0 { return None; }
            let base = s.follow("id.lib").map_or(file.as_str(), |lib| lib.string("filepath"));
            (normalize(s.string("filepath"), base) == path_abs).then_some((Key::id(s.old()), s.int("flags")))
        });
        let key = if let Some((key, previous)) = existing {
            if previous | flags != previous {
                self.edit(|edit| edit.int(key, "flags", previous | flags))?;
            }
            key
        } else {
            let name=super::types::unique_name(self.document(),Kind::Sound,name)?;
            self.edit(|edit|{
                let h=edit.add_id(Kind::Sound,&name)?;
                edit.int(h,"id.us",1)?;
                edit.string(h,"filepath",path)?;
                edit.int(h,"flags",flags)?;
                Ok(h)
            })?
        };
        let handle = self.handle(key)?;
        // An operator without a property button takes a user even on reuse.
        if keep_user {
            *Arc::make_mut(&mut self.doc.apidata_cleared_users).entry(handle.old()).or_default() -= 1;
        }
        Ok(handle)
    }
    pub fn vse_sound_pack(&mut self,sound:Handle,bytes:&[u8])->Result<()> {
        self.writable(sound)?;
        if self.value(sound)?.ptr("packedfile")!=0 {return Ok(());}
        let size=i32::try_from(bytes.len()).map_err(|_|ShimError::range("sound is too large for a PackedFile"))?;
        self.edit(|edit|{
            let media=edit.raw(sound.owner(),bytes)?;
            let p=edit.add(sound.owner(),"PackedFile",1)?;
            edit.int(p,"size",i64::from(size))?;
            edit.ptr(p,"data",media.old)?;
            edit.ptr(sound.key,"packedfile",p.old)
        })
    }
    pub fn vse_sound_unpack(&mut self,sound:Handle,path:Option<&str>)->Result<()> {
        self.writable(sound)?;
        let s=self.value(sound)?;
        let Some(p)=s.follow("packedfile") else {return Ok(());};
        let data=p.ptr("data");let packed=p.old();
        self.edit(|edit|{
            if let Some(path)=path{edit.string(sound.key,"filepath",path)?;}
            edit.ptr(sound.key,"packedfile",0)?;
            edit.delete(Key::data(sound.owner(),packed))?;
            if data!=0{edit.delete(Key::data(sound.owner(),data))?;}
            Ok(())
        })
    }
    pub fn vse_sound_filepath(&mut self,sound:Handle,path:&str)->Result<()> {
        self.writable(sound)?;
        self.edit(|edit|edit.string(sound.key,"filepath",path))
    }
    pub fn vse_audio_animation_flags(&mut self,scene:Handle)->Result<()> {
        self.writable(scene)?;
        let mut changes=Vec::new();
        let mut active=vec![self.value(scene)?];let mut visited=HashSet::new();
        while let Some(scene)=active.pop(){
            if !visited.insert(scene.old()){continue;}
            let ad=scene.follow("adt");
            let mut driven=HashSet::new();
            if let Some(ad)=ad {
                let path=|curve:Value<'_>|{
                    ["rna_path_ptr", "rna_path", "rna_path_legacy"].into_iter().find(|field|curve.field(field).is_some())
                        .map_or("", |field|curve.string(field)).to_owned()
                };
                driven.extend(ad.list("drivers").map(path));
                if let Some(action)=ad.follow("action") {
                    driven.extend(action.list("curves").map(path));
                    let slot=if ad.field("slot_handle").is_some(){ad.int("slot_handle")}else{ad.int("action_slot_handle")};
                    for layer in action.pointers("layer_array").filter_map(|id|action.get(id)){
                        for strip in layer.pointers("strip_array").filter_map(|id|layer.get(id)) {
                            let index=strip.int("data_index").max(0) as usize;
                            if let Some(keyframe)=action.pointers("strip_keyframe_data_array").nth(index).and_then(|id|action.get(id)) {
                                for bag in keyframe.pointers("channelbag_array").filter_map(|id|keyframe.get(id)).filter(|v|v.int("slot_handle")==slot){
                                    driven.extend(bag.pointers("fcurve_array").filter_map(|id|bag.get(id)).map(path));
                                }
                            }
                        }
                    }
                }
            }
            let flags=scene.int("audio.flag");let next=(flags&!8)|if driven.contains("audio_volume"){8}else{0};
            if flags!=next{changes.push((Key::id(scene.old()),"audio.flag",next));}
            let mut rows=scene.follow("ed").into_iter().flat_map(|v|v.list("seqbase")).collect::<Vec<_>>();
            while let Some(s)=rows.pop(){
                rows.extend(s.list("seqbase"));
                if s.int("type")==2{active.extend(s.follow("scene"));}
                let name=serde_json::to_string(super::nested::vse::name(s)).map_err(|e|ShimError::value(e.to_string()))?;
                let prefix=format!("sequence_editor.strips_all[{name}]");
                let flags=s.int("flag");let mut next=flags;
                for (key,bit) in [("volume",24),("pitch",25),("pan",26)] {
                    let on=driven.contains(&format!("{prefix}.{key}"));
                    next=(next&!(1<<bit))|if on{1<<bit}else{0};
                }
                if next!=flags{changes.push((Key::data(scene.old(),s.old()),"flag",next));}
            }
        }
        if changes.is_empty(){return Ok(());}
        self.edit(|edit|{for (h,key,bits) in changes{edit.int(h,key,bits)?;}Ok(())})
    }
}
