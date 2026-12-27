use super::super::{Handle,NativeEngine,Result};

impl NativeEngine {
    pub fn clip_select_tracks(&mut self,clip:Handle,action:&str)->Result<()> {
        let Some(object)=self.tracking_active(clip)?else{return Ok(());};
        let o=self.value(object)?;
        let selected=|v:ba_blend::Value<'_>|["flag","pat_flag","search_flag"].into_iter().any(|f|v.int(f)&1!=0);
        let any=o.list("tracks").any(|v|v.int("flag")&32==0&&selected(v))||
            o.list("plane_tracks").any(|v|v.int("flag")&3==1);
        let operation=match action{"DESELECT"=>"SET","INVERT"=>"XOR","TOGGLE" if any=>"SET",_=>"ADD"};
        let hits=if action=="DESELECT"||action=="TOGGLE"&&any{Vec::new()}
            else{o.list("tracks").chain(o.list("plane_tracks")).map(|v|(v.old(),7)).collect()};
        self.tracking_selection(clip,&hits,operation,None)?;
        Ok(())
    }
    pub fn clip_add_marker(&mut self,clip:Handle,scene_frame:i32,location:[f32;2])->Result<()> {
        let frame=scene_frame-self.value(clip)?.int("start_frame") as i32+1;
        self.transaction(|e|{
            let object=if let Some(o)=e.tracking_active(clip)?{o}else{e.tracking_object_new(clip,"Camera")?};
            e.clip_select_tracks(clip,"DESELECT")?;
            e.tracking_track_new(clip,object,"Track",frame,location,true)?;
            Ok(())
        })
    }
}
