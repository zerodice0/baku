use super::*;

impl NativeEngine {
    pub fn api_camera_background_new(&mut self, camera: Handle) -> Result<Handle> {
        if self.value(camera)?.ty() != "Camera" {
            return Err(ShimError::value("expected a Camera"));
        }
        self.writable(camera)?;
        let item = self.edit(|edit| {
            let item = edit.add(camera.owner(), "CameraBGImage", 1)?;
            edit.floats(item, "scale", &[1.])?;
            edit.floats(item, "alpha", &[0.5])?;
            edit.int(item, "iuser.flag", 1)?;
            edit.int(item, "flag", (1 << 1) | (1 << 5) | (1 << 9))?;
            edit.push(camera.key, "bg_images", item)?;
            Ok(item)
        })?;
        self.handle(item)
    }

    pub fn api_camera_background_remove(&mut self, camera: Handle, item: Handle) -> Result<()> {
        self.writable(camera)?;
        let record = self.value(camera)?;
        if record.ty() != "Camera"
            || item.owner() != camera.owner()
            || !record
                .list("bg_images")
                .any(|image| image.old() == item.old())
        {
            return Err(ShimError::value(
                "background image does not belong to this camera",
            ));
        }
        let image = self.value(item)?;
        let references = [image.ptr("ima"), image.ptr("clip")];
        self.edit(|edit| {
            for old in references.into_iter().filter(|&old| old != 0) {
                let id = Key::id(old);
                let value = edit.value(id)?;
                let users =
                    (value.int("id.us") - 1).max(i64::from(value.int("id.flag") & 512 != 0));
                edit.int(id, "id.us", users)?;
            }
            edit.unlink(camera.key, "bg_images", item.key)?;
            edit.delete(item.key)
        })
    }

    pub(in crate::dom) fn camera_custom_mode_set(&mut self, h: Handle, mode: i64) -> Result<()> {
        let camera = self.value(h)?;
        if camera.int("custom_mode") == mode {
            return Ok(());
        }
        let shader = camera.ptr("custom_shader");
        let code = camera.ptr("custom_bytecode");
        let filepath = if mode == 1 && shader != 0 {
            self.text_filepath(self.handle(Key::id(shader))?)?
        } else {
            String::new()
        };
        self.edit(|edit| {
            edit.int(h.key, "custom_mode", mode)?;
            edit.string(h.key, "custom_filepath", &filepath)?;
            edit.string(h.key, "custom_bytecode_hash", "")?;
            if shader != 0 {
                let key = Key::id(shader);
                let text = edit.value(key)?;
                let users = (text.int("id.us") - 1).max(i64::from(text.int("id.flag") & 512 != 0));
                edit.int(key, "id.us", users)?;
                edit.ptr(h.key, "custom_shader", 0)?;
            }
            if code != 0 {
                edit.ptr(h.key, "custom_bytecode", 0)?;
                edit.delete(Key::data(h.owner(), code))?;
            }
            Ok(())
        })
    }
}
