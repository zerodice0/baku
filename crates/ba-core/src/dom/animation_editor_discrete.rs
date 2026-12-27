use super::*;
use crate::dom::{authoring, ids::grease_pencil as gp_edit};
use ba_blend::grease_pencil as gp;

impl NativeEngine {
    pub fn editor_mask_channel_active(&mut self, layer: Handle) -> Result<()> {
        let mask = self.gp_id(layer)?;
        let index = self.value(mask)?.list("masklayers").position(|v| v.old() == layer.old())
            .ok_or_else(|| ShimError::missing("mask layer"))?;
        self.writable(mask)?;
        self.edit(|e| e.int(mask.key, "masklay_act", index as i64))
    }

    pub fn editor_annotation_channel_delete(&mut self, layer: Handle) -> Result<()> {
        let parent = self.gp_id(layer)?;
        self.writable(layer)?;
        let raw = self.value(layer)?;
        require(raw, "bGPDlayer")?;
        let doc = self.doc.clone();
        let raw = layer.key.value(doc.blend())?;
        let replacement = if raw.int("flag") & 4 != 0 { raw.ptr("prev") } else { 0 };
        let replacement = if raw.int("flag") & 4 != 0 && replacement == 0 { raw.ptr("next") } else { replacement };
        self.edit(|e| {
            e.unlink(parent.key, "layers", layer.key)?;
            for frame in raw.list("frames") { gp_edit::remove_annotation_frame(e, layer.owner(), frame)?; }
            e.delete(layer.key)?;
            if replacement != 0 {
                let next = Key::data(layer.owner(), replacement);
                e.int(next, "flag", e.value(next)?.int("flag") | 4)?;
            }
            Ok(())
        })
    }

    /// Update selected bits in the real layer-frame storage, not in F-Curves.
    pub fn editor_discrete_select(&mut self, layer: Handle, mut op: impl FnMut(i32, bool, u8) -> Option<bool>) -> Result<()> {
        let value = self.value(layer)?;
        if value.ty() == gp::LAYER {
            let changes: Vec<_> = gp::frames(value).enumerate().filter_map(|(i, frame)| {
                let old = frame.flag & 1 != 0;
                (frame.index >= 0).then(|| op(frame.number, old, frame.kind)).flatten()
                    .filter(|&new| new != old).map(|new| (i, (frame.flag & !1) | u32::from(new)))
            }).collect();
            if changes.is_empty() { return Ok(()); }
            let key = Key::data(layer.owner(), value.ptr("frames_storage.values"));
            self.writable(layer)?;
            return self.edit(|e| {
                for (i, flag) in changes {
                    authoring::write_array_elem_uint(e, key, "GreasePencilFrame", i, "flag", u64::from(flag))?;
                }
                Ok(())
            });
        }
        let (list, frame, mask) = discrete_fields(value)?;
        let changes: Vec<_> = value.list(list).filter_map(|record| {
            let flag = record.int("flag");
            let old = flag & mask != 0;
            op(record.int(frame) as i32, old, record.int("key_type") as u8)
                .filter(|&new| new != old)
                .map(|new| (record.old(), (flag & !mask) | if new { mask } else { 0 }))
        }).collect();
        if changes.is_empty() { return Ok(()); }
        self.writable(layer)?;
        self.edit(|e| {
            for (old, flag) in changes { e.int(Key::data(layer.owner(), old), "flag", flag)?; }
            Ok(())
        })
    }

    pub fn editor_discrete_delete(&mut self, layer: Handle) -> Result<bool> {
        let value = self.value(layer)?;
        if value.ty() == gp::LAYER {
            return self.editor_gp_retime(layer, |_| None);
        }
        let (list, _, mask) = discrete_fields(value)?;
        let remove: Vec<_> = value.list(list).filter(|v| v.int("flag") & mask != 0).map(|v| v.old()).collect();
        if remove.is_empty() { return Ok(false); }
        self.writable(layer)?;
        self.edit(|e| {
            for old in remove {
                let key = Key::data(layer.owner(), old);
                e.unlink(layer.key, list, key)?;
                if list == "splines_shapes" {
                    let data = e.value(key)?.ptr("data");
                    if data != 0 { e.delete(Key::data(layer.owner(), data))?; }
                    e.delete(key)?;
                } else {
                    let frame = e.value(key)?;
                    if e.value(layer.key)?.ptr("actframe") == old { e.ptr(layer.key, "actframe", 0)?; }
                    gp_edit::remove_annotation_frame(e, layer.owner(), frame)?;
                }
            }
            Ok(true)
        })
    }

    pub fn editor_discrete_retime(&mut self, layer: Handle, map: impl Fn(i32) -> i32) -> Result<()> {
        let value = self.value(layer)?;
        if value.ty() == gp::LAYER {
            self.editor_gp_retime(layer, |frame| Some(map(frame)))?;
            return Ok(());
        }
        let (list, frame, mask) = discrete_fields(value)?;
        if value.ty()=="MaskLayer" {
            let mut changed=false;
            let mut order:Vec<_>=value.list(list).map(|v|{
                let old=v.int(frame) as i32;
                let selected=v.int("flag")&mask!=0;
                let new=if selected{map(old)}else{old};
                changed|=old!=new;
                (new,selected,v.old(),v.ptr("data"),old!=new)
            }).collect();
            if !changed{return Ok(());}
            self.writable(layer)?;
            order.sort_by_key(|&(time,selected,..)|(time,selected));
            return self.edit(|e|{
                let mut keep=Vec::with_capacity(order.len());
                for (i,&(time,_,old,vertices,changed)) in order.iter().enumerate() {
                    let key=Key::data(layer.owner(),old);
                    if order.get(i+1).is_some_and(|row|row.0==time) {
                        if vertices!=0{e.delete(Key::data(layer.owner(),vertices))?;}
                        e.delete(key)?;
                    }else{
                        if changed{e.int(key,frame,i64::from(time))?;}
                        keep.push(old);
                    }
                }
                write_list(e,layer.key,list,&keep)
            });
        }
        let updates: Vec<_> = value.list(list).filter(|v| v.int("flag") & mask != 0)
            .filter_map(|v| {
                let old = v.int(frame) as i32;
                let new = map(old);
                (old != new).then_some((Key::data(layer.owner(), v.old()), new))
            }).collect();
        if updates.is_empty() { return Ok(()); }
        self.writable(layer)?;
        self.edit(|e| {
            for (key, new) in updates { e.int(key, frame, i64::from(new))?; }
            Ok(())
        })
    }

    pub fn editor_discrete_duplicate(&mut self, layer: Handle, shift: Option<i32>) -> Result<bool> {
        let source = self.value(layer)?;
        if source.ty() == gp::LAYER {
            if let Some(shift) = shift { return self.editor_gp_duplicate_move(layer, shift); }
            if gp::frames(source).any(|f| f.index >= 0 && f.flag & 1 != 0) {
                return Err(ShimError::unsupported("Grease Pencil duplicate requires the frame move transform"));
            }
            return Ok(false);
        }
        let (list, frame, mask) = discrete_fields(source)?;
        if !source.list(list).any(|v| v.int("flag") & mask != 0) { return Ok(false); }
        self.writable(layer)?;
        self.edit(|e| {
            let mut order = Vec::new();
            for v in e.value(layer.key)?.list(list) {
                let n = v.int(frame);
                order.push((n, v.old()));
                let flag = v.int("flag");
                if flag & mask == 0 { continue; }
                let new = if list == "frames" {
                    Self::editor_annotation_clone_frame(e, layer.owner(), v)?
                } else {
                    let new = e.add(layer.owner(), "MaskLayerShape", 1)?;
                    e.bytes_mut(new)?.copy_from_slice(v.bytes());
                    if let Some(data) = v.data("data") {
                        let copy = e.raw(layer.owner(), data)?;
                        e.ptr(new, "data", copy.old)?;
                    }
                    new
                };
                let dest = i64::from((n as i32).saturating_add(shift.unwrap_or(0)));
                e.int(new, frame, dest)?;
                e.int(Key::data(layer.owner(), v.old()), "flag", flag & !mask)?;
                order.push((dest, new.old));
            }
            if shift.is_some_and(|shift| shift != 0) { order.sort_by_key(|&(n, _)| n); }
            write_list(e, layer.key, list, &order.into_iter().map(|(_, old)| old).collect::<Vec<_>>())?;
            Ok(true)
        })
    }

    pub fn editor_discrete_insert(&mut self, layer: Handle, frame: i32, hold: bool) -> Result<()> {
        let raw = self.value(layer)?;
        if raw.ty() == gp::LAYER {
            if gp::frames(raw).any(|f| f.number == frame) { return Ok(()); }
            if let Some(source) = gp::frame_at(raw, frame).filter(|_| hold) {
                return self.gp_edit_frame(layer, "copy", source.number, frame, false);
            }
            return self.gp_edit_frame(layer, "new", frame, 0, false);
        }
        if raw.ty() == "bGPDlayer" && !raw.list("frames").any(|f| f.int("framenum") == i64::from(frame)) {
            return self.editor_annotation_insert(layer, frame, hold);
        }
        Ok(())
    }

    pub fn editor_discrete_key_type(&mut self, layer: Handle, ty: u8) -> Result<()> {
        let value = self.value(layer)?;
        if value.ty() == gp::LAYER {
            let changes: Vec<_> = gp::frames(value).enumerate().filter_map(|(i, frame)| {
                (frame.index >= 0 && frame.flag & 1 != 0 && frame.kind != ty).then_some(i)
            }).collect();
            if !changes.is_empty() {
                let key = Key::data(layer.owner(), value.ptr("frames_storage.values"));
                self.writable(layer)?;
                self.edit(|e| {
                    for i in changes {
                        authoring::write_array_elem_uint(e, key, "GreasePencilFrame", i, "type", u64::from(ty))?;
                    }
                    Ok(())
                })?;
            }
        } else if value.ty() == "bGPDlayer" {
            let frames: Vec<_> = value.list("frames").filter(|f| f.int("flag") & 2 != 0 && f.int("key_type") != i64::from(ty)).map(|f| f.old()).collect();
            if !frames.is_empty() {
                self.writable(layer)?;
                self.edit(|e| {
                    for frame in frames { e.int(Key::data(layer.owner(), frame), "key_type", i64::from(ty))?; }
                    Ok(())
                })?;
            }
        }
        Ok(())
    }
}

fn discrete_fields(value: Value<'_>) -> Result<(&'static str, &'static str, i64)> {
    match value.ty() {
        "bGPDlayer" => Ok(("frames", "framenum", 2)),
        "MaskLayer" => Ok(("splines_shapes", "frame", 1)),
        _ => Err(ShimError::value("expected a Grease Pencil, annotation or mask layer")),
    }
}
