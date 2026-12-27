use super::{Edit, Handle, Key, NativeEngine, Result, ShimError};

pub enum ScreenField<'a> {
    Int(&'a str, i64),
    Float(&'a str, f32),
    Floats(&'a str, &'a [f32]),
    Ptr(&'a str, Option<Handle>),
    String(&'a str, &'a str),
}

impl NativeEngine {
    pub fn screen_view_state(&self,region:Handle,name:&str)->Result<Option<Handle>> {
        let value=self.value(region)?;
        if value.ty()!="ARegion" {return Err(ShimError::value("expected a region"));}
        value.list("view_states").find(|v|v.string("idname")==name)
            .map(|v|self.handle(Key::data(region.owner(),v.old()))).transpose()
    }

    pub fn screen_ensure_view_state(&mut self,region:Handle,name:&str)->Result<Handle> {
        if let Some(state)=self.screen_view_state(region,name)? {return Ok(state);}
        self.writable(region)?;
        let key=self.edit(|e|{
            let key=e.add(region.owner(),"uiViewStateLink",1)?;
            e.string(key,"idname",name)?;
            e.push(region.key,"view_states",key)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn screen_view_clip(&mut self, view:Handle, clipped:Option<(&[f32;24], &[f32;24])>) -> Result<()> {
        self.writable(view)?;
        self.edit_view_state(|e| {
            let value=e.value(view.key)?;
            let flag=value.int("rflag");
            let bounds=value.ptr("clipbb");
            if let Some((planes,points))=clipped {
                let key=if bounds==0 {
                    let key=e.add(view.owner(),"BoundBox",1)?;
                    e.ptr(view.key,"clipbb",key.old)?;
                    key
                }else{Key::data(view.owner(),bounds)};
                e.floats(key,"vec",points)?;
                e.floats(view.key,"clip",planes)?;
                e.int(view.key,"rflag",flag|4)
            } else {
                if bounds!=0 {
                    e.ptr(view.key,"clipbb",0)?;
                    e.delete(Key::data(view.owner(),bounds))?;
                }
                e.int(view.key,"rflag",flag&!4)
            }
        })
    }

    pub fn screen_owner(&self, handle: Handle) -> Result<Handle> {
        self.value(handle)?;
        self.handle(Key::id(handle.owner()))
    }

    pub fn screen_fields(&mut self, changes: &[(Handle, &[ScreenField<'_>])]) -> Result<()> {
        for (handle, fields) in changes {
            self.writable(*handle)?;
            if handle.row.is_some() { return Err(ShimError::value("expected an independently allocated editor record")); }
            for field in *fields {
                if let ScreenField::Ptr(_, Some(pointer)) = field { self.value(*pointer)?; }
            }
        }
        let stage = |edit: &mut Edit<'_>| {
            for (handle, fields) in changes {
                for field in *fields {
                    match *field {
                        ScreenField::Int(path, value) => edit.int(handle.key, path, value)?,
                        ScreenField::Float(path, value) => edit.floats(handle.key, path, &[value])?,
                        ScreenField::Floats(path, value) => edit.floats(handle.key, path, value)?,
                        ScreenField::Ptr(path, value) => edit.ptr(handle.key, path, value.map_or(0, Handle::old))?,
                        ScreenField::String(path, value) => edit.string(handle.key, path, value)?,
                    }
                }
            }
            Ok(())
        };
        if changes.iter().any(|(h, _)| self.kind(*h).is_ok_and(|kind| matches!(kind, super::Kind::Scene | super::Kind::Object | super::Kind::Camera))) {
            self.edit(stage)
        } else {
            self.edit_view_state(stage)
        }
    }

    pub fn screen_clear_view_matrices(&mut self, view: Handle) -> Result<()> {
        let zeros = [0_f32; 16];
        let record = self.value(view)?;
        let fields: Vec<_> = ["viewmat", "viewinv", "winmat", "persmat", "persinv"]
            .into_iter().filter(|path| record.floats::<16>(path).iter().any(|&x| x != 0.))
            .map(|path| ScreenField::Floats(path, &zeros[..])).collect();
        if fields.is_empty() { return Ok(()); }
        self.screen_fields(&[(view, &fields)])
    }
}
