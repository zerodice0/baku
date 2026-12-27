use super::{IdClipboard, Key, NativeEngine, Result, ShimError};
use crate::dom::{Edit, Handle, authoring::{read_uint_slice, walk_pointer_offsets, write_uint_slice}};
use ba_blend::{Blend, BlockMeta, Dna, Value};
use std::{collections::HashMap, sync::Arc};

const FIELDS: &[&str] = &[
    "flag", "r", "g", "b", "a", "specr", "specg", "specb", "spec", "roughness", "metallic",
    "index", "line_col", "line_priority", "vcol_alpha", "alpha_threshold", "refract_depth",
    "blend_method", "blend_shadow", "blend_flag", "lineart",
];

fn layout_matches(source: &Dna, ty: usize, target: &Dna) -> Result<String> {
    let from = source.structure(ty).ok_or_else(|| ShimError::invalid("missing clipboard SDNA type"))?;
    let compatible = target.find(&from.name).and_then(|sdna| target.structure(sdna)).is_some_and(|to| {
        from.size == to.size && from.fields.len() == to.fields.len() && from.fields.iter().zip(&to.fields).all(|(a,b)| {
            a.offset == b.offset && a.size == b.size && a.pointer == b.pointer
                && source.field_name(a) == target.field_name(b) && source.type_name(a.ty) == target.type_name(b.ty)
        })
    });
    if !compatible { return Err(ShimError::unsupported(format!("clipboard has incompatible {} data", from.name))); }
    Ok(from.name.clone())
}

struct OwnedTree<'a> {
    records: HashMap<u64, (BlockMeta, &'a [u8])>,
    ordered: Vec<(u64, bool)>,
}

fn owned_tree<'a>(file: &'a Blend<'a>, owner: u64, root: u64, keep: u64) -> OwnedTree<'a> {
    let records: HashMap<_, _> = file.owned_data(owner).filter(|(meta, _)| meta.old != 0 && meta.old != keep)
        .map(|(meta, bytes)| (meta.old,(meta,bytes))).collect();
    let h = file.header();
    let mut visited = HashMap::new();
    let mut ordered = Vec::new();
    let mut pending = vec![(root, false)];
    while let Some((address, indirect)) = pending.pop() {
        let Some(&(meta, bytes)) = records.get(&address) else { continue; };
        let raw_array = meta.sdna == 0 && indirect;
        match visited.entry(address) {
            std::collections::hash_map::Entry::Vacant(entry) => { entry.insert(ordered.len()); ordered.push((address, raw_array)); }
            std::collections::hash_map::Entry::Occupied(entry) => {
                if !raw_array || ordered[*entry.get()].1 { continue; }
                ordered[*entry.get()].1 = true;
            }
        }
        if raw_array {
            pending.extend(bytes.chunks_exact(h.pointer_size).map(|b| (read_uint_slice(h.endian,b),false)));
        } else if meta.sdna != 0 {
            walk_pointer_offsets(file.dna(), meta.sdna, meta.count, h.pointer_size, |off, indirect| {
                if let Some(bytes) = bytes.get(off..off+h.pointer_size) {
                    pending.push((read_uint_slice(h.endian,bytes),indirect));
                }
            });
        }
    }
    OwnedTree { records, ordered }
}

fn local_id_by_name(source: &Blend<'_>, target: &Blend<'_>, address: u64) -> u64 {
    let Some(source) = source.get(address) else { return 0; };
    let full = if source.ty() == "ID" { source.string("name") } else { source.string("id.name") };
    let Some((code, name)) = full.split_at_checked(2) else { return 0; };
    // Blender links clipboard data to existing images, groups, texts and objects by name.
    if !matches!(code, "MA" | "NT" | "IM" | "TX" | "OB") { return 0; }
    target.ids(code).find(|id| id.id_name() == name).map_or(0, |id| id.old())
}

fn transplant_tree(edit: &mut Edit<'_>, source: Value<'_>, target: Key, keep_animation: u64) -> Result<u64> {
    let Some(tree) = source.follow("nodetree") else { return Ok(0); };
    let file = source.file();
    let dest = edit.file;
    let h = file.header();
    if h.pointer_size != dest.header().pointer_size || h.endian != dest.header().endian {
        return Err(ShimError::unsupported("clipboard has incompatible pointer encoding"));
    }
    let owned = owned_tree(file, source.old(), tree.old(), tree.ptr("adt"));
    let mut map = HashMap::with_capacity(owned.ordered.len());
    let mut types = HashMap::new();
    for &(old, _) in &owned.ordered {
        let (meta, data) = owned.records[&old];
        let new = if meta.sdna == 0 {
            edit.raw(target.old, data)?
        } else {
            if let std::collections::hash_map::Entry::Vacant(entry) = types.entry(meta.sdna) {
                entry.insert(layout_matches(file.dna(), meta.sdna, dest.dna())?);
            }
            let key = edit.add(target.old, &types[&meta.sdna], meta.count)?;
            let bytes = edit.bytes_mut(key)?;
            if bytes.len() != data.len() { return Err(ShimError::invalid("incorrect clipboard block size")); }
            bytes.copy_from_slice(data);
            key
        };
        map.insert(old, new);
    }
    let root = *map.get(&tree.old()).ok_or_else(|| ShimError::missing("material clipboard node tree"))?;
    let mut ids = HashMap::new();
    for &(old, raw_array) in &owned.ordered {
        let meta = owned.records[&old].0;
        if meta.sdna == 0 && !raw_array { continue; }
        let payload = edit.bytes_mut(map[&old])?;
        let mut replace = |ptr: &mut [u8]| -> Result<()> {
            let old = read_uint_slice(h.endian, ptr);
            if old != 0 {
                let new = map.get(&old).map(|key| key.old).unwrap_or_else(|| {
                    *ids.entry(old).or_insert_with(|| local_id_by_name(file, dest, old))
                });
                write_uint_slice(h.endian, ptr, new)?;
            }
            Ok(())
        };
        if raw_array {
            for ptr in payload.chunks_exact_mut(h.pointer_size) { replace(ptr)?; }
        } else {
            let mut result = Ok(());
            walk_pointer_offsets(file.dna(), meta.sdna, meta.count, h.pointer_size, |off, _| {
                if result.is_ok() {
                    result = payload.get_mut(off..off+h.pointer_size)
                        .ok_or_else(|| ShimError::invalid("pointer outside clipboard block")).and_then(&mut replace);
                }
            });
            result?;
        }
    }
    edit.ptr(root, "owner_id", target.old)?;
    edit.ptr(root, "adt", keep_animation)?;
    Ok(root.old)
}

impl NativeEngine {
    pub fn editor_has_material_clipboard(&self) -> bool {
        self.editor_clipboard.materials.is_some()
    }

    pub fn editor_copy_material(&mut self, material: Handle) -> Result<bool> {
        let value = self.value(material)?;
        if value.ty() != "Material" { return Err(ShimError::value("expected a Material")); }
        if value.ptr("id.lib") != 0 { return Ok(false); }
        self.editor_clipboard.materials = Some(Arc::new(IdClipboard::copy(self, &[material])?));
        Ok(true)
    }

    pub fn editor_paste_material(&mut self, target: Handle) -> Result<()> {
        self.writable(target)?;
        let clipboard = self.editor_clipboard.materials.clone().ok_or_else(|| ShimError::value("Internal clipboard is empty"))?;
        let from = Blend::parse(&clipboard.bytes)?;
        let root = &clipboard.roots[0];
        let source = from.ids("MA").find(|id| id.id_name() == root.name)
            .ok_or_else(|| ShimError::missing("clipboard Material"))?;
        let to = self.value(target)?;
        if to.ty() != "Material" { return Err(ShimError::value("expected a Material")); }
        let old_tree = to.follow("nodetree");
        let adt = old_tree.filter(|_| source.ptr("nodetree") != 0).map_or(0, |tree| tree.ptr("adt"));
        let pending = old_tree.map(|tree| owned_tree(self.document(), target.old(), tree.old(), adt).ordered);
        self.edit(|edit| {
            let h = edit.file.header();
            if h.endian != from.header().endian { return Err(ShimError::unsupported("clipboard material byte order")); }
            let bytes = from.id_payload(source.old()).ok_or_else(|| ShimError::missing("material clipboard payload"))?;
            let sdna = from.dna().find("Material").ok_or_else(|| ShimError::missing("material clipboard SDNA"))?;
            for &name in FIELDS {
                let Some(f) = from.dna().field(sdna,name) else { continue; };
                let out = edit.field(target.key,name)?;
                if out.len() != f.size { return Err(ShimError::unsupported(format!("clipboard field {name} has a different layout"))); }
                out.copy_from_slice(&bytes[f.offset..f.offset+f.size]);
            }
            let tree = transplant_tree(edit, source, target.key, adt)?;
            edit.ptr(target.key,"nodetree",tree)?;
            for &(old, _) in pending.iter().flatten() { edit.delete(Key::data(target.old(),old))?; }
            Ok(())
        })
    }
}
