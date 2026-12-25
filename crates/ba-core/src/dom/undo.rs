//! Explicit Blender editor undo steps over the document's shared block revisions.
use super::{Checkpoint, Document, NativeEngine, Result, generation};
use crate::blend_bridge::path_dependent;
use std::collections::VecDeque;
use std::sync::Arc;

const MAX_STEPS: usize = 32;
const MAX_CHANGED_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Default)]
pub(super) struct History {
    steps: VecDeque<(Arc<Checkpoint>, usize)>,
    cursor: usize,
}

impl History {
    fn target(&self, redo: bool) -> Option<usize> {
        let index = if redo { self.cursor.checked_add(1)? } else { self.cursor.checked_sub(1)? };
        (index < self.steps.len()).then_some(index)
    }

    fn push(&mut self, checkpoint: Checkpoint, bytes: usize) {
        self.steps.truncate(self.cursor + 1);
        self.steps.push_back((Arc::new(checkpoint), bytes));
        // The first frame is the baseline. Only deltas between retained frames
        // count toward the extra authored-block budget.
        while self.steps.len() > MAX_STEPS || self.steps.iter().skip(1)
            .fold(0usize, |total, (_, bytes)| total.saturating_add(*bytes)) > MAX_CHANGED_BYTES
        {
            self.steps.pop_front();
        }
        self.cursor = self.steps.len() - 1;
    }
}

impl NativeEngine {
    /// Record an explicit editor step without serializing the scene.
    pub fn editor_undo_push(&mut self) -> Result<()> {
        self.materialize_pending_link()?;
        // The next step's edits can use the pinned graph as their incremental
        // base. Leave files and unsupported intermediate states deferred.
        if self.in_transaction && self.doc.dirty && !path_dependent(self.document())
            && let Ok(evaluated) = self.doc.evaluation()
        {
            let mut doc = evaluated.clone();
            doc.editor_undo = self.doc.editor_undo.clone();
            doc.undo_bytes = self.doc.undo_bytes;
            self.doc = doc;
        }
        let mut checkpoint = self.checkpoint();
        // A step stores the scene, not the stack that owns it.
        checkpoint.document.editor_undo = None;
        checkpoint.document.undo_bytes = 0;
        let history = self.doc.editor_undo.get_or_insert_with(Arc::default);
        Arc::make_mut(history).push(checkpoint, std::mem::take(&mut self.doc.undo_bytes));
        Ok(())
    }

    pub fn editor_undo_available(&self, redo: bool) -> bool {
        self.doc.editor_undo.as_ref().and_then(|h| h.target(redo)).is_some()
    }

    pub fn editor_undo_step(&mut self, redo: bool) -> Result<bool> {
        let Some(mut history) = self.doc.editor_undo.clone() else { return Ok(false); };
        let Some(index) = history.target(redo) else { return Ok(false); };
        self.restore(&history.steps[index].0)?;
        Arc::make_mut(&mut history).cursor = index;
        self.doc.editor_undo = Some(history);
        Ok(true)
    }
}

/// Pinned, reproducible state of a .blend written as a named snapshot.
pub struct SavedScene(Document);

impl NativeEngine {
    /// Pin a self-contained snapshot's evaluation so restore can use it.
    pub fn saved_scene(&self) -> Option<SavedScene> {
        let doc = &self.doc;
        if !doc.stacks.is_empty() || doc.has_frame_bindings() || path_dependent(doc.blend())
            || !doc.dirty_images.is_empty() || !doc.ephemeral_packed.is_empty()
        {
            return None;
        }
        let mut portable = doc.blend().clone_shared();
        if portable.clean_file_paths() {
            return None;
        }
        let source = doc.evaluation().ok()?;
        if source.evaluated.is_some() {
            return None;
        }
        let mut doc = source.clone();
        doc.editor_undo = None;
        doc.undo_bytes = 0;
        doc.original = None; // snapshot.save writes the raw Blender stream.
        doc.pending_writes.clear();
        doc.pending_rna_warnings.clear();
        doc.apidata_buffers = Arc::default();
        doc.apidata_cleared_users = Arc::default();
        doc.local_asset_catalogs = Arc::default();
        doc.denoise_use_gpu_override = None;
        doc.driver_state = Arc::default();
        doc.lazy = Arc::default();
        Some(SavedScene(doc))
    }

    /// Reopen the pinned .blend without decoding unchanged serialized blocks.
    /// An open has fresh RNA handle lifetimes, unlike editor undo.
    pub fn restore_saved_scene(&mut self, saved: &SavedScene) -> Result<bool> {
        if self.doc.path != saved.0.path || self.doc.file.namespace() != saved.0.file.namespace()
            || self.doc.file.document_id() != saved.0.file.document_id()
        {
            return Ok(false);
        }
        let mut doc = saved.0.clone();
        let fresh = generation();
        doc.lifetimes.generation_floor = fresh;
        doc.generation = fresh;
        doc.doc_generation = fresh;
        doc.cache = Arc::default();
        if !self.has_live_observers() && self.renderer.is_none() {
            self.publish_restored_snapshot(doc)?;
        } else {
            let graph = (*doc.graph).clone();
            self.publish(doc, graph)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::Kind;

    #[test]
    fn restored_snapshot_reopens_handles_without_resurrecting_a_prior_lifetime() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(&crate::dom::ResetSpec {
            factory: true,
            ..Default::default()
        }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        // Use a fresh ID so the test also exercises the paged lifetime table.
        let added = engine.create(Kind::Object, "Added")?;
        let entity = engine.snapshot().root();
        let saved = engine.saved_scene().expect("self-contained scene");
        engine.set_vec(cube, "location", &[1., 0., 0.])?;

        assert!(engine.restore_saved_scene(&saved)?);
        assert!(engine.value(cube).is_err());
        assert!(engine.value(added).is_err());
        let reopened = engine.find(Kind::Object, "Added")?;
        assert_eq!(engine.value(reopened)?.id_name(), "Added");
        assert_eq!(engine.snapshot().root(), entity);
        assert!(engine.restore_saved_scene(&saved)?);
        assert!(engine.value(reopened).is_err());
        Ok(())
    }

    #[test]
    fn editor_history_survives_transactions_and_discards_the_redo_branch() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(&crate::dom::ResetSpec {
            factory: true,
            ..Default::default()
        }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        engine.editor_undo_push()?;
        engine.set_vec(cube, "location", &[1., 0., 0.])?;
        engine.editor_undo_push()?;
        assert!(engine.editor_undo_step(false)?);
        assert_eq!(engine.get_json(cube, "location")?[0], serde_json::json!(0.));
        let failed: Result<()> = engine.transaction(|scene| {
            scene.set_vec(cube, "location", &[7., 0., 0.])?;
            scene.editor_undo_push()?;
            Err(crate::dom::ShimError::value("abort"))
        });
        assert!(failed.is_err());
        assert!(engine.editor_undo_step(true)?);
        assert_eq!(engine.get_json(cube, "location")?[0], serde_json::json!(1.));
        assert!(engine.editor_undo_step(false)?);
        engine.set_vec(cube, "location", &[2., 0., 0.])?;
        engine.editor_undo_push()?;
        assert!(!engine.editor_undo_step(true)?);
        Ok(())
    }
}
