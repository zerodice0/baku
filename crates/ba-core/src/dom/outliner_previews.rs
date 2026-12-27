use super::{Handle, NativeEngine, Result, ShimError, edit::{Edit, Key, write_uint}};

fn preview_storage_order(image: &mut image::RgbaImage) {
    for pixel in image.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for chan in &mut pixel.0[..3] { *chan = ((u16::from(*chan) * alpha + 127) / 255) as u8; }
    }
    image::imageops::flip_vertical_in_place(image);
}

fn clear_rects(edit: &mut Edit<'_>, preview: Key) -> Result<()> {
    let pixels: Vec<_> = edit.value(preview)?.pointers("rect").filter(|&old| old != 0).collect();
    edit.field(preview, "rect")?.fill(0);
    for addr in pixels { edit.delete(Key::data(preview.owner, addr))?; }
    Ok(())
}

impl NativeEngine {
    pub fn editor_preview_remove(&mut self, id: Handle) -> Result<()> {
        self.writable(id)?;
        let old = self.value(id)?.ptr("preview");
        if old == 0 { return Ok(()); }
        self.edit(|e| {
            let preview = Key::data(id.owner(), old);
            clear_rects(e, preview)?;
            e.ptr(id.key, "preview", 0)?;
            e.delete(preview)
        })
    }

    pub fn editor_previews_clear(&mut self, kinds: &[&str]) -> Result<()> {
        let ids: Vec<_> = kinds.iter().flat_map(|kind| self.document().ids(kind))
            .filter(|v| v.field("preview").is_some())
            .map(|v| (Key::id(v.old()), v.ptr("preview")))
            .collect();
        self.edit(|e| {
            for (id, old) in ids {
                let preview = if old == 0 {
                    let preview = e.add(id.old(), "PreviewImage", 1)?;
                    e.ptr(id, "preview", preview.old())?;
                    preview
                } else { Key::data(id.old(), old) };
                clear_rects(e, preview)?;
                e.field(preview, "w")?.fill(0);
                e.field(preview, "h")?.fill(0);
                e.field(preview, "changed_timestamp")?.fill(0);
                let endian = e.file.header().endian;
                for flag in e.field(preview, "flag")?.chunks_exact_mut(2) {
                    let bits = endian.u16([flag[0], flag[1]]);
                    write_uint(endian, flag, u64::from((bits | 1) & !2))?;
                }
            }
            Ok(())
        })
    }

    pub fn editor_preview_load(&mut self, id: Handle, bytes: &[u8]) -> Result<()> {
        let decoded = image::load_from_memory(bytes).map_err(|e| ShimError::value(format!("could not decode preview: {e}")))?;
        let preview = decoded.thumbnail(256, 256).into_rgba8();
        self.editor_preview_store(id, preview, true)
    }

    pub fn editor_preview_store(&mut self, id: Handle, mut preview: image::RgbaImage, custom: bool) -> Result<()> {
        let (w, h) = preview.dimensions();
        if w == 0 || h == 0 { return Err(ShimError::value("preview is empty")); }
        preview_storage_order(&mut preview);
        let (iw, ih) = if w > h { (32, (u64::from(h) * 32 / u64::from(w)) as u32 + 1) }
            else if h > w { ((u64::from(w) * 32 / u64::from(h)) as u32 + 1, 32) }
            else { (32, 32) };
        let icon = image::imageops::resize(&preview, iw, ih, image::imageops::FilterType::Triangle);
        self.store_preview_images(id, &icon, &preview, if custom { 2 } else { 0 })
    }

    pub fn editor_preview_store_rendered(&mut self, ids: impl IntoIterator<Item = Handle>, mut icon: image::RgbaImage, mut image: image::RgbaImage) -> Result<()> {
        preview_storage_order(&mut icon);
        preview_storage_order(&mut image);
        for id in ids { self.store_preview_images(id, &icon, &image, 0)?; }
        Ok(())
    }

    pub fn editor_preview_store_screenshot(&mut self, id: Handle, mut capture: image::RgbaImage) -> Result<()> {
        let (w, h) = capture.dimensions();
        if w == 0 || h == 0 { return Err(ShimError::value("preview is empty")); }
        preview_storage_order(&mut capture);
        let scale = |size: u64| {
            let major = u64::from(w.max(h));
            let x = (u64::from(w) * size / major).max(1) as u32;
            let y = (u64::from(h) * size / major).max(1) as u32;
            image::imageops::resize(&capture, x, y, image::imageops::FilterType::Nearest)
        };
        self.store_preview_images(id, &scale(32), &scale(256), 3)
    }

    fn store_preview_images(&mut self, id: Handle, icon: &image::RgbaImage, preview: &image::RgbaImage, flags: u64) -> Result<()> {
        self.writable(id)?;
        let value = self.value(id)?;
        if value.field("preview").is_none() { return Err(ShimError::value("ID does not support previews")); }
        let old = value.ptr("preview");
        let (iw, ih) = icon.dimensions();
        let (w, h) = preview.dimensions();
        self.edit(|e| {
            let new = e.add(id.owner(), "PreviewImage", 1)?;
            let irect = e.raw(id.owner(), icon.as_raw())?;
            let prect = e.raw(id.owner(), preview.as_raw())?;
            let endian = e.file.header().endian;
            let dims = e.field(new, "w")?;
            write_uint(endian, &mut dims[..4], u64::from(iw))?;
            write_uint(endian, &mut dims[4..], u64::from(w))?;
            let dims = e.field(new, "h")?;
            write_uint(endian, &mut dims[..4], u64::from(ih))?;
            write_uint(endian, &mut dims[4..], u64::from(h))?;
            let rects = e.field(new, "rect")?;
            let stride = rects.len() / 2;
            write_uint(endian, &mut rects[..stride], irect.old())?;
            write_uint(endian, &mut rects[stride..], prect.old())?;
            if flags != 0 { for field in e.field(new, "flag")?.chunks_exact_mut(2) { write_uint(endian, field, flags)?; } }
            e.ptr(id.key, "preview", new.old())?;
            if old != 0 {
                let previous = Key::data(id.owner(), old);
                clear_rects(e, previous)?;
                e.delete(previous)?;
            }
            Ok(())
        })
    }
}
