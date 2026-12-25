use super::*;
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
    range: [i32; 2],
    channel: i32,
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
    animated_strip: Option<String>,
}

fn parent(e: &NativeEngine, editor: Handle) -> Result<Handle> {
    Ok(e.collection_items(editor, "meta_stack")?.last().copied().unwrap_or(editor))
}

fn collect_strips(v: Value<'_>, parent: Option<u64>, fps: f64, rows: &mut Vec<StripState>, depth: u8) -> Result<()> {
    if depth >= 64 { return Err(ShimError::range("clipboard meta strip nesting exceeds 64 levels")); }
    let transform = v.follow("data").and_then(|s| s.follow("transform")).map(|t| (t.old(), t.float("xofs"), t.float("yofs")));
    let users = id_references(v).chain(v.list("modifiers").flat_map(|m| {
        [m.ptr("modifier.mask_id"), m.ptr("node_group")].into_iter().filter(|&p| p != 0)
    })).collect();
    rows.push(StripState { old:v.old(), label:name(v).to_owned(), start:v.float("start"), range:bounds(v,fps), channel:v.int("machine") as i32, flag:v.int("flag"), parent, transform, users });
    for child in v.list("seqbase") { collect_strips(child, Some(v.old()), fps, rows, depth + 1)?; }
    Ok(())
}

fn capture_records(e: &NativeEngine, scene: Handle, rows: &[StripState]) -> Result<(BTreeMap<u64, Record>, Option<IdClipboard>)> {
    let file = e.document();
    let width = file.header().pointer_size;
    let owner = scene.old();
    let strip_ids: HashSet<_> = rows.iter().map(|s| s.old).collect();
    let mut queue: Vec<_> = rows.iter().map(|s| (s.old,false)).collect();
    let mut records = BTreeMap::new();
    let mut dependencies = HashSet::new();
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

fn animated_strip(scene: Value<'_>, strips: &[StripState]) -> Option<String> {
    let adt = scene.follow("adt")?;
    let labels: HashSet<_> = strips.iter().map(|strip| strip.label.as_str()).collect();
    let find = |curve: Value<'_>| {
        let path = curve.string("rna_path");
        let literal = ["sequence_editor.strips_all[", "sequence_editor.sequences_all["]
            .into_iter().find_map(|prefix| path.strip_prefix(prefix))?;
        let mut strings = serde_json::Deserializer::from_str(literal).into_iter::<String>();
        let name = strings.next()?.ok()?;
        (literal.get(strings.byte_offset()..)?.starts_with(']') && labels.contains(name.as_str()))
            .then_some(name)
    };
    if let Some(name) = adt.list("drivers").find_map(find) {
        return Some(name);
    }
    let action = adt.follow("action")?;
    let slot = adt.int("slot_handle");
    action.list("curves").chain(action
        .pointers("strip_keyframe_data_array")
        .filter_map(|ptr| action.get(ptr))
        .flat_map(|strip| strip.pointers("channelbag_array"))
        .filter_map(|ptr| action.get(ptr))
        .filter(|bag| bag.int("slot_handle") == slot)
        .flat_map(|bag| bag.pointers("fcurve_array"))
        .filter_map(|ptr| action.get(ptr)))
        .find_map(find)
}

fn overlaps(a: [i32; 2], b: [i32; 2]) -> bool { a[0] < b[1] && b[0] < a[1] }

impl NativeEngine {
    pub fn vse_copy_clipboard(&mut self, scene: Handle, editor: Handle) -> Result<bool> {
        let root = parent(self,editor)?;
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
        let animated_strip = animated_strip(scene_raw, &rows);
        let (records,ids) = capture_records(self,scene,&rows)?;
        self.edit(|e| {
            for row in rows.iter().filter(|row| row.parent.is_none() && row.flag & 1 == 0) {
                e.int(Key::data(scene.old(),row.old),"flag",row.flag | 1)?;
            }
            Ok(())
        })?;
        self.editor_clipboard.sequencer = Some(std::sync::Arc::new(VseClipboard {rows,records,ids,active,frame,source_scene:scene.old(),left,animated_strip}));
        Ok(true)
    }

    pub fn vse_paste_clipboard(&mut self, scene: Handle, editor: Handle, keep_offset: bool, preview: Option<Option<[f32; 2]>>) -> Result<()> {
        let clip = self.editor_clipboard.sequencer.clone().ok_or_else(|| ShimError::value("No data to paste"))?;
        if let Some(name) = &clip.animated_strip {
            return Err(ShimError::unsupported(format!(
                "cannot paste sequencer strip {name:?}: sequencer clipboard does not transfer F-Curves or drivers"
            )));
        }
        let root = parent(self,editor)?;
        self.writable(root)?;
        let scene_raw = self.value(scene)?;
        let shift = (scene_raw.int("r.cfra") as i32).checked_sub(if keep_offset || preview.is_some() {clip.frame} else {clip.left})
            .ok_or_else(|| ShimError::range("sequencer paste frame offset"))?;
        let rate = fps(scene_raw);
        let mut used: HashSet<String> = tree(self.value(editor)?).into_iter().map(|(_,v)| name(v).to_owned()).collect();
        let mut occupied = Vec::new();
        let mut selections = Vec::new();
        for v in self.value(root)?.list("seqbase") {
            occupied.push((v.int("machine") as i32,bounds(v,rate)));
            if v.int("flag") & 7 != 0 { selections.push((v.old(), v.int("flag") & !7)); }
        }
        let ids = clip.ids.as_ref().map(|d| d.paste(self,true)).transpose()?.unwrap_or_default();
        let header = self.document().header();
        let width = header.pointer_size;
        let owner = scene.old();
        let preview_origins: Vec<_> = if preview.flatten().is_some() { clip.rows.iter().filter(|s| s.parent.is_none()).filter_map(|s| s.transform).collect() } else {Vec::new()};
        let mean = [preview_origins.iter().map(|(_,x,_)| *x as i32).sum::<i32>(),preview_origins.iter().map(|(_,_,y)| *y as i32).sum::<i32>()]
            .map(|v| (v / preview_origins.len().max(1) as i32) as f32);
        self.edit(|e| {
            let mut remap = HashMap::with_capacity(clip.records.len());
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
                used.insert(label.clone());
                e.string(k,"name",&format!("SQ{label}"))?;
                e.floats(k,"start",&[row.start+shift as f32])?;
                e.int(k,"flag",row.flag | 1)?;
                if row.parent.is_none() {
                    let range = [row.range[0].saturating_add(shift), row.range[1].saturating_add(shift)];
                    let mut channel = row.channel;
                    while occupied.iter().any(|&(c,r)| c == channel && overlaps(r,range)) { channel += 1; }
                    if !(1..=MAX_CHANNEL).contains(&channel) { return Err(ShimError::range("no free sequencer channel for pasted strip")); }
                    e.int(k,"machine",channel.into())?;
                    occupied.push((channel,range));
                    for field in ["next","prev"] { e.ptr(k,field,0)?; }
                    e.push(root.key,"seqbase",k)?;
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
            Ok(())
        })
    }
}
