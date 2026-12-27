//! Removing an object with what points at it.

use crate::dom::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};
use std::collections::HashSet;

/// The offsets in one struct of the pointers that hold `target`. An ID's place in its list
/// (`ID.next`, `ID.prev`) is not a use of its neighbour.
#[allow(clippy::too_many_arguments)]
fn pointer_offsets(
    dna: &ba_blend::Dna,
    endian: ba_blend::Endian,
    pointer_size: usize,
    bytes: &[u8],
    sdna: usize,
    base: usize,
    target: u64,
    depth: usize,
    out: &mut Vec<usize>,
) {
    if depth > 24 {
        return;
    }
    let Some(structure) = dna.structure(sdna) else {
        return;
    };
    let in_id = structure.name == "ID";
    for field in &structure.fields {
        if field.pointer {
            if in_id && matches!(dna.member_name(field.name), "*next" | "*prev") {
                continue;
            }
            for index in 0..field.count {
                let at = field.offset + index * pointer_size;
                let Some(raw) = bytes.get(at..at + pointer_size) else {
                    break;
                };
                let pointer = match raw.try_into() {
                    Ok(raw) if pointer_size == 4 => u64::from(endian.u32(raw)),
                    _ => match raw.try_into() {
                        Ok(raw) => endian.u64(raw),
                        Err(_) => break,
                    },
                };
                if pointer == target {
                    out.push(base + at);
                }
            }
            continue;
        }
        let Some(child) = dna.find(dna.type_name(field.ty)) else {
            continue;
        };
        let size = dna.structure(child).map_or(0, |child| child.size);
        if size == 0 {
            continue;
        }
        for index in 0..field.count {
            let at = field.offset + index * size;
            let Some(slice) = bytes.get(at..at + size) else {
                break;
            };
            pointer_offsets(
                dna,
                endian,
                pointer_size,
                slice,
                child,
                base + at,
                target,
                depth + 1,
                out,
            );
        }
    }
}

/// Clears every pointer to the data-block at `target` outside that data-block and the
/// records in `skip`, which are already gone. Returns how many were cleared.
pub(in crate::dom) fn clear_pointers(e: &mut Edit<'_>, target: u64, skip: &HashSet<(u64, u64)>) -> Result<usize> {
    rewrite_pointers(e, target, 0, |owner, block, _| !skip.contains(&(owner, block)))
}

pub(super) fn rewrite_pointers(
    e: &mut Edit<'_>,
    target: u64,
    replacement: u64,
    include: impl Fn(u64, u64, &str) -> bool,
) -> Result<usize> {
    let file = e.file;
    rewrite_pointers_from(e, target, replacement, file.pointer_blocks(target), include)
}

pub(super) fn rewrite_pointers_from(
    e: &mut Edit<'_>,
    target: u64,
    replacement: u64,
    refs: impl Iterator<Item = ba_blend::codec::PointerBlock>,
    include: impl Fn(u64, u64, &str) -> bool,
) -> Result<usize> {
    let header = e.file.header();
    let found = pointer_uses_from(e, target, refs, include);
    let mut rewritten = 0;
    for (key, offsets) in found {
        let bytes = e.bytes_mut(key)?;
        for at in offsets {
            let pointer = bytes.get_mut(at..at + header.pointer_size)
                .ok_or_else(|| ShimError::range("pointer outside its block"))?;
            super::super::authoring::write_uint_slice(header.endian, pointer, replacement)?;
            rewritten += 1;
        }
    }
    Ok(rewritten)
}

pub(super) fn pointer_uses(
    e: &Edit<'_>,
    target: u64,
    include: impl Fn(u64,u64,&str) -> bool,
) -> Vec<(Key,Vec<usize>)> {
    pointer_uses_from(e, target, e.file.pointer_blocks(target), include)
}

fn pointer_uses_from(
    e: &Edit<'_>,
    target: u64,
    refs: impl Iterator<Item = ba_blend::codec::PointerBlock>,
    include: impl Fn(u64, u64, &str) -> bool,
) -> Vec<(Key, Vec<usize>)> {
    let file = e.file;
    let dna = file.dna();
    let header = file.header();
    let mut found = Vec::new();
    for reference in refs {
        let block = reference.meta;
        let owner = reference.owner;
        let key = if block.code == *b"DATA" {
            Key::data(owner, block.old)
        } else {
            Key::id(block.old)
        };
        if owner == target || block.sdna == 0 {
            continue;
        }
        let Some(structure) = dna.structure(block.sdna) else {
            continue;
        };
        if structure.size == 0 || !include(owner, block.old, &structure.name) {
            continue;
        }
        let Ok(payload) = e.bytes(key) else {
            continue;
        };
        let mut offsets = Vec::new();
        for index in 0..block.count {
            let start = index * structure.size;
            let Some(element) = payload.get(start..start + structure.size) else {
                break;
            };
            pointer_offsets(
                dna,
                header.endian,
                header.pointer_size,
                element,
                block.sdna,
                start,
                target,
                0,
                &mut offsets,
            );
        }
        // A record of this owner at the same address is what its pointers mean.
        if !offsets.is_empty() && e.bytes(Key::data(owner, target)).is_err() {
            found.push((key, offsets));
        }
    }
    found
}

/// Clears raw `Material **mat` pointer slots on Objects and Meshes pointing at `target`.
pub(super) fn clear_material_slots(e: &mut Edit<'_>, target: u64) -> Result<usize> {
    let header = e.file.header();
    let pointer_size = header.pointer_size;
    let mut hits: Vec<(Key, Vec<usize>)> = Vec::new();
    for code in ["OB", "ME", "CU", "CV", "VO", "MB"] {
        for value in e.file.ids(code) {
            let count = value.int("totcol");
            if count <= 0 {
                continue;
            }
            let mat_old = value.ptr("mat");
            if mat_old == 0 {
                continue;
            }
            let Some(bytes) = value.data("mat") else {
                continue;
            };
            let slots = (count as usize).min(bytes.len() / pointer_size);
            let mut offsets = Vec::new();
            for index in 0..slots {
                let at = index * pointer_size;
                let pointer = if pointer_size == 4 {
                    let Ok(raw) = bytes.get(at..at + 4).unwrap_or(&[]).try_into() else {
                        continue;
                    };
                    u64::from(header.endian.u32(raw))
                } else {
                    let Ok(raw) = bytes.get(at..at + 8).unwrap_or(&[]).try_into() else {
                        continue;
                    };
                    header.endian.u64(raw)
                };
                if pointer == target {
                    offsets.push(at);
                }
            }
            if !offsets.is_empty() {
                hits.push((Key::data(value.old(), mat_old), offsets));
            }
        }
    }
    let mut cleared = 0;
    for (key, offsets) in hits {
        let bytes = e.bytes_mut(key)?;
        for at in offsets {
            if let Some(slot) = bytes.get_mut(at..at + pointer_size) {
                slot.fill(0);
                cleared += 1;
            }
        }
    }
    Ok(cleared)
}

impl NativeEngine {
    /// Removes an object as Blender deletes one. It leaves every collection and scene, and
    /// what still points at it lets go: a child's parent, a constraint's target, a modifier's
    /// object, a camera slot, a driver variable and any other pointer to it is cleared, as
    /// unlinking a data-block clears its users. Returns how many pointers were cleared.
    pub fn remove_object_unlinking(&mut self, handle: Handle) -> Result<usize> {
        self.writable(handle)?;
        if self.kind(handle)? != Kind::Object {
            return Err(ShimError::value("expected an object"));
        }
        self.remove_unlinking(handle)
    }

    /// Removes any removable ID data-block with Blender's `do_unlink=True` semantics
    /// (`BKE_id_delete`): clears all references to it across the document (e.g., `bNode.id`
    /// pointing to a removed Image, material slots, object data pointers, collection links,
    /// camera/world slots, constraints, modifiers) before deleting the data-block.
    /// Returns how many pointers were cleared.
    pub fn remove_unlinking(&mut self, handle: Handle) -> Result<usize> {
        if self.kind(handle)? == Kind::GreasePencil {
            self.gp_remove_data(handle, true)?;
            return Ok(0);
        }
        self.remove_id(handle, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_object_goes_with_the_pointers_to_it() {
        let mut engine = NativeEngine::new().unwrap();
        let scene = engine.active_scene().unwrap();
        let camera = engine.create_object("Cam", None).unwrap();
        let child = engine.create_object("Child", None).unwrap();
        let other = engine.create_object("Other", None).unwrap();
        // Initialize the reverse index before writing any of these references.
        assert!(!engine.document().id_referrers().of(camera.old()).iter()
            .any(|hit| hit.meta.code == *b"OB\0\0"));
        engine.set_ptr(scene, "camera", Some(camera)).unwrap();
        engine.set_ptr(child, "parent", Some(camera)).unwrap();
        engine.set_ptr(other, "parent", Some(child)).unwrap();
        let original = engine.checkpoint();
        // The plain removal refuses while something points at the object.
        assert!(engine.remove(camera).is_err());

        let cleared = engine.remove_object_unlinking(camera).unwrap();
        assert_eq!(cleared, 2);
        assert_eq!(engine.ptr(scene, "camera").unwrap(), None);
        assert_eq!(engine.ptr(child, "parent").unwrap(), None);
        // A pointer to another object stays.
        assert_eq!(engine.ptr(other, "parent").unwrap(), Some(child));
        assert!(engine.value(camera).is_err());
        assert_eq!(engine.collection_items(scene, "objects").unwrap().len(), 2);
        assert!(engine.remove_object_unlinking(scene).is_err());

        let reopened = NativeEngine::from_bytes(engine.exact_save()).unwrap();
        assert_eq!(reopened.items(Kind::Object).len(), 2);
        assert_eq!(engine.document().pointer_blocks(camera.old()).count(), 0);

        engine.restore(&original).unwrap();
        assert_eq!(engine.ptr(child, "parent").unwrap(), Some(camera));
        assert_eq!(engine.remove_object_unlinking(camera).unwrap(), 2);
        assert_eq!(engine.exact_save(), reopened.exact_save());
    }
}
