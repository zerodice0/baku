//! Explicit Blender editor undo steps over the document's shared block revisions.
use super::{Checkpoint, Document, NativeEngine, Result, generation};
use crate::blend_bridge::path_dependent;
use im::Vector;
use std::sync::Arc;

#[derive(Clone, Default)]
pub(super) struct History {
    steps: Vector<(Arc<Checkpoint>, usize)>,
    cursor: usize,
}

impl History {
    fn target(&self, redo: bool) -> Option<usize> {
        let index = if redo { self.cursor.checked_add(1)? } else { self.cursor.checked_sub(1)? };
        (index < self.steps.len()).then_some(index)
    }

    fn push(&mut self, checkpoint: Checkpoint, bytes: usize, steps: usize, memory_limit: usize) {
        let at_tip = self.cursor + 1 == self.steps.len();
        // `im::Vector::truncate` panics past the end, which the first step reaches.
        if self.cursor + 1 < self.steps.len() {
            self.steps.truncate(self.cursor + 1);
        }
        if at_tip && self.steps.len() > steps {
            self.steps = self.steps.split_off(self.steps.len() - steps);
        }
        self.steps.push_back((Arc::new(checkpoint), bytes));
        if memory_limit != 0 {
            // Keep the step that crosses the limit as the baseline: its delta
            // belongs to the predecessor we are dropping.
            let mut bytes = 0usize;
            let discard = self.steps.iter().enumerate().skip(1).rev()
                .find_map(|(index, (_, size))| {
                    bytes = bytes.saturating_add(*size);
                    (bytes > memory_limit).then_some(index.min(self.steps.len() - 2))
                });
            if let Some(discard) = discard {
                self.steps = self.steps.split_off(discard);
            }
        }
        self.cursor = self.steps.len() - 1;
    }
}

impl NativeEngine {
    /// Record an explicit editor step without serializing the scene.
    pub fn editor_undo_push(&mut self) -> Result<()> {
        self.editor_undo_push_inner(true)
    }

    /// Record an authored modal edit before rebuilding its viewport geometry.
    /// A live observer still receives the evaluated graph on transaction publication.
    pub fn editor_undo_push_deferred(&mut self) -> Result<()> {
        self.editor_undo_push_inner(false)
    }

    fn editor_undo_push_inner(&mut self, pin_graph: bool) -> Result<()> {
        let (steps, memory_limit) = self.with_user_preferences(|user| {
            let root = user.root();
            Ok((
                user.int(root, "undosteps").unwrap_or(32).max(0) as usize,
                (user.int(root, "undomemory").unwrap_or(0).max(0) as usize).saturating_mul(1024 * 1024),
            ))
        })?;
        if steps == 0 {
            return Ok(());
        }
        self.materialize_pending_link()?;
        // The next step's edits can use the pinned graph as their incremental
        // base. Leave files and unsupported intermediate states deferred.
        if pin_graph && self.in_transaction && self.doc.dirty && !path_dependent(self.document())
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
        Arc::make_mut(history).push(checkpoint, std::mem::take(&mut self.doc.undo_bytes), steps, memory_limit);
        Ok(())
    }

    /// Replace an explicitly recorded result when Blender's Adjust Last
    /// Operation reruns it, rather than accumulating a second undo step.
    pub fn editor_undo_replace_repeated(&mut self, replaced: &Checkpoint) -> Result<()> {
        let Some(history) = &replaced.document.editor_undo else { return Ok(()); };
        let Some((current, _)) = history.steps.get(history.cursor) else { return Ok(()); };
        if history.cursor == 0 || current.document.doc_generation != replaced.document.doc_generation {
            return Ok(());
        }
        let mut previous = history.clone();
        Arc::make_mut(&mut previous).cursor -= 1;
        self.doc.editor_undo = Some(previous);
        self.editor_undo_push()
    }

    /// The current authored state must be the predecessor of a new editor operation.
    pub fn editor_undo_ensure_baseline(&mut self) -> Result<()> {
        if self.doc.editor_undo.as_ref().is_some_and(|history| {
            history.steps.get(history.cursor).is_some_and(|(checkpoint,_)| {
                !self.authored_changed_since(checkpoint)
            })
        }) { return Ok(()); }
        self.editor_undo_push()
    }

    pub fn editor_undo_available(&self, redo: bool) -> bool {
        self.doc.editor_undo.as_ref().and_then(|h| h.target(redo)).is_some()
    }

    pub fn editor_undo_initialized(&self) -> bool {
        self.doc.editor_undo.is_some()
    }

    /// Native operator arguments live in the dispatcher, outside undo checkpoints.
    pub fn editor_repeat_operator<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.editor_repeat_operator.as_ref().cloned()?.downcast().ok()
    }

    pub fn set_editor_repeat_operator<T: std::any::Any + Send + Sync>(&mut self, step: Option<Arc<T>>) {
        self.editor_repeat_operator = step.map(|step| step as Arc<dyn std::any::Any + Send + Sync>);
    }

    pub fn editor_undo_step(&mut self, redo: bool) -> Result<bool> {
        let Some(index) = self.doc.editor_undo.as_ref().and_then(|history| history.target(redo)) else { return Ok(false); };
        self.editor_undo_jump(index)
    }

    pub fn editor_undo_jump(&mut self, index: usize) -> Result<bool> {
        let Some(mut history) = self.doc.editor_undo.clone() else { return Ok(false); };
        let Some((step, _)) = history.steps.get(index) else { return Ok(false); };
        if history.cursor == index { return Ok(false); }
        self.restore(step)?;
        self.session_jobs_clear();
        self.tracking_cache_clear();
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
        if !matches!(portable.clean_file_paths(), Ok(false)) {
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
        doc.asset_catalog_session = Arc::default();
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
        self.session_jobs_clear();
        self.tracking_cache_clear();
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
    fn editor_history_retains_the_configured_number_of_undo_steps() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(&crate::dom::ResetSpec {
            factory: true,
            ..Default::default()
        }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        engine.edit_user_preference(|user| Ok(user.set_int(user.root(), "undosteps", 50)?))?;
        engine.transaction(|scene| {
            scene.editor_undo_push()?;
            for x in 1..=51 {
                scene.set_vec(cube, "location", &[x as f32, 0., 0.])?;
                scene.editor_undo_push()?;
            }
            for x in (1..=50).rev() {
                assert!(scene.editor_undo_step(false)?);
                assert_eq!(scene.get_json(cube, "location")?[0].as_f64(), Some(f64::from(x)));
            }
            assert!(!scene.editor_undo_step(false)?);
            for x in 2..=51 {
                assert!(scene.editor_undo_step(true)?);
                assert_eq!(scene.get_json(cube, "location")?[0].as_f64(), Some(f64::from(x)));
            }
            assert!(!scene.editor_undo_step(true)?);
            Ok(())
        })
    }

    #[test]
    fn editor_history_survives_transactions_and_discards_the_redo_branch() -> Result<()> {
        let mut engine = NativeEngine::from_bytes(&crate::dom::ResetSpec {
            factory: true,
            ..Default::default()
        }.encode()?)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let camera = engine.find(Kind::Object, "Camera")?;
        let camera_revision = engine.document().id_revision(camera.old());
        let cube_bytes = engine.document().id_payload(cube.old()).unwrap().len();
        engine.editor_undo_push()?;
        engine.set_vec(cube, "location", &[1., 0., 0.])?;
        engine.editor_undo_push()?;
        let history = engine.doc.editor_undo.as_ref().unwrap();
        assert_eq!(history.steps[history.cursor].1, cube_bytes);
        assert_eq!(engine.document().id_revision(camera.old()), camera_revision);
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
