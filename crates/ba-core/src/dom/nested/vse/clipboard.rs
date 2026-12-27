use super::*;
use crate::dom::animation::{vse_animation_prefix, vse_clipboard_curves, vse_paste_curves};
use crate::dom::authoring::{read_uint_slice, walk_pointer_offsets};
use crate::dom::editor_clipboard::IdClipboard;
use std::collections::{BTreeMap, HashMap};

struct Record {
    ty: Option<String>,
    count: usize,
    bytes: Vec<u8>,
    refs: Vec<(usize, u64)>,
}

struct StripState {
    old: u64,
    label: String,
    start: f32,
    flag: i64,
    parent: Option<u64>,
    transform: Option<(u64, f32, f32)>,
    users: Vec<u64>,
}

pub(in crate::dom) struct VseClipboard {
    rows: Vec<StripState>,
    records: BTreeMap<u64, Record>,
    ids: Option<IdClipboard>,
    active: u64,
    frame: i32,
    source_scene: u64,
    left: i32,
    animation: Option<std::sync::Arc<crate::blend_bridge::BlendSidecar>>,
}


fn collect_strips(v: Value<'_>, parent: Option<u64>, fps: f64, rows: &mut Vec<StripState>, depth: u8) -> Result<()> {
    if depth >= 64 { return Err(ShimError::range("clipboard meta strip nesting exceeds 64 levels")); }
    let transform = v.follow("data").and_then(|s| s.follow("transform")).map(|t| (t.old(), t.float("xofs"), t.float("yofs")));
    let users = id_references(v).chain(v.list("modifiers").flat_map(|m| {
        [m.ptr("modifier.mask_id"), m.ptr("node_group")].into_iter().filter(|&p| p != 0)
    })).collect();
    rows.push(StripState { old:v.old(), label:name(v).to_owned(), start:v.float("start"), flag:v.int("flag"), parent, transform, users });
    for child in v.list("seqbase") { collect_strips(child, Some(v.old()), fps, rows, depth + 1)?; }
    Ok(())
}

fn capture_records(
    e: &NativeEngine, scene: Handle, rows: &[StripState], mut dependencies: HashSet<u64>,
) -> Result<(BTreeMap<u64, Record>, Option<IdClipboard>)> {
    let file = e.document();
    let width = file.header().pointer_size;
    let owner = scene.old();
    let strip_ids: HashSet<_> = rows.iter().map(|s| s.old).collect();
    let mut queue: Vec<_> = rows.iter().map(|s| (s.old,false)).collect();
    let mut records = BTreeMap::new();
    while let Some((old,is_array)) = queue.pop() {
        if records.contains_key(&old) { continue; }
        let Some(meta) = file.local_block_meta(owner,old) else {
            if old != owner && file.id_block_meta(old).is_some() { dependencies.insert(old); }
            continue;
        };
        let Some(bytes) = file.local_payload(owner,old) else { continue };
        let ty = if meta.sdna != 0 { file.dna().structure(meta.sdna).map(|s| s.name.clone()) } else {None};
        if ty.as_deref().is_some_and(|ty| file.dna().vse_rna_type(ty) == "Strip") && !strip_ids.contains(&old) { continue; }
        if ty.as_deref().is_some_and(|ty| matches!(ty,"Editing" | "MetaStack")) { continue; }
        let mut refs = Vec::new();
        let mut scan = |at, array| {
            if let Some(p) = bytes.get(at..at+width) {
                let target = read_uint_slice(file.header().endian,p);
                if target != 0 { refs.push((at,target)); queue.push((target,array)); }
            }
        };
        if ty.is_some() { walk_pointer_offsets(file.dna(),meta.sdna,meta.count,width,scan); }
        else if is_array { for at in (0..bytes.len()).step_by(width) { scan(at,false); } }
        records.insert(old,Record {ty,count:meta.count,bytes:bytes.to_vec(),refs});
    }
    let mut ids: Vec<_> = dependencies.into_iter().map(|old| e.handle(Key::id(old))).collect::<Result<_>>()?;
    ids.sort_by_key(|h| h.old());
    let deps = (!ids.is_empty()).then(|| IdClipboard::copy(e,&ids)).transpose()?;
    Ok((records,deps))
}



impl NativeEngine {
    pub fn vse_copy_clipboard(&mut self, scene: Handle, editor: Handle) -> Result<bool> {
        let root = self.vse_current_parent(editor)?;
        let scene_raw = self.value(scene)?;
        let rate = fps(scene_raw);
        let active = self.value(editor)?.ptr("act_strip");
        let frame = scene_raw.int("r.cfra") as i32;
        let list = self.value(root)?.list("seqbase").collect::<Vec<_>>();
        let mut selected = list.iter().filter(|s| s.int("flag") & 1 != 0).map(|s| s.old()).collect::<HashSet<_>>();
        if selected.is_empty() { return Ok(false); }
        loop {
            let before = selected.len();
            for s in &list {
                let inputs = [s.ptr("input1"),s.ptr("input2")];
                if selected.contains(&s.old()) || inputs.iter().any(|id| selected.contains(id)) {
                    selected.insert(s.old());
                    selected.extend(inputs.into_iter().filter(|&id| id != 0));
                }
            }
            if before == selected.len() { break; }
        }
        let mut rows = Vec::new();
        let mut left = i32::MAX;
        for s in list.into_iter().filter(|s| selected.contains(&s.old())) {
            left = left.min(bounds(s, rate)[0]);
            collect_strips(s,None,rate,&mut rows,0)?;
        }
        let mut dependencies = HashSet::new();
        let prefixes = rows.iter().map(|row| vse_animation_prefix(&row.label)).collect();
        let curves = vse_clipboard_curves(scene_raw, &prefixes)?;
        for (curve, _) in &curves {
            if let Some(driver) = curve.follow("driver") {
                for variable in driver.list("variables") {
                    if let Some(targets) = variable.field("targets") {
                        for target in (0..8).filter_map(|i| targets.at(i)) {
                            let id = target.ptr("id");
                            if id != scene.old() && scene_raw.file().id_block_meta(id).is_some() {
                                dependencies.insert(id);
                            }
                        }
                    }
                }
            }
        }
        let animation = (!curves.is_empty()).then(|| self.doc.file.clone());
        let (records,ids) = capture_records(self,scene,&rows,dependencies)?;
        self.edit(|e| {
            for row in rows.iter().filter(|row| row.parent.is_none() && row.flag & 1 == 0) {
                e.int(Key::data(scene.old(),row.old),"flag",row.flag | 1)?;
            }
            Ok(())
        })?;
        self.editor_clipboard.sequencer = Some(std::sync::Arc::new(VseClipboard {rows,records,ids,active,frame,source_scene:scene.old(),left,animation}));
        Ok(true)
    }

    pub fn vse_paste_clipboard(&mut self, scene: Handle, editor: Handle, keep_offset: bool, preview: Option<Option<[f32; 2]>>) -> Result<Vec<Handle>> {
        let clip = self.editor_clipboard.sequencer.clone().ok_or_else(|| ShimError::value("No data to paste"))?;
        let root = self.vse_current_parent(editor)?;
        self.writable(root)?;
        let scene_raw = self.value(scene)?;
        let shift = (scene_raw.int("r.cfra") as i32).checked_sub(if keep_offset || preview.is_some() {clip.frame} else {clip.left})
            .ok_or_else(|| ShimError::range("sequencer paste frame offset"))?;
        let mut used: HashSet<String> = tree(self.value(editor)?).into_iter().map(|(_,v)| name(v).to_owned()).collect();
        let mut selections = Vec::new();
        for v in self.value(root)?.list("seqbase") {
            if v.int("flag") & 7 != 0 { selections.push((v.old(), v.int("flag") & !7)); }
        }
        let ids = clip.ids.as_ref().map(|d| d.paste(self,true)).transpose()?.unwrap_or_default();
        let header = self.document().header();
        let width = header.pointer_size;
        let owner = scene.old();
        let preview_origins: Vec<_> = if preview.flatten().is_some() { clip.rows.iter().filter(|s| s.parent.is_none()).filter_map(|s| s.transform).collect() } else {Vec::new()};
        let mean = [preview_origins.iter().map(|(_,x,_)| *x as i32).sum::<i32>(),preview_origins.iter().map(|(_,_,y)| *y as i32).sum::<i32>()]
            .map(|v| (v / preview_origins.len().max(1) as i32) as f32);
        let pasted = self.edit(|e| {
            let mut remap = HashMap::with_capacity(clip.records.len());
            let mut pasted = Vec::new();
            let mut curves = HashMap::new();
            for (&old,r) in &clip.records {
                let key = if let Some(ty) = &r.ty {
                    let key = e.add(owner,ty,r.count)?;
                    e.bytes_mut(key)?.copy_from_slice(&r.bytes);
                    key
                } else { e.raw(owner,&r.bytes)? };
                remap.insert(old,key);
            }
            for (&old,r) in &clip.records {
                let bytes = e.bytes_mut(remap[&old])?;
                for &(at,previous) in &r.refs {
                    let address = remap.get(&previous).map(|h| h.old)
                        .or_else(|| ids.get(&previous).map(|h| h.old()))
                        .unwrap_or_else(|| if previous == clip.source_scene {owner} else {0});
                    bytes[at..at+width].copy_from_slice(&address.to_le_bytes()[..width]);
                }
            }
            for (old,flag) in selections.iter().copied() { e.int(Key::data(owner,old),"flag",flag)?; }
            for row in &clip.rows {
                let k = remap[&row.old];
                let label = unique_name(&row.label,&used.iter().map(String::as_str).collect())?;
                if clip.animation.is_some() {
                    curves.insert(vse_animation_prefix(&row.label), vse_animation_prefix(&label));
                }
                used.insert(label.clone());
                e.string(k,"name",&format!("SQ{label}"))?;
                e.floats(k,"start",&[row.start+shift as f32])?;
                e.int(k,"flag",if row.parent.is_none() { row.flag | 1 } else { row.flag })?;
                if row.parent.is_none() {
                    for field in ["next","prev"] { e.ptr(k,field,0)?; }
                    e.push(root.key,"seqbase",k)?;
                    pasted.push(k);
                    if clip.active == row.old { e.ptr(editor.key,"act_strip",k.old)?; }
                    if let Some([x,y]) = preview.flatten() && let Some((old, xofs, yofs)) = row.transform {
                        let v = remap[&old];
                        e.floats(v,"xofs",&[x - mean[0] + xofs])?;
                        e.floats(v,"yofs",&[y - mean[1] + yofs])?;
                    }
                }
                for old in &row.users {
                    if let Some(id) = ids.get(old) { adjust_user(e,id.old(),1)?; }
                }
            }
            if let Some(source) = &clip.animation {
                let source = source.blend().get(clip.source_scene).ok_or_else(|| ShimError::missing("clipboard animation scene"))?;
                let destination = Key::id(owner).value(e.file)?;
                vse_paste_curves(e, source, destination, shift as f32, &curves, &ids)?;
            }
            Ok(pasted)
        })?;
        self.vse_refresh_ranges(owner)?;
        pasted.into_iter().map(|key| self.handle(key)).collect()
    }
}
