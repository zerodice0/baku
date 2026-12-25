//! Explicit Blender editor undo steps over the document's shared block revisions.
use super::{Checkpoint, Document, Lifetimes, NativeEngine, Result, generation, keys};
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
    /// Record an explicit editor step without serializing or evaluating the scene.
    pub fn editor_undo_push(&mut self) -> Result<()> {
        self.materialize_pending_link()?;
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
    /// An on-disk snapshot of a self-contained scene can reuse its evaluation.
    /// Only use an evaluation we already have, without making snapshot.save
    /// evaluate a document that would otherwise just be written.
    pub fn saved_scene(&self) -> Option<SavedScene> {
        let source = if self.doc.dirty { self.doc.lazy.flushed.get()?.as_ref() } else { &self.doc };
        if source.evaluated.is_some() || !source.stacks.is_empty()
            || source.has_frame_bindings() || super::super::blend_bridge::path_dependent(source.blend())
            || !source.dirty_images.is_empty() || !source.ephemeral_packed.is_empty()
        {
            return None;
        }
        let mut portable = source.blend().clone_shared();
        if portable.clean_file_paths() {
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
        let mut lifetimes = Lifetimes::new(doc.next_addr);
        for key in keys(doc.blend()) {
            lifetimes.insert(key, fresh);
        }
        doc.lifetimes = lifetimes;
        doc.generation = fresh;
        doc.doc_generation = fresh;
        doc.cache = Arc::default();
        let graph = (*doc.graph).clone();
        self.publish(doc, graph)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::Kind;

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
