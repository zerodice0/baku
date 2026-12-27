use super::{Handle, Key, NativeEngine, Result, ShimError};
use crate::dom::nested::vse::{bounds, fps};
use std::collections::HashSet;

impl NativeEngine {
    pub fn vse_current_parent(&self, editor: Handle) -> Result<Handle> {
        let v=self.value(editor)?;
        let old=v.ptr("current_meta_strip");
        if old!=0{self.handle(Key::data(editor.owner(),old))}else{Ok(editor)}
    }

    pub fn vse_toggle_meta(&mut self, editor: Handle) -> Result<bool> {
        self.writable(editor)?;
        let v = self.value(editor)?;
        let last = v.list("metastack").last().map(|m| (m.old(), m.ptr("parent_strip"),m.ptr("old_strip")));
        let active = v.follow("act_strip").filter(|s| s.int("type") == 1 && s.int("flag") & 1 != 0);
        let owner = editor.owner();
        if let Some(s) = active {
            let rate = fps(self.document().get(owner).ok_or_else(|| ShimError::missing("scene"))?);
            let [left, right] = bounds(s, rate);
            let target = s.old();
            let parent = last.map_or(0, |(_, target,_)| target);
            self.edit(|edit| {
                let m = edit.add(owner, "MetaStack", 1)?;
                edit.ptr(m, "old_strip", parent)?;
                edit.ptr(m, "parent_strip", target)?;
                let bytes = match edit.file.header().endian {
                    ba_blend::Endian::Little => [left.to_le_bytes(), right.to_le_bytes()],
                    ba_blend::Endian::Big => [left.to_be_bytes(), right.to_be_bytes()],
                };
                let dst = edit.field(m, "disp_range")?;
                dst[..4].copy_from_slice(&bytes[0]);
                dst[4..].copy_from_slice(&bytes[1]);
                edit.push(editor.key, "metastack", m)?;
                edit.ptr(editor.key,"current_meta_strip",target)?;
                edit.ptr(editor.key, "act_strip", 0)
            })?;
        } else if let Some((old, target,parent)) = last {
            self.edit(|edit| {
                let m = Key::data(owner, old);
                edit.unlink(editor.key, "metastack", m)?;
                edit.delete(m)?;
                edit.ptr(editor.key,"current_meta_strip",parent)?;
                edit.ptr(editor.key, "act_strip", target)
            })?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// `seq::meta_stack_set` for `SequenceEditor.display_stack`: show the timeline inside
    /// `meta` (or the top level), with no active strip.
    pub fn vse_display_stack(&mut self, editor: Handle, meta: Option<Handle>) -> Result<()> {
        self.writable(editor)?;
        let owner = editor.owner();
        let v = self.value(editor)?;
        fn path_to<'a>(parent: ba_blend::Value<'a>, target: u64, path: &mut Vec<ba_blend::Value<'a>>) -> bool {
            for strip in parent.list("seqbase") {
                path.push(strip);
                if strip.old() == target || path_to(strip, target, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
        let mut chain = Vec::new();
        if let Some(meta) = meta
            && !path_to(v, meta.old(), &mut chain)
        {
            return Err(ShimError::value("Strip type must be 'META'"));
        }
        let rate = fps(self.document().get(owner).ok_or_else(|| ShimError::missing("scene"))?);
        let chain: Vec<_> = chain.into_iter().map(|strip| (strip.old(), bounds(strip, rate))).collect();
        let stack: Vec<_> = v.list("metastack").map(|m| m.old()).collect();
        self.edit(|edit| {
            for old in stack {
                let m = Key::data(owner, old);
                edit.unlink(editor.key, "metastack", m)?;
                edit.delete(m)?;
            }
            let mut previous = 0;
            for (target, [left, right]) in chain {
                let m = edit.add(owner, "MetaStack", 1)?;
                edit.ptr(m, "old_strip", previous)?;
                edit.ptr(m, "parent_strip", target)?;
                let bytes = match edit.file.header().endian {
                    ba_blend::Endian::Little => [left.to_le_bytes(), right.to_le_bytes()],
                    ba_blend::Endian::Big => [left.to_be_bytes(), right.to_be_bytes()],
                };
                let dst = edit.field(m, "disp_range")?;
                dst[..4].copy_from_slice(&bytes[0]);
                dst[4..].copy_from_slice(&bytes[1]);
                edit.push(editor.key, "metastack", m)?;
                previous = target;
            }
            edit.ptr(editor.key, "current_meta_strip", previous)?;
            edit.ptr(editor.key, "act_strip", 0)
        })
    }

    pub fn vse_connection_edit(&mut self, parent: Handle, selected: &[Handle], connect: bool, toggle: bool) -> Result<bool> {
        self.writable(parent)?;
        if selected.is_empty() { return Ok(false); }
        let ids: HashSet<_> = selected.iter().map(|h| h.old()).collect();
        let owner = parent.owner();
        let mut already = true;
        let mut remove = Vec::new();
        for strip in self.value(parent)?.list("seqbase") {
            let is_selected = ids.contains(&strip.old());
            let mut count = 0;
            for entry in strip.list("connections") {
                let target_selected = ids.contains(&entry.ptr("strip_ref"));
                if is_selected || target_selected {
                    remove.push((Key::data(owner, strip.old()), Key::data(owner, entry.old())));
                }
                if is_selected && target_selected { count += 1; }
                else if is_selected { already = false; }
            }
            if is_selected && count + 1 != ids.len() { already = false; }
        }
        let add = connect && !(toggle && already);
        if !remove.is_empty() || (add && selected.len() > 1) {
            self.edit(|edit| {
                for (strip, entry) in remove {
                    edit.unlink(strip, "connections", entry)?;
                    edit.delete(entry)?;
                }
                if add {
                    for &a in selected {
                        for &b in selected {
                            if a == b { continue; }
                            let entry = edit.add(owner, edit.file.dna().vse_disk_type("StripConnection"), 1)?;
                            edit.ptr(entry, "strip_ref", b.old())?;
                            edit.push(a.key, "connections", entry)?;
                        }
                    }
                }
                Ok(())
            })?;
            return Ok(true);
        }
        Ok(connect)
    }

    pub fn vse_split_links(&mut self,parent:Handle,parts:&[(Handle,Option<Handle>,Option<Handle>)])->Result<()>{
        let owner=parent.owner();
        let members=parts.iter().map(|&(a,l,r)|(a.old(),[l,r])).collect::<std::collections::HashMap<_,_>>();
        let mut disconnect=Vec::new();let mut join=Vec::new();let mut inputs=Vec::new();
        for s in self.value(parent)?.list("seqbase") {
            let old=s.old();
            let sides=members.get(&old).copied();
            for c in s.list("connections") {
                let to=c.ptr("strip_ref");
                if sides.is_some()||members.contains_key(&to) {
                    disconnect.push((Key::data(owner,old),Key::data(owner,c.old())));
                    if let (Some(sides),Some(target))=(sides,members.get(&to)){
                        for (a,b) in sides.into_iter().zip(target) {
                            if let (Some(a),Some(b))=(a,b){join.push((a.key,b.old()));}
                        }
                    }
                }
            }
            if let Some(sides)=sides{
                for field in ["input1","input2"] {
                    let target=s.ptr(field);
                    if let Some(mapped)=members.get(&target) {
                        for (a,b) in sides.into_iter().zip(mapped){
                            if let (Some(a),Some(b))=(a,b) && b.old()!=target{inputs.push((a.key,field,b.old()));}
                        }
                    }
                }
            }
        }
        if parts.is_empty(){return Ok(());}
        self.edit(|edit|{
            // Blender detaches the chain before appending its left and right sides.
            for &(_, left, right) in parts {
                for h in [left, right].into_iter().flatten() {
                    edit.unlink(parent.key, "seqbase", h.key)?;
                }
            }
            for side in [false, true] {
                for &(_, left, right) in parts {
                    if let Some(h) = if side { right } else { left } {
                        edit.push(parent.key, "seqbase", h.key)?;
                    }
                }
            }
            for (from,key) in disconnect{edit.unlink(from,"connections",key)?;edit.delete(key)?;}
            for (from,to) in join {
                let c=edit.add(owner,edit.file.dna().vse_disk_type("StripConnection"),1)?;
                edit.ptr(c,"strip_ref",to)?;
                edit.push(from,"connections",c)?;
            }
            for (from,field,to) in inputs{edit.ptr(from,field,to)?;}
            Ok(())
        })?;
        self.vse_refresh_ranges(owner)
    }

    pub fn vse_strip_flag_updates(&mut self, changes: &[(Handle, i64)]) -> Result<()> {
        if changes.is_empty() { return Ok(()); }
        for &(strip, _) in changes { self.writable(strip)?; }
        self.edit(|edit| {
            for &(strip, flag) in changes { edit.int(strip.key, "flag", flag)?; }
            Ok(())
        })
    }

    pub fn vse_text_state(&mut self, strip: Handle, text: Option<&str>, cursor: usize, selection: [usize; 2]) -> Result<()> {
        self.writable(strip)?;
        let v = self.value(strip)?.follow("effectdata").filter(|v| v.ty() == "TextVars")
            .ok_or_else(|| ShimError::value("expected a text strip"))?;
        let key = Key::data(strip.owner(), v.old());
        let old = v.ptr("text_ptr");
        self.edit(|edit| {
            if let Some(text) = text {
                super::nested::vse::text(edit, key, text)?;
                if old != 0 { edit.delete(Key::data(strip.owner(), old))?; }
            }
            for (name, at) in [("cursor_offset", cursor), ("selection_start_offset", selection[0]), ("selection_end_offset", selection[1])] {
                edit.int(key, name, i32::try_from(at).map_err(|_| ShimError::range("text cursor offset"))?.into())?;
            }
            Ok(())
        })
    }

    pub fn vse_text_clipboard_get(&self) -> Option<std::sync::Arc<str>> {
        self.editor_clipboard.sequencer_text.clone()
    }

    pub fn vse_text_clipboard_set(&mut self, text: &str) {
        self.editor_clipboard.sequencer_text = Some(text.into());
    }

    pub fn vse_swap_inputs(&mut self, strip: Handle) -> Result<bool> {
        self.writable(strip)?;
        let v=self.value(strip)?;
        let (a,b)=(v.ptr("input1"),v.ptr("input2"));
        if v.int("type")<8 || a==0 || b==0 {return Ok(false);}
        self.edit(|edit| {
            edit.ptr(strip.key,"input1",b)?;
            edit.ptr(strip.key,"input2",a)
        })?;
        Ok(true)
    }

    pub fn vse_swap_data(&mut self, a:Handle,b:Handle)->Result<()> {
        self.writable(a)?;self.writable(b)?;
        let v=self.value(a)?;let w=self.value(b)?;
        let rate=fps(self.document().get(a.owner()).ok_or_else(||ShimError::missing("scene"))?);
        if super::nested::vse::content_length(v,rate) != super::nested::vse::content_length(w,rate) {
            return Err(ShimError::value("Strips must be the same length"));
        }
        let (ty,other)=(v.int("type"),w.int("type"));
        if (ty==4)!=(other==4)||(ty>=8)!=(other>=8){return Err(ShimError::value("Strips were not compatible"));}
        if ty>=8 && ty!=other && super::nested::vse::input_count(ty)!=super::nested::vse::input_count(other){
            return Err(ShimError::value("Strips must have the same number of inputs"));
        }
        let ty = v.ty().to_owned();
        self.edit(|edit| {
            let fields=["name","prev","next","start","startofs","endofs","channel","blend_mode","blend_opacity"];
            let mut ab=edit.bytes(b.key)?.to_vec();
            let mut ba=edit.bytes(a.key)?.to_vec();
            let sdna=edit.file.dna().find(&ty).ok_or_else(||ShimError::missing("strip DNA"))?;
            for name in fields {
                let field=edit.file.dna().field(sdna,name).ok_or_else(||ShimError::missing(name))?;
                let range=field.offset..field.offset+field.size;
                ab[range.clone()].swap_with_slice(&mut ba[range]);
            }
            edit.bytes_mut(a.key)?.copy_from_slice(&ab);
            edit.bytes_mut(b.key)?.copy_from_slice(&ba);
            Ok(())
        })
    }

    pub fn vse_split_hard_handles(&mut self, left: Handle, right: Handle, cut: i32) -> Result<()> {
        use super::nested::vse::content_length;

        let s = self.value(left)?;
        let fps = fps(self.document().get(left.owner()).ok_or_else(|| ShimError::missing("scene"))?);
        let [left_handle, right_handle] = bounds(s, fps);
        let start = s.float("start");
        let end = start + content_length(s, fps) as f32;
        let cut = cut as f32;
        let media_rate = s.float("media_playback_rate");
        let factor = if s.int("flag") & (1 << 17) != 0 && media_rate > 0.0 {
            media_rate / fps as f32
        } else {
            1.0
        };
        let can_trim = matches!(s.int("type"), 0 | 2 | 3 | 4 | 6 | 7);
        let trim = |distance: f32| (distance * factor + 0.5).floor() as i64;
        let head = if cut >= start && cut <= end { trim(cut - start) } else { 0 };
        let tail = if cut >= start && cut <= end { trim(end - cut) } else { 0 };
        let left_start = if cut < start { cut - 1.0 } else { start };
        let right_start = if cut > end {
            start + cut - end + 1.0
        } else if cut >= start || s.int("flag") & (1 << 18) != 0 {
            cut
        } else {
            start
        };
        let old_len = s.int("len");
        let offsets = [s.int("anim_startofs"), s.int("anim_endofs")];
        self.edit(|edit| {
            for (h, new_start, len, a, b) in [
                (left, left_start, if can_trim { (old_len - tail).max(0) } else { old_len }, offsets[0], offsets[1] + tail),
                (right, right_start, if can_trim { (old_len - head).max(0) } else { old_len }, offsets[0] + head, offsets[1]),
            ] {
                edit.floats(h.key, "start", &[new_start])?;
                edit.int(h.key, "len", len)?;
                edit.int(h.key, "anim_startofs", a)?;
                edit.int(h.key, "anim_endofs", b)?;
            }
            Ok(())
        })?;
        self.vse_handles(left, [left_handle as f32, cut])?;
        self.vse_handles(right, [cut, right_handle as f32])
    }

    pub fn vse_handles(&mut self,h:Handle,[left,right]:[f32;2])->Result<()> {
        self.writable(h)?;
        let s=self.value(h)?;
        let rate=fps(self.document().get(h.owner()).ok_or_else(||ShimError::missing("scene"))?);
        let single = s.int("flag") & (1 << 18) != 0;
        let start = if single { left } else { s.float("start") };
        let end=start+super::nested::vse::content_length(s,rate) as f32;
        self.edit(|edit|{
            if single { edit.floats(h.key,"start",&[start])?; }
            edit.floats(h.key,"startofs",&[left-start])?;
            edit.floats(h.key,"endofs",&[end-right])
        })?;
        self.vse_refresh_ranges(h.owner())
    }

    pub fn vse_slide_strip(&mut self, h: Handle, x: i32, y: i32, mask: i64) -> Result<()> {
        self.vse_slide_batch(&[(h, x, y, mask)])
    }

    /// Apply translations against one timeline snapshot. Handle masks are 0 for
    /// the whole strip, 2 for left, 4 for right, and 6 for both.
    pub fn vse_slide_batch(&mut self, moves: &[(Handle, i32, i32, i64)]) -> Result<()> {
        use super::nested::vse::{animation_strip_path, content_length, name};
        let Some(&(first, ..)) = moves.first() else { return Ok(()); };
        let owner = first.owner();
        let doc = self.doc.clone();
        let scene = Key::id(owner).value(doc.blend())?;
        self.writable(first)?;
        let rate = fps(scene);
        let animated = scene.ptr("adt") != 0;
        let mut starts = Vec::new();
        let mut handles = Vec::new();
        let mut channels = Vec::new();
        let mut offsets = std::collections::HashMap::new();
        for &(strip, dx, dy, mask) in moves {
            if strip.owner() != owner {
                return Err(ShimError::value("sequencer transform must stay in one scene"));
            }
            if dx == 0 && (dy == 0 || mask != 0) {
                continue;
            }
            let row = if strip == first { self.handle_value(strip, doc.blend())? } else { self.value(strip)? };
            let input_effect = row.ptr("input1") != 0 || row.ptr("input2") != 0;
            if mask != 0 {
                if input_effect {
                    continue;
                }
                let [left, right] = bounds(row, rate);
                let l = if mask & 2 != 0 {
                    let at = left.saturating_add(dx);
                    if mask & 4 == 0 { at.min(right.saturating_sub(1)) } else { at }
                } else { left };
                let r = if mask & 4 != 0 { right.saturating_add(dx).max(l.saturating_add(1)) }
                    else { right };
                let single = l != left && row.int("flag") & (1 << 18) != 0;
                let start = if single { l as f32 } else { row.float("start") };
                let end = start + content_length(row, rate) as f32;
                if l != left || r != right {
                    if single { starts.push((strip.key,start)); }
                    handles.push((strip.key, [l as f32 - start, end - r as f32], l != left, r != right || single));
                }
                continue;
            }
            let original_channel = row.int("channel");
            let channel = (original_channel + i64::from(dy)).clamp(1, 128);
            if channel != original_channel {
                channels.push((strip.key, channel));
            }
            if dx != 0 {
                let mut push = |value: ba_blend::Value<'_>| {
                    if value.ptr("input1") == 0 && value.ptr("input2") == 0 {
                        starts.push((Key::data(owner, value.old()), value.float("start") + dx as f32));
                    }
                    if animated {
                        offsets.insert(animation_strip_path(name(value)), dx as f32);
                    }
                };
                push(row);
                if row.int("type") == 1 {
                    let mut children: Vec<_> = row.list("seqbase").collect();
                    while let Some(child) = children.pop() {
                        push(child);
                        if child.int("type") == 1 { children.extend(child.list("seqbase")); }
                    }
                }
            }
        }
        let refresh = !starts.is_empty() || !handles.is_empty();
        if !refresh && channels.is_empty() && offsets.is_empty() {
            return Ok(());
        }
        self.defer_evaluation(|engine| {
            engine.edit(|edit| {
                for (key, start) in starts { edit.floats(key, "start", &[start])?; }
                for (key, [left, right], move_left, move_right) in handles {
                    if move_left { edit.floats(key, "startofs", &[left])?; }
                    if move_right { edit.floats(key, "endofs", &[right])?; }
                }
                for (key, channel) in channels { edit.int(key, "channel", channel)?; }
                super::animation::vse_shift_curve_times(edit, scene, &offsets)
            })?;
            if refresh { engine.vse_refresh_ranges(owner)?; }
            Ok(())
        })
    }

    pub fn vse_slip_strips(&mut self, scene: Handle, selected: &[Handle], delta: f32, keyframes: bool) -> Result<()> {
        use super::nested::vse::{animation_strip_path, name};
        let whole = delta.trunc();
        let fraction = delta - whole;
        if delta == 0. { return Ok(()); }
        let doc = self.doc.clone();
        let sc = scene.key.value(doc.blend())?;
        let rate = fps(sc) as f32;
        let mut work = selected.iter().rev().map(|h| (h.key, false)).collect::<Vec<_>>();
        let mut changes = Vec::new();
        let mut offsets = std::collections::HashMap::new();
        while let Some((key, child)) = work.pop() {
            let row = key.value(doc.blend())?;
            let ty = row.int("type");
            if row.ptr("input1") != 0 || row.ptr("input2") != 0 || ty >= 8 && !child {
                continue;
            }
            if ty == 1 {
                if row.ptr("seqbase.first") == 0 { continue; }
                work.extend(row.list("seqbase").map(|s| (Key::data(scene.old(), s.old()), true)));
            }
            let audio = ty == 4;
            if whole != 0. || audio && fraction != 0. {
                self.writable(self.handle(key)?)?;
                changes.push((key, row, child, audio));
            }
            if (child || keyframes) && sc.ptr("adt") != 0 {
                let d = if audio { delta } else { whole };
                if d != 0. { offsets.insert(animation_strip_path(name(row)), d); }
            }
        }
        self.defer_evaluation(|engine| {
            engine.edit(|edit| {
                for (key, row, child, audio) in changes {
                    if audio && fraction != 0. {
                        edit.floats(key, "sound_offset", &[row.float("sound_offset") + fraction / rate])?;
                    }
                    if whole != 0. {
                        edit.floats(key, "start", &[row.float("start") + whole])?;
                        if !child {
                            edit.floats(key, "startofs", &[row.float("startofs") - whole])?;
                            edit.floats(key, "endofs", &[row.float("endofs") + whole])?;
                        }
                        let [l, r] = bounds(row, f64::from(rate));
                        let shift = if child { whole as i64 } else { 0 };
                        edit.int(key, "startdisp", i64::from(l) + shift)?;
                        edit.int(key, "enddisp", i64::from(r) + shift)?;
                    }
                }
                super::animation::vse_shift_curve_times(edit, sc, &offsets)
            })?;
            engine.vse_refresh_ranges(scene.old())
        })
    }

    pub fn vse_copy_meta_channels(&mut self, source: Handle, target: Handle, range: std::ops::RangeInclusive<i64>) -> Result<()> {
        let doc = self.doc.clone();
        let source = source.key.value(doc.blend())?;
        let target_value = target.key.value(doc.blend())?;
        let channels: std::collections::HashMap<_, _> = source.list("channels").filter(|r| range.contains(&r.int("index")))
            .map(|r| (r.int("index"), (r.string("name"), r.int("flag")))).collect();
        self.edit(|edit| {
            for r in target_value.list("channels") {
                if let Some(&(name, flag)) = channels.get(&r.int("index")) {
                    let key = Key::data(target.owner(), r.old());
                    edit.string(key, "name", name)?;
                    edit.int(key, "flag", flag)?;
                }
            }
            Ok(())
        })
    }

    pub fn vse_shift_strip_animation(&mut self, owner: Handle, moves: &[(Handle,i32)]) -> Result<()> {
        let offsets = moves.iter().filter(|(_, dx)| *dx != 0).map(|&(strip, dx)| {
            let label = super::nested::vse::name(self.value(strip)?);
            Ok((super::nested::vse::animation_strip_path(label), dx as f32))
        }).collect::<Result<std::collections::HashMap<_,_>>>()?;
        if offsets.is_empty() { return Ok(()); }
        self.edit(|edit| {
            let scene = Key::id(owner.owner()).value(edit.file)?;
            super::animation::vse_shift_curve_times(edit, scene, &offsets)
        })
    }

    pub fn vse_retiming_frames(&self,h:Handle)->Result<Vec<(i32,bool)>> {
        use super::nested::vse::{retiming_index,retiming_start,rate};
        let strip=self.value(h)?;
        let fps=strip.file().get(h.owner()).map_or(24.,fps);
        let start=retiming_start(strip,fps);
        let rate=rate(strip,fps);
        Ok(strip.array("retiming_keys").take(strip.int("retiming_keys_num").max(0) as usize)
            .map(|k|((start+retiming_index(k)/rate).round() as i32,k.int("flag")&16!=0)).collect())
    }

    pub fn vse_selected_retime_frames(&self,h:Handle)->Result<Vec<i32>> {
        Ok(self.vse_retiming_frames(h)?.into_iter().filter_map(|(frame,selected)|selected.then_some(frame)).collect())
    }

    pub fn vse_retiming_selection(&mut self,parent:Handle,clear:bool,items:&[(Handle,i32,bool)])->Result<bool> {
        let mut updates=Vec::new();
        let mut desired=std::collections::HashMap::<u64,std::collections::HashMap<i32,bool>>::new();
        for &(h,frame,selected) in items{desired.entry(h.old()).or_default().insert(frame,selected);}
        let strips=if clear{self.collection_items(parent,"strips")?}else{
            items.iter().map(|&(h,_,_)|h).collect::<HashSet<_>>().into_iter().collect()
        };
        for strip in strips {
            let data=self.value(strip)?;
            let Some(keys)=data.follow("retiming_keys")else{continue;};
            let flags=self.vse_retiming_frames(strip)?;
            for ((frame,selected),key) in flags.into_iter().zip(data.array("retiming_keys")){
                let next=desired.get(&strip.old()).and_then(|v|v.get(&frame)).copied().unwrap_or(selected&&!clear);
                if next!=selected && let Some(field)=key.field("flag") {
                    let value=((key.int("flag")&!16)|if next{16}else{0}) as u32;
                    updates.push((Key::data(strip.owner(),keys.old()),field.offset()-keys.offset(),value));
                }
            }
        }
        if updates.is_empty(){return Ok(false);}
        self.edit(|edit|{
            let endian=edit.file.header().endian;
            for (key,offset,value) in updates {
                let bytes=match endian{ba_blend::Endian::Little=>value.to_le_bytes(),ba_blend::Endian::Big=>value.to_be_bytes()};
                edit.patch_data(key,offset,&bytes)?;
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn vse_retiming_slide_limits(&self,h:Handle)->Result<[i32;2]> {
        use super::nested::vse::{retiming_index,rate};
        let strip=self.value(h)?;
        let fps=strip.file().get(h.owner()).map_or(24.,fps);
        let rate=rate(strip,fps);
        let keys=strip.array("retiming_keys").take(strip.int("retiming_keys_num").max(0) as usize).collect::<Vec<_>>();
        let mut limits=[i32::MIN,i32::MAX];
        let low=|d:f64|(d/rate).ceil() as i32;
        let high=|d:f64|(d/rate).floor() as i32;
        for (i,&k) in keys.iter().enumerate().filter(|(_,k)|k.int("flag")&16!=0){
            let pos=retiming_index(k);
            let flags=k.int("flag");
            if flags&3!=0 {
                let first=i-usize::from(flags&2!=0);
                if first==0||first+2>=keys.len(){continue;}
                let a=retiming_index(keys[first]);
                let b=retiming_index(keys[first+1]);
                let prev=retiming_index(keys[first-1]);
                let next=retiming_index(keys[first+2]);
                let min=prev-a+1.;
                let max=next-b-1.;
                let mid=keys[first].field("original_strip_frame_index").and_then(|f|f.bytes().try_into().ok()).map(f64::from_le_bytes).unwrap_or((a+b)*0.5);
                if keys[first].int("flag")&keys[first+1].int("flag")&16!=0 {
                    limits[0]=limits[0].max(low(min));
                    limits[1]=limits[1].min(high(max));
                }else{
                    let margin=(-min).min(max);
                    let [l,r]=if i==first{[-margin,mid-a]}else{[mid-b+1.,margin]};
                    limits[0]=limits[0].max(low(l));
                    limits[1]=limits[1].min(high(r));
                }
            } else {
                if i>0{limits[0]=limits[0].max(low(retiming_index(keys[i-1])-pos+1.));}
                if let Some(&n)=keys.get(i+1){limits[1]=limits[1].min(high(retiming_index(n)-pos-1.));}
            }
        }
        Ok([limits[0].min(0),limits[1].max(0)])
    }

    pub fn vse_proxy_configure(&mut self,h:Handle,sizes:i64,overwrite:bool)->Result<()> {
        self.writable(h)?;
        let s=self.value(h)?;
        let d=s.follow("data").ok_or_else(||ShimError::missing("strip data"))?;
        let key=Key::data(h.owner(),d.old());
        let proxy=d.follow("proxy").map(|p|(p.old(),p.int("build_flags")));
        let flags=(s.int("flag")&!(1<<15))|if sizes!=0 {1<<15}else{0};
        self.edit(|edit|{
            edit.int(h.key,"flag",flags)?;
            let p=if let Some((id,_))=proxy {Key::data(h.owner(),id)}
            else if sizes!=0 {
                let p=edit.add(h.owner(),"StripProxy",1)?;
                edit.ptr(key,"proxy",p.old)?;
                edit.int(p,"quality",90)?;
                p
            }else{return Ok(());};
            edit.int(p,"build_size_flags",sizes)?;
            let flags=proxy.map_or(0,|(_,flag)|flag);
            edit.int(p,"build_flags",(flags&!1)|i64::from(!overwrite))
        })
    }

    pub fn vse_replace_images(&mut self,h:Handle,directory:&str,names:&[&str],dimensions:[u32;2])->Result<()> {
        self.writable(h)?;
        if names.is_empty() {return Err(ShimError::value("no image sequence files"));}
        let s=self.value(h)?;
        let data=s.follow("data").ok_or_else(||ShimError::missing("strip data"))?;
        let mut path=directory.to_owned();
        if !path.is_empty()&&!path.ends_with('/')&&!path.ends_with('\\'){path.push('/');}
        let key=Key::data(h.owner(),data.old());
        let old=data.ptr("stripdata");
        let flags=(s.int("flag")&!(1<<18))|if names.len()==1{1<<18}else{0};
        self.edit(|edit|{
            let elements=edit.add(h.owner(),"StripElem",names.len())?;
            let dna=edit.file.dna();
            let idx=dna.find("StripElem").ok_or_else(||ShimError::missing("StripElem"))?;
            let width=dna.structure(idx).ok_or_else(||ShimError::missing("StripElem structure"))?.size;
            let start=dna.field(idx,"filename").ok_or_else(||ShimError::missing("StripElem.filename"))?.offset;
            for (i, name) in names.iter().enumerate() {
                if name.len()>=256||name.contains('\0'){return Err(ShimError::value("invalid image filename"));}
                edit.bytes_mut(elements)?[i*width+start..i*width+start+name.len()].copy_from_slice(name.as_bytes());
            }
            edit.int(elements,"orig_width",dimensions[0].into())?;
            edit.int(elements,"orig_height",dimensions[1].into())?;
            edit.ptr(key,"stripdata",elements.old)?;
            edit.string(key,"dirpath",&path)?;
            edit.int(key,"stripdata_num",names.len() as i64)?;
            edit.int(h.key,"flag",flags)?;
            edit.int(h.key,"len",names.len() as i64)?;
            edit.int(h.key,"anim_startofs",0)?;
            edit.int(h.key,"anim_endofs",0)?;
            if old!=0{edit.delete(Key::data(h.owner(),old))?;}
            Ok(())
        })
    }

    pub fn vse_reload_metadata(&mut self,h:Handle,length:i32,dimensions:[u32;2],source_fps:f32,keep:bool)->Result<()> {
        self.writable(h)?;
        let s=self.value(h)?;
        let rate=fps(self.document().get(h.owner()).ok_or_else(||ShimError::missing("scene"))?);
        let bounds=bounds(s,rate);
        let elem=s.follow("data").and_then(|d|d.follow("stripdata")).map(|v|Key::data(h.owner(),v.old()));
        let old=s.int("len");
        let trim=s.int("anim_startofs")+s.int("anim_endofs");
        let actual=(i64::from(length)-trim).max(1);
        self.edit(|edit|{
            if old!=actual {edit.int(h.key,"len",actual)?;}
            if let Some(elem)=elem {
                if dimensions[0]>0 {edit.int(elem,"orig_width",dimensions[0].into())?;}
                if dimensions[1]>0 {edit.int(elem,"orig_height",dimensions[1].into())?;}
                if source_fps>0. {edit.floats(elem,"orig_fps",&[source_fps])?;}
            }
            if source_fps>0. {edit.floats(h.key,"media_playback_rate",&[source_fps])?;}
            Ok(())
        })?;
        if keep {self.vse_handles(h,bounds.map(|x|x as f32))?;}
        Ok(())
    }

    pub fn vse_begin_channel_rename(&mut self,owner:Handle,index:i64){
        self.sequencer_rename_channel=Some((owner,index));
    }

    pub fn vse_finish_channel_rename(&mut self,name:&str)->Result<bool>{
        let Some((owner,index))=self.sequencer_rename_channel.take()else{return Ok(false);};
        let Some(h)=self.collection_items(owner,"channels")?.into_iter()
            .find(|&h|self.value(h).is_ok_and(|v|v.int("index")==index)) else{return Ok(false);};
        self.set_json(h,"name",serde_json::json!(name))?;
        Ok(true)
    }

    pub fn vse_set_movie_frame_rate(&mut self, scene: Handle, [mut num, den]: [i32; 2]) -> Result<()> {
        if num <= 0 || den <= 0 { return Ok(()); }
        let mut base = f64::from(den);
        while num > 10 && num % 10 == 0 && base >= 0.000002 {
            num /= 10;
            base *= 0.1;
        }
        let fps = num.min(i32::from(i16::MAX));
        let base = (base * f64::from(fps) / f64::from(num)) as f32;
        let raw = self.value(scene)?;
        if raw.int("r.frs_sec") == i64::from(fps) && raw.float("r.frs_sec_base") == base {
            return Ok(());
        }
        self.writable(scene)?;
        self.defer_evaluation(|engine| {
            engine.edit(|e| {
                e.int(scene.key, "r.frs_sec", i64::from(fps))?;
                e.floats(scene.key, "r.frs_sec_base", &[base])
            })?;
            engine.vse_refresh_ranges(scene.old())
        })
    }

    pub fn vse_otio_setup(&mut self,scene:Handle,[start,end]:[i32;2],fps:i32,base:f32)->Result<()>{
        self.writable(scene)?;
        self.edit(|edit|{
            edit.int(scene.key,"r.sfra",start.into())?;
            edit.int(scene.key,"r.efra",end.into())?;
            edit.int(scene.key,"r.frs_sec",fps.into())?;
            edit.floats(scene.key,"r.frs_sec_base",&[base])
        })
    }

    pub fn vse_set_view_rect(&mut self,region:Handle,prefix:&str,rect:[f32;4])->Result<()>{
        self.writable(region)?;
        self.edit_view_state(|edit|{
            for (name,v) in ["xmin","xmax","ymin","ymax"].into_iter().zip(rect) {
                edit.floats(region.key,&format!("{prefix}.{name}"),&[v])?;
            }
            Ok(())
        })
    }

    pub fn vse_view_cursor(&mut self,space:Handle,xy:[f32;2])->Result<()> {
        self.writable(space)?;
        self.edit_view_state(|edit|edit.floats(space.key,"cursor",&xy))
    }

    pub fn vse_view_overlay(&mut self,editor:Handle,rect:[f32;4])->Result<()> {
        self.writable(editor)?;
        self.edit_view_state(|edit|{
            for (name,v) in ["xmin","xmax","ymin","ymax"].into_iter().zip(rect) {
                edit.floats(editor.key,&format!("overlay_frame_rect.{name}"),&[v])?;
            }
            Ok(())
        })
    }
}
