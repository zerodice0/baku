use super::{Handle,Key,Kind,NativeEngine,Result,ShimError};

impl NativeEngine {
    pub fn screen_camera_background_add(&mut self, camera:Handle, image:Option<Handle>)->Result<()> {
        self.writable(camera)?;
        if self.kind(camera)?!=Kind::Camera || image.is_some_and(|h| self.kind(h).ok()!=Some(Kind::Image)) {
            return Err(ShimError::value("camera background needs a Camera and an optional Image"));
        }
        self.edit(|e| {
            let flag=e.value(camera.key)?.int("flag");
            let item=e.add(camera.old(),"CameraBGImage",1)?;
            e.int(item,"flag",(1<<1)|(1<<5)|(1<<9))?;
            e.int(item,"iuser.flag",1)?;
            e.floats(item,"scale",&[1.])?;
            e.floats(item,"alpha",&[0.5])?;
            if let Some(image)=image {
                e.ptr(item,"ima",image.old())?;
                let users=e.value(image.key)?.int("id.us");
                e.int(image.key,"id.us",users+1)?;
            }
            e.push(camera.key,"bg_images",item)?;
            e.int(camera.key,"flag",flag | (1<<10))
        })
    }
    pub fn screen_camera_background_remove(&mut self,camera:Handle,index:usize)->Result<bool> {
        self.writable(camera)?;
        let v=self.value(camera)?;
        let Some(item)=v.list("bg_images").nth(index) else {return Ok(false);};
        if v.ptr("id.override_library")!=0 && item.int("flag")&(1<<9)==0 {return Ok(false);}
        let item=Key::data(camera.old(),item.old());
        self.edit(|e| {
            let record=e.value(item)?;
            for path in ["ima","clip"] {
                if let Some(id)=record.follow(path) {
                    e.int(Key::id(id.old()),"id.us",(id.int("id.us")-1).max(0))?;
                }
            }
            e.unlink(camera.key,"bg_images",item)?;
            e.delete(item)
        })?;
        Ok(true)
    }
}
