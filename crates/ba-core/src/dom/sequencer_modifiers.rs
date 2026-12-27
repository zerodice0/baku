use super::{Handle, Key, NativeEngine, Result, ShimError, adjust_user, copy_data, curves, unique_name};

const ACTIVE:i64=1<<2;

impl NativeEngine {
    pub fn vse_modifier_reorder(&mut self,strip:Handle,from:usize,to:usize)->Result<bool>{
        self.writable(strip)?;
        let mut list=self.value(strip)?.list("modifiers").map(|v|Key::data(strip.owner(),v.old())).collect::<Vec<_>>();
        if from>=list.len()||to>=list.len()||from==to{return Ok(false);}
        let moved=list.remove(from);list.insert(to,moved);
        self.edit(|edit|{
            edit.ptr(strip.key,"modifiers.first",list[0].old)?;
            edit.ptr(strip.key,"modifiers.last",list[list.len()-1].old)?;
            for (i,key) in list.iter().copied().enumerate().take(from.max(to)+2).skip(from.min(to).saturating_sub(1)){
                edit.ptr(key,"modifier.prev",i.checked_sub(1).map_or(0,|n|list[n].old))?;
                edit.ptr(key,"modifier.next",list.get(i+1).map_or(0,|next|next.old))?;
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn vse_modifier_select(&mut self,strip:Handle,active:Option<Handle>)->Result<()> {
        self.writable(strip)?;
        let flags=self.value(strip)?.list("modifiers").filter_map(|m|{
            let from=m.int("modifier.flag");
            let to=if active.is_some_and(|h|h.old()==m.old()){from|ACTIVE}else{from&!ACTIVE};
            (to!=from).then_some((Key::data(strip.owner(),m.old()),to))
        }).collect::<Vec<_>>();
        if flags.is_empty(){return Ok(());}
        self.edit(|edit|{for (key,flag) in flags{edit.int(key,"modifier.flag",flag)?;}Ok(())})
    }

    pub fn vse_modifier_clone(&mut self, source:Handle,target:Handle, only:Option<Handle>,replace:bool,select:bool)->Result<()> {
        self.writable(target)?;
        let doc=self.doc.clone();
        let src=source.key.value(doc.blend())?;
        let dst=target.key.value(doc.blend())?;
        let same_parent=source.owner()==target.owner();
        let old:Vec<_>=dst.list("modifiers").collect();
        let names=if replace{std::collections::HashSet::new()}else{old.iter().map(|m|m.string("modifier.name").to_owned()).collect()};
        let mut names=names;
        let mut uid=old.iter().map(|v|v.int("modifier.persistent_uid")).max().unwrap_or(0);
        self.edit(|edit| {
            let mut active_new=0;
            if replace {
                for m in &old {
                    let key=Key::data(target.owner(),m.old());
                    edit.unlink(target.key,"modifiers",key)?;
                    curves::drop_aux(edit,target.owner(),*m)?;
                    for field in ["modifier.mask_id","node_group"] {let id=m.ptr(field);if id!=0{adjust_user(edit,id,-1)?;}}
                    edit.delete(key)?;
                }
            }
            for m in src.list("modifiers").filter(|v|only.is_none_or(|h|h.old()==v.old())) {
                let key=copy_data(edit,target.owner(),m,true)?;
                uid+=1;
                let name=unique_name(m.string("modifier.name"),&names.iter().map(String::as_str).collect())?;
                edit.string(key,"modifier.name",&name)?;names.insert(name);
                edit.int(key,"modifier.persistent_uid",uid)?;
                edit.ptr(key,"modifier.runtime",0)?;
                if !same_parent || m.ptr("modifier.mask_strip")==target.old(){edit.ptr(key,"modifier.mask_strip",0)?;}
                for field in ["modifier.mask_id","node_group"] {let id=m.ptr(field);if id!=0{adjust_user(edit,id,1)?;}}
                curves::copy_aux(edit,key,m)?;
                let flags=m.int("modifier.flag");
                if select {edit.int(key,"modifier.flag",flags|ACTIVE)?;}
                if select||flags&ACTIVE!=0 {active_new=key.old;}
                edit.push(target.key,"modifiers",key)?;
            }
            if active_new!=0 && !replace {
                for m in &old {let flags=m.int("modifier.flag");if flags&ACTIVE!=0 {edit.int(Key::data(target.owner(),m.old()),"modifier.flag",flags&!ACTIVE)?;}}
            }
            Ok(())
        })
    }

    pub fn vse_modifier_equalizer(&mut self,h:Handle,bands:&[[f32;2]])->Result<()> {
        self.writable(h)?;
        let doc=self.doc.clone();let md=h.key.value(doc.blend())?;
        if md.ty()!="SoundEqualizerModifierData" {return Err(ShimError::value("expected Sound Equalizer modifier"));}
        self.edit(|edit|{
            curves::drop_aux(edit,h.owner(),md)?;
            edit.ptr(h.key,"graphics.first",0)?;edit.ptr(h.key,"graphics.last",0)?;
            for &[lo,hi] in bands{curves::add_eq(edit,h.key,lo,hi)?;}
            Ok(())
        })
    }
}
