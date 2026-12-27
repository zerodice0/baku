use super::*;
use ba_blend::grease_pencil as gp;
use ba_core::dom::Kind;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(in crate::native_script_ops::ops) struct Channel {
    pub handle: Handle,
    pub parent: Option<Handle>,
    pub depth: usize,
}

fn grease_rows(e: &NativeEngine, id: Handle, group: ba_blend::Value<'_>, parent: Handle, depth: usize, filter: &SheetFilter, visible: bool, rows: &mut Vec<Channel>) -> Rna<()> {
    let children: Vec<_> = group.list("children").collect();
    for raw in children.into_iter().rev() {
        let handle = e.gp_owned(id, raw.old())?;
        match raw.ty() {
            gp::LAYER if raw.int("frames_storage.size") > 0 && filter.name_matches(raw.string("base.name")) => {
                rows.push(Channel { handle, parent: Some(parent), depth });
            }
            gp::GROUP => {
                let start = rows.len();
                let matched = filter.name_matches(raw.string("base.name"));
                if matched { rows.push(Channel { handle, parent: Some(parent), depth }); }
                grease_rows(e, id, raw, if matched { handle } else { parent }, depth + usize::from(matched), filter, visible, rows)?;
                if matched && rows.len() == start + 1 && !filter.has_search() { rows.pop(); }
                else if matched && visible && raw.int("base.flag") & 64 == 0 { rows.truncate(start + 1); }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(in crate::native_script_ops::ops) fn channels(e: &NativeEngine, t: &Targets, space: Handle, filter: &SheetFilter, visible: bool, depth: usize) -> Rna<Vec<Channel>> {
    let mut rows = Vec::new();
    let mode = e.value(space)?.int("mode");
    if mode == 4 {
        for id in e.items(Kind::Mask) {
            let raw = e.value(id)?;
            if raw.int("id.us") - i64::from(raw.int("id.flag") & 512 != 0) < 1 { continue; }
            let mut layers = raw.list("masklayers").peekable();
            if layers.peek().is_none() { continue; }
            rows.push(Channel { handle: id, parent: None, depth });
            if visible && raw.int("flag") & 16 == 0 { continue; }
            for layer in layers {
                rows.push(Channel { handle: e.gp_owned(id, layer.old())?, parent: Some(id), depth: depth + 1 });
            }
        }
        return Ok(rows);
    }
    if !matches!(mode, 2 | 3) || filter.hides("GreasePencil") { return Ok(rows); }
    let view_layer = t.member("view_layer").map_or_else(|| e.view_layer(), Ok)?;
    let mut seen = HashSet::new();
    for object in super::super::animation_editor::animation_objects(e, t, space, view_layer, filter, false)? {
        let Some(id) = e.ptr(object, "data")? else { continue; };
        let raw = e.value(id)?;
        let Some(root) = raw.follow("root_group_ptr").filter(|_| raw.ty() == "GreasePencil") else { continue; };
        if !seen.insert((if mode == 3 { Some(object) } else { None }, id)) { continue; }
        let start = rows.len();
        let object_row = mode == 3;
        if object_row { rows.push(Channel { handle: object, parent: None, depth }); }
        rows.push(Channel { handle: id, parent: object_row.then_some(object), depth: depth + usize::from(object_row) });
        let prefix = rows.len();
        grease_rows(e, id, root, id, depth + usize::from(object_row) + 1, filter, visible, &mut rows)?;
        if rows.len() == prefix { rows.truncate(start); }
        else if visible && object_row && e.value(object)?.int("nlaflag") & (1 << 10) != 0 { rows.truncate(start + 1); }
        else if visible && raw.int("flag") & 1 == 0 { rows.truncate(prefix); }
    }
    if mode == 3 && filter.bits & 1 == 0 {
        for id in e.items(Kind::Annotation) {
            let raw = e.value(id)?;
            let layers: Vec<_> = raw.list("layers")
                .filter(|layer| layer.ptr("frames.first") != 0 && filter.name_matches(layer.string("info"))).collect();
            if layers.is_empty() { continue; }
            rows.push(Channel { handle: id, parent: None, depth });
            if visible && raw.int("flag") & 4 == 0 { continue; }
            for layer in layers.into_iter().rev() {
                rows.push(Channel { handle: e.gp_owned(id, layer.old())?, parent: Some(id), depth: depth + 1 });
            }
        }
    }
    Ok(rows)
}

pub(in crate::native_script_ops::ops) fn only_discrete(e: &NativeEngine, space: Handle) -> Rna<bool> {
    Ok(matches!(e.value(space)?.int("mode"), 2 | 4))
}

pub(super) fn is_layer(raw: ba_blend::Value<'_>) -> bool {
    matches!(raw.ty(), gp::LAYER | "bGPDlayer" | "MaskLayer")
}

pub(in crate::native_script_ops::ops) fn for_frames(raw: ba_blend::Value<'_>, mut f: impl FnMut(i32, bool, u8)) {
    match raw.ty() {
        gp::LAYER => {
            for frame in gp::frames(raw).filter(|f| f.index >= 0) { f(frame.number, frame.flag & 1 != 0, frame.kind); }
        }
        "bGPDlayer" => {
            for frame in raw.list("frames") { f(frame.int("framenum") as i32, frame.int("flag") & 2 != 0, frame.int("key_type") as u8); }
        }
        "MaskLayer" => {
            for shape in raw.list("splines_shapes") { f(shape.int("frame") as i32, shape.int("flag") & 1 != 0, 0); }
        }
        _ => {}
    }
}

fn layer_editable(e: &NativeEngine, h: Handle) -> Rna<bool> {
    let r = e.value(h)?;
    Ok(r.file().get(h.owner()).is_none_or(|id| id.ptr("id.lib") == 0) && match r.ty() {
        gp::LAYER => e.gp_layer_editable(h)?,
        "bGPDlayer" => r.int("flag") & 3 == 0,
        "MaskLayer" => r.int("restrictflag") & 3 == 0 && r.int("flag") & 16 == 0,
        _ => false,
    })
}

pub(in crate::native_script_ops::ops) fn layers(e: &NativeEngine, t: &Targets, space: Handle, edit: bool) -> Rna<Vec<Handle>> {
    let filter = SheetFilter::new(e, t, space)?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in channels(e, t, space, &filter, edit, 0)? {
        if is_layer(e.value(row.handle)?) && seen.insert(row.handle) && (!edit || layer_editable(e, row.handle)?) { out.push(row.handle); }
    }
    Ok(out)
}

pub(in crate::native_script_ops::ops) fn row_pixels(e: &NativeEngine, t: &Targets, space: Handle, y: &ViewAxis) -> Rna<HashMap<Handle, Vec<f32>>> {
    let filter = SheetFilter::new(e, t, space)?;
    let full = channels(e, t, space, &filter, false, 0)?;
    if full.is_empty() { return Ok(HashMap::new()); }
    let visible = super::channels::rows(e, t, SPACE_ACTION, space, true)?;
    let top = -23. * (y.view(1.) - y.view(0.)) - 2.;
    let pixels: HashMap<_, _> = visible.into_iter().map(|r| ((r.handle, r.parent), y.pixel(top - (r.index as f32 + 0.5) * 18.))).collect();
    let mut out = HashMap::<_, Vec<_>>::new();
    let mut parents = Vec::new();
    for row in full {
        parents.truncate(row.depth);
        let pixel = pixels.get(&(row.handle, row.parent)).copied();
        if is_layer(e.value(row.handle)?) {
            out.entry(row.handle).or_default().extend(pixels.get(&(space, None)).copied().into_iter()
                .chain(parents.iter().copied().flatten()).chain(pixel));
        }
        parents.push(pixel);
    }
    Ok(out)
}

pub(in crate::native_script_ops::ops) fn region_select(e: &mut NativeEngine, t: &Targets, space: Handle, y: &ViewAxis, mode: &str, hit: impl Fn(i32, f32) -> bool) -> Rna<()> {
    for (layer, rows) in row_pixels(e, t, space, y)? {
        e.editor_discrete_select(layer, |frame, _, _| {
            if rows.iter().any(|&py| hit(frame, py)) { Some(mode != "SUB") }
            else { (mode == "SET").then_some(false) }
        })?;
    }
    Ok(())
}
