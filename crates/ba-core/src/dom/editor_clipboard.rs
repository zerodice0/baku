use super::{Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Blend, linker::Mode};
use std::collections::HashMap;

#[path = "material_clipboard.rs"]
mod material_clipboard;

#[derive(Clone, Default)]
pub(super) struct EditorClipboard {
    pub(super) keys: Option<std::sync::Arc<super::animation::author::KeyframeClipboard>>,
    pub(super) world: Option<std::sync::Arc<super::animation::bake::WorldClipboard>>,
    pub(super) nodes: Option<std::sync::Arc<super::node_edit::NodeClipboard>>,
    pub(super) grease: Option<std::sync::Arc<super::ids::grease_pencil::GpClipboard>>,
    pub(super) sequencer: Option<std::sync::Arc<super::nested::vse::VseClipboard>>,
    pub(super) objects: Option<std::sync::Arc<IdClipboard>>,
    materials: Option<std::sync::Arc<IdClipboard>>,
    pub(super) pose: Option<std::sync::Arc<std::collections::HashMap<String, super::pose::PoseClipboardTransform>>>,
    pub(super) uv: Option<std::sync::Arc<[crate::bmesh::uv::ClipboardIsland]>>,
}

struct IdRef {
    old: u64,
    code: String,
    name: String,
}

/// A partial blend contains only the roots and the dependencies needed to import them.
pub(super) struct IdClipboard {
    bytes: Vec<u8>,
    path: String,
    roots: Vec<IdRef>,
}

impl IdClipboard {
    pub(super) fn copy(engine: &NativeEngine, roots: &[Handle]) -> Result<Self> {
        let path = engine.file_path();
        let refs = roots.iter().map(|&h| -> Result<_> {
            let code = engine.kind(h)?.code().to_owned();
            let name = engine.value(h)?.id_name().to_owned();
            Ok(IdRef { old: h.old(), code, name })
        }).collect::<Result<_>>()?;
        let bytes = engine.library_encode(roots, &path, "NONE", false, false, |file| {
            Err(ShimError::unsupported(format!("copying an unresolved library dependency {file:?}")))
        })?;
        Ok(Self { bytes, path, roots: refs })
    }

    pub(super) fn paste(&self, engine: &mut NativeEngine, reuse_live: bool) -> Result<HashMap<u64, Handle>> {
        let source = Blend::parse(&self.bytes)?;
        let mut mapped = HashMap::with_capacity(self.roots.len());
        let mut absent = Vec::new();
        for root in &self.roots {
            if reuse_live && let Some(v) = engine.document().get(root.old)
                && v.field("id.name").is_some()
                && engine.kind(engine.handle(Key::id(root.old))?)?.code() == root.code
            {
                mapped.insert(root.old, engine.handle(Key::id(root.old))?);
                continue;
            }
            let imported = source.ids(&root.code).find(|id| id.id_name() == root.name)
                .ok_or_else(|| ShimError::missing(format!("clipboard {} {:?}", root.code, root.name)))?;
            absent.push((root.old, imported.old()));
        }
        if !absent.is_empty() {
            let roots = absent.iter().map(|&(_, source)| source).collect::<Vec<_>>();
            let copied = engine.load_ids(&source, &self.path, &roots, Mode::Append)?;
            mapped.extend(absent.into_iter().zip(copied).map(|((old, _), new)| (old, new)));
        }
        Ok(mapped)
    }
}

impl NativeEngine {
    pub fn editor_copy_objects(&mut self, objects: &[Handle]) -> Result<bool> {
        if objects.is_empty() { return Ok(false); }
        self.editor_clipboard.objects = Some(std::sync::Arc::new(IdClipboard::copy(self, objects)?));
        Ok(true)
    }

    pub fn editor_paste_objects(&mut self, scene: Handle, active_collection: bool, autoselect: bool) -> Result<()> {
        let clipboard = self.editor_clipboard.objects.clone()
            .ok_or_else(|| ShimError::value("No clipboard data to paste"))?;
        let current_active = self.active_object();
        let imported = clipboard.paste(self, false)?;
        let master = self.ptr(scene, "master_collection")?.ok_or_else(|| ShimError::missing("scene has no master collection"))?;
        let collection = if active_collection {
            self.ptr(self.view_layer()?, "active_layer_collection")?
                .map(|h| self.ptr(h, "collection")).transpose()?.flatten().unwrap_or(master)
        } else {
            match self.find(Kind::Collection, "Appended Data") {
                Ok(collection) if self.collection_items(master, "children")?.contains(&collection) => collection,
                _ => {
                    let collection = self.create(Kind::Collection, "Appended Data")?;
                    self.link_child(master, collection)?;
                    collection
                }
            }
        };
        let mut selected = Vec::with_capacity(clipboard.roots.len());
        for root in &clipboard.roots {
            let object = imported[&root.old];
            self.link_object(collection, object)?;
            selected.push(object);
        }
        let active = if autoselect { selected.last().copied() } else { current_active };
        self.select(&selected, active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn editor_clipboard_object_snapshot_survives_source_removal_and_checkpoint_restores_it() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let source = engine.create_object("Clipboard Source", None)?;
        let scene = engine.active_scene()?;
        let before = engine.checkpoint();
        engine.set_json(source, "location", json!([2.0, 4.0, 8.0]))?;
        assert!(engine.editor_copy_objects(&[source])?);
        engine.remove(source)?;
        engine.editor_paste_objects(scene, true, true)?;
        let pasted = engine.find(Kind::Object, "Clipboard Source")?;
        assert_eq!(engine.get_json(pasted, "location")?, json!([2.0, 4.0, 8.0]));
        assert_eq!(engine.active_object(), Some(pasted));
        engine.restore(&before)?;
        assert!(engine.editor_paste_objects(engine.active_scene()?, true, true).is_err());
        Ok(())
    }
}
