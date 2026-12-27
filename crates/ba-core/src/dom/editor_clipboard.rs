use super::{Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Blend, linker::Mode};
use std::{collections::HashMap, io::{Read, Write}, path::Path};

#[path = "material_clipboard.rs"]
mod material_clipboard;

#[derive(Clone, Default)]
pub(super) struct EditorClipboard {
    pub(super) keys: Option<std::sync::Arc<super::animation::author::KeyframeClipboard>>,
    pub(super) anim_modifiers: Option<std::sync::Arc<Vec<super::animation::author::ModifierCopy>>>,
    pub(super) driver_variables: Option<std::sync::Arc<Vec<super::animation::author::VariableCopy>>>,
    pub(super) driver: Option<std::sync::Arc<super::animation::author::DriverCopy>>,
    pub(super) driver_reference: Option<std::sync::Arc<super::animation::author::DriverReference>>,
    pub(super) driver_variables_reference: Option<std::sync::Arc<super::animation::author::DriverReference>>,
    pub(super) animation_request: Option<super::AnimationEditorRequest>,
    pub(super) screen: super::screen_session::ScreenSession,
    pub(super) text_line_jump: Option<(std::time::Instant,i64)>,
    pub(super) weight_group_menu: Option<(Handle, std::sync::Arc<[String]>)>,
    pub(super) world: Option<std::sync::Arc<super::animation::bake::WorldClipboard>>,
    pub(super) nodes: Option<std::sync::Arc<super::node_edit::NodeClipboard>>,
    pub(super) grease: Option<std::sync::Arc<super::ids::grease_pencil::GpClipboard>>,
    pub(super) sequencer: Option<std::sync::Arc<super::nested::vse::VseClipboard>>,
    pub(super) sequencer_text: Option<std::sync::Arc<str>>,
    pub(super) font_text: Option<std::sync::Arc<[super::LegacyFontChar]>>,
    pub(super) font_accent: bool,
    pub(super) outliner_request: Option<super::outliner_tree::OutlinerRequest>,
    materials: Option<std::sync::Arc<IdClipboard>>,
    pub(super) pose: Option<std::sync::Arc<std::collections::HashMap<String, super::pose::PoseClipboardTransform>>>,
    pub(super) uv: Option<std::sync::Arc<[crate::bmesh::uv::ClipboardIsland]>>,
    pub(super) tracking: Option<std::sync::Arc<[super::tracking_edit::TrackCopy]>>,
    pub(super) mask: Option<std::sync::Arc<[super::nested::vse::SplineClipboard]>>,
    pub(super) image: Option<std::sync::Arc<super::media::ImagePixels>>,
    pub(super) image_sample: std::sync::Arc<HashMap<Handle,super::media::EditorImageSample>>,
    pub(super) image_projection: Option<Handle>,
    pub(super) pending_live_render: std::sync::Arc<HashMap<Handle,std::sync::Arc<[super::media::EditorRenderPass]>>>,
    pub(super) image_render_cache: std::sync::Arc<HashMap<(Handle,i64), std::sync::Arc<[super::media::EditorRenderPass]>>>,
    pub(super) texture: Option<std::sync::Arc<super::media::EditorTextureSlot>>,
    pub(super) uv_active: std::sync::Arc<HashMap<Handle, [Option<usize>; 2]>>,
    pub(super) uv_sync: std::sync::Arc<HashMap<Handle, std::sync::Arc<super::media::UvSyncSelection>>>,
    pub(super) image_sequence: std::sync::Arc<HashMap<Handle, std::collections::BTreeMap<i64, std::sync::Arc<super::media::ImagePixels>>>>,
}

impl EditorClipboard {
    /// Blender keeps these clipboards for the whole process; a file load clears the rest.
    pub(super) fn clear_for_load(&mut self) {
        *self = Self {
            pose: self.pose.take(), nodes: self.nodes.take(), grease: self.grease.take(),
            keys: self.keys.take(), world: self.world.take(), sequencer: self.sequencer.take(),
            ..Self::default()
        };
    }
}

struct IdRef {
    old: u64,
    code: &'static str,
    name: String,
}

const OBJECT_CLIPBOARD_MAGIC: &[u8; 8] = b"BAOBJCL2";

/// A partial blend contains only the roots and the dependencies needed to import them.
pub(super) struct IdClipboard {
    bytes: Vec<u8>,
    path: String,
    roots: Vec<IdRef>,
    active_object: Option<u64>,
}

impl IdClipboard {
    pub(super) fn copy(engine: &NativeEngine, roots: &[Handle]) -> Result<Self> {
        let path = engine.file_path();
        let refs = roots.iter().map(|&h| -> Result<_> {
            let code = engine.kind(h)?.code();
            let name = engine.value(h)?.id_name().to_owned();
            Ok(IdRef { old: h.old(), code, name })
        }).collect::<Result<_>>()?;
        let bytes = engine.library_encode(roots, &path, "NONE", false, false, |file| {
            Err(ShimError::unsupported(format!("copying an unresolved library dependency {file:?}")))
        })?;
        Ok(Self { bytes, path, roots: refs, active_object:None })
    }

    fn publish(self, path: &Path) -> Result<()> {
        let parent = path.parent().ok_or_else(|| ShimError::value("clipboard path has no directory"))?;
        std::fs::create_dir_all(parent).map_err(ShimError::invalid)?;
        // Length-prefixed metadata, followed immediately by the partial blend.
        // All integers are LE. ID codes are their two DNA bytes, not Rust enum values.
        let mut header = Vec::new();
        header.extend(self.active_object.unwrap_or(0).to_le_bytes());
        header.extend(u32::try_from(self.roots.len()).map_err(ShimError::invalid)?.to_le_bytes());
        header.extend(u32::try_from(self.path.len()).map_err(ShimError::invalid)?.to_le_bytes());
        header.extend(self.path.as_bytes());
        for id in &self.roots {
            let code: &[u8; 2] = id.code.as_bytes().try_into().map_err(ShimError::invalid)?;
            header.extend(id.old.to_le_bytes());
            header.extend(code);
            header.extend(u16::try_from(id.name.len()).map_err(ShimError::invalid)?.to_le_bytes());
            header.extend(id.name.as_bytes());
        }
        let len = u32::try_from(header.len()).map_err(ShimError::invalid)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(ShimError::invalid)?;
        tmp.write_all(OBJECT_CLIPBOARD_MAGIC).and_then(|()| tmp.write_all(&len.to_le_bytes()))
            .and_then(|()| tmp.write_all(&header)).and_then(|()| tmp.write_all(&self.bytes))
            .map_err(ShimError::invalid)?;
        tmp.persist(path).map_err(ShimError::invalid)?;
        Ok(())
    }

    fn read(path: &Path) -> Result<Option<Self>> {
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(ShimError::invalid(e)),
        };
        let mut prefix = [0; 12];
        file.read_exact(&mut prefix).map_err(ShimError::invalid)?;
        if &prefix[..8] != OBJECT_CLIPBOARD_MAGIC {
            return Err(ShimError::value("unrecognized object clipboard format"));
        }
        let len = u32::from_le_bytes(prefix[8..].try_into().unwrap()) as usize;
        if len as u64 > file.metadata().map_err(ShimError::invalid)?.len().saturating_sub(12) {
            return Err(ShimError::value("truncated object clipboard metadata"));
        }
        let mut header = vec![0; len];
        file.read_exact(&mut header).map_err(ShimError::invalid)?;
        let truncated = || ShimError::value("truncated object clipboard metadata");
        let invalid = || ShimError::value("invalid object clipboard metadata");
        let (fixed, mut remaining) = header.split_first_chunk::<16>().ok_or_else(truncated)?;
        let active = u64::from_le_bytes(fixed[..8].try_into().unwrap());
        let count = u32::from_le_bytes(fixed[8..12].try_into().unwrap()) as usize;
        let path_len = u32::from_le_bytes(fixed[12..16].try_into().unwrap()) as usize;
        let (source, rest) = remaining.split_at_checked(path_len).ok_or_else(truncated)?;
        let path = std::str::from_utf8(source).map_err(ShimError::invalid)?.to_owned();
        remaining = rest;
        if count > remaining.len() / 12 { return Err(truncated()); }
        let mut roots = Vec::with_capacity(count);
        for _ in 0..count {
            let (fixed, rest) = remaining.split_first_chunk::<12>().ok_or_else(truncated)?;
            let old = u64::from_le_bytes(fixed[..8].try_into().unwrap());
            let code = Kind::from_id_code(&fixed[8..10]).code();
            if code.is_empty() || old == 0 { return Err(invalid()); }
            let name_len = u16::from_le_bytes(fixed[10..].try_into().unwrap()) as usize;
            let (name, rest) = rest.split_at_checked(name_len).ok_or_else(truncated)?;
            let name = std::str::from_utf8(name).map_err(ShimError::invalid)?.to_owned();
            roots.push(IdRef { old, code, name });
            remaining = rest;
        }
        if !remaining.is_empty() { return Err(invalid()); }
        let active_object = (active != 0).then_some(active);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(ShimError::invalid)?;
        Ok(Some(Self {bytes, path, roots, active_object}))
    }

    pub(super) fn paste(&self, engine: &mut NativeEngine, reuse_live: bool) -> Result<HashMap<u64, Handle>> {
        self.paste_roots(engine, reuse_live, self.roots.iter())
    }

    fn paste_roots<'a>(&self, engine: &mut NativeEngine, reuse_live: bool, roots: impl Iterator<Item = &'a IdRef>) -> Result<HashMap<u64, Handle>> {
        let source = Blend::parse(&self.bytes)?;
        let mut mapped = HashMap::with_capacity(roots.size_hint().0);
        let mut absent = Vec::new();
        for root in roots {
            if reuse_live && let Some(v) = engine.document().get(root.old)
                && v.field("id.name").is_some()
                && v.id_name() == root.name
                && engine.kind(engine.handle(Key::id(root.old))?)?.code() == root.code
            {
                mapped.insert(root.old, engine.handle(Key::id(root.old))?);
                continue;
            }
            let imported = source.ids(root.code).find(|id| id.id_name() == root.name)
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
    /// The outliner and the 3D view share one clipboard, as Blender's `copybuffer.blend`.
    pub fn editor_copy_ids(&self, ids: &[Handle], shared: &Path) -> Result<bool> {
        if ids.is_empty() { return Ok(false); }
        let mut clipboard = IdClipboard::copy(self, ids)?;
        clipboard.active_object = self.active_object().filter(|h| ids.contains(h)).map(Handle::old);
        clipboard.publish(shared)?;
        Ok(true)
    }

    pub fn outliner_paste_ids(&mut self, scene: Handle, shared: &Path) -> Result<bool> {
        let Some(clipboard) = IdClipboard::read(shared)? else { return Ok(false); };
        let active = self.active_object();
        let imported = clipboard.paste(self, false)?;
        let parent = self.outliner_active_collection(scene)?;
        let mut objects_in_collections = std::collections::HashSet::new();
        for entry in &clipboard.roots {
            if entry.code == "GR" {
                let collection = imported[&entry.old];
                self.link_child(parent, collection)?;
                objects_in_collections.extend(self.collection_items(collection, "all_objects")?);
            }
        }
        for entry in &clipboard.roots {
            if entry.code == "OB" {
                let object = imported[&entry.old];
                if objects_in_collections.insert(object) { self.link_object(parent, object)?; }
            }
        }
        self.select(&objects_in_collections.into_iter().collect::<Vec<_>>(), active)?;
        Ok(true)
    }

    pub fn editor_paste_objects(&mut self, scene: Handle, active_collection: bool, autoselect: bool,
                                shared: &Path) -> Result<bool> {
        let Some(clipboard) = IdClipboard::read(shared)? else { return Ok(false); };
        let objects = || clipboard.roots.iter().filter(|root| root.code == "OB");
        if objects().next().is_none() { return Ok(false); }
        let current_active = self.active_object();
        let imported = clipboard.paste_roots(self, false, objects())?;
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
        for root in objects() {
            let object = imported[&root.old];
            self.link_object(collection, object)?;
            selected.push(object);
        }
        // Pasted objects are always selected alone; autoselect only moves the active object.
        let active=if autoselect {
            clipboard.active_object.and_then(|old|imported.get(&old)).copied().or(current_active)
        }else{current_active};
        self.select(&selected,active)?;
        self.edit(|e| {
            for object in &selected {e.int(object.key,"mode",0)?;}
            Ok(())
        })?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn editor_clipboard_shares_snapshots_between_editors_and_documents() -> Result<()> {
        let directory = tempfile::tempdir_in(std::env::current_dir().map_err(ShimError::invalid)?)
            .map_err(ShimError::invalid)?;
        let path = directory.path().join("object-clipboard");
        let mut source = NativeEngine::new()?;
        let object = source.create_object("Clipboard Source", None)?;
        let material = source.create(Kind::Material, "Unrelated Root")?;
        source.select(&[object], Some(object))?;
        source.set_json(object, "location", json!([2.0, 4.0, 8.0]))?;
        assert!(source.editor_copy_ids(&[object, material], &path)?);
        source.remove(object)?;

        let mut view = NativeEngine::new()?;
        assert!(view.editor_paste_objects(view.active_scene()?, true, true, &path)?);
        let pasted = view.find(Kind::Object, "Clipboard Source")?;
        assert_eq!(view.get_json(pasted, "location")?, json!([2.0, 4.0, 8.0]));
        assert_eq!(view.active_object(), Some(pasted));
        assert!(view.find(Kind::Material, "Unrelated Root").is_err());

        let mut outliner = NativeEngine::new()?;
        let active = outliner.create_object("Already active", None)?;
        outliner.select(&[active], Some(active))?;
        assert!(outliner.outliner_paste_ids(outliner.active_scene()?, &path)?);
        let pasted = outliner.find(Kind::Object, "Clipboard Source")?;
        assert_eq!(outliner.get_json(pasted, "location")?, json!([2.0, 4.0, 8.0]));
        assert!(outliner.find(Kind::Material, "Unrelated Root").is_ok());
        assert_eq!(outliner.active_object(), Some(active));
        assert_eq!(outliner.selected_objects()?, vec![pasted]);
        Ok(())
    }
}
