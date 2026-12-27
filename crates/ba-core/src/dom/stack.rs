//! Whether the scene's evaluator ran an object's modifier stack.
//!
//! A scene may keep a partially evaluated mesh for rendering. An exact mesh
//! request must still be able to identify the first modifier that was skipped.

mod apply;
mod author;
mod multires;

use super::edit::{Edit, Key};
use super::eval::lower;
use super::{Handle, NativeEngine, Result, ShimError};
use crate::blend_bridge::BlendSidecar;
use ba_scene_graph::{Id, Snapshot};

/// `ModifierData.mode`: shown in renders, which is the stack the evaluator runs.
const MODE_RENDER: i64 = 2;
/// The object type of a mesh.
const OBJECT_MESH: i64 = 1;

/// Why a snapshot holds an object's authored mesh in place of its evaluated one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StackDecline {
    /// The object is disabled in viewports and renders: nothing of it is evaluated.
    Disabled,
    /// The evaluator runs the modifiers before this one and stops at it: at its kind, its
    /// settings, or what the modifiers before it leave for it.
    Modifier {
        name: String,
        kind: String,
        /// Its place among all the object's modifiers.
        index: usize,
    },
}

/// The identifier the evaluator gives the record at `address` in `domain`.
fn bridge_key(namespace: Id, domain: &[u8], address: u64) -> Id {
    let mut hasher = blake3::Hasher::new();
    hasher
        .update(&namespace)
        .update(domain)
        .update(&address.to_le_bytes());
    let mut id = [0; 16];
    id.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    id
}

/// Whether `graph`, lowered from `file`, binds the object at `object` to a mesh evaluated
/// for it rather than to one that other users of its mesh data share.
fn bound_to_evaluation(file: &BlendSidecar, graph: &Snapshot, object: u64) -> Result<bool> {
    let namespace = file.namespace();
    let entity = graph
        .entity(bridge_key(namespace, b"OB", object))
        .ok_or_else(|| ShimError::missing("the object has no evaluated entity"))?;
    // A stack that evaluates to no faces leaves the object without geometry.
    Ok(entity.geometry == bridge_key(namespace, b"evaluated", object) || entity.geometry == [0; 16])
}

impl NativeEngine {
    /// Return the first skipped modifier or explain why the object was not evaluated.
    ///
    /// Whole-stack failures lacking an individual warning may require re-evaluating
    /// shorter stacks of the object.
    pub fn mesh_stack_decline(&self, object: Handle) -> Result<Option<StackDecline>> {
        // By its type: the mesh data of a linked object is in another file.
        let value = self.value(object)?;
        if value.ty() != "Object" || value.int("type") != OBJECT_MESH {
            return Err(ShimError::invalid("expected a mesh object"));
        }
        // A resident evaluator replaces the scene's own for this object.
        if self.doc.stacks.contains_key(&object.key) {
            return Ok(None);
        }
        let old = object.old();
        let doc = self.doc.evaluation()?;
        let sidecar = doc.evaluated();
        let file = sidecar.blend();
        let record = file
            .object(old)
            .ok_or_else(|| ShimError::removed("unknown object"))?;
        // Collision and particle modifiers cannot change the emitter cage.
        let active: Vec<usize> = record
            .modifiers
            .iter()
            .enumerate()
            .filter(|(_, modifier)| modifier.show_render && !matches!(modifier.kind.as_str(), "COLLISION" | "PARTICLE_SYSTEM"))
            .map(|(index, _)| index)
            .collect();
        if active.is_empty() {
            return Ok(None);
        }
        let decline = |index: usize| {
            let modifier = &record.modifiers[index];
            Some(StackDecline::Modifier {
                name: modifier.name.clone(),
                kind: modifier.kind.clone(),
                index,
            })
        };
        let prefix = format!("Object '{}': unsupported modifier '", record.name);
        for &index in &active {
            let modifier = &record.modifiers[index];
            if self.warnings().iter().any(|warning| {
                warning.strip_prefix(&prefix)
                    .and_then(|warning| warning.strip_prefix(&modifier.name))
                    .and_then(|warning| warning.strip_prefix("' ("))
                    .and_then(|warning| warning.strip_prefix(&modifier.kind))
                    .is_some_and(|warning| warning.starts_with("):"))
            }) {
                return Ok(decline(index));
            }
        }
        // With a material slot on the object the evaluator binds a mesh of the object's
        // own either way; the same stack without such slots shows which it is.
        let linked = record
            .material_slots
            .iter()
            .any(|slot| slot.linked_to_object);
        let matbits = value.ptr("matbits");
        // Whether the first `count` active modifiers evaluate.
        let evaluates = |count: usize| -> Result<bool> {
            if count == active.len() && !linked {
                return bound_to_evaluation(sidecar, &doc.graph, old);
            }
            let mut edit = Edit::new(file);
            for &index in &active[count..] {
                let key = Key::data(old, record.modifiers[index].old);
                let mode = edit.value(key)?.int("modifier.mode");
                edit.int(key, "modifier.mode", mode & !MODE_RENDER)?;
            }
            if linked && matbits != 0 {
                edit.bytes_mut(Key::data(old, matbits))?.fill(0);
            }
            let (shortened, graph) = lower(&edit.finish()?, &self.doc.path)?;
            bound_to_evaluation(&shortened, &graph, old)
        };
        if evaluates(active.len())? {
            return Ok(None);
        }
        if record.hide_viewport && record.hide_render {
            return Ok(Some(StackDecline::Disabled));
        }
        // The shortest stack that is not evaluated ends in the modifier to name. The
        // whole stack is not; a stack of none is the authored mesh.
        let (mut evaluated, mut declined) = (0, active.len());
        while declined - evaluated > 1 {
            let middle = evaluated + (declined - evaluated) / 2;
            if evaluates(middle)? {
                evaluated = middle;
            } else {
                declined = middle;
            }
        }
        Ok(decline(active[declined - 1]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, ResetSpec};
    use serde_json::json;

    fn factory() -> Result<NativeEngine> {
        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()?;
        NativeEngine::from_bytes(&bytes)
    }

    fn stopped_at(name: &str, kind: &str, index: usize) -> Option<StackDecline> {
        Some(StackDecline::Modifier {
            name: name.into(),
            kind: kind.into(),
            index,
        })
    }

    fn paint_with_missing_external_cache(
        engine: &mut NativeEngine, cube: Handle, directory: &std::path::Path,
    ) -> Result<Handle> {
        let paint = engine.create_modifier(cube, "DYNAMIC_PAINT", "Paint")?;
        assert!(engine.dynamic_paint_type_toggle(cube, "CANVAS")?);
        let canvas = engine.dynamic_paint_canvas(cube)?.unwrap();
        let surface = engine.dynamic_paint_active_surface(canvas)?.unwrap();
        let cache = engine.ptr(surface, "pointcache")?.unwrap();
        engine.set_json(cache, "filepath", json!(directory))?;
        engine.set_json(cache, "use_external", json!(true))?;
        Ok(paint)
    }

    #[test]
    fn a_stack_the_evaluator_runs_is_not_declined() -> Result<()> {
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        assert_eq!(engine.mesh_stack_decline(cube)?, None);
        engine.create_modifier(cube, "SUBSURF", "Subdivision")?;
        engine.create_modifier(cube, "ARRAY", "Array")?;
        assert_eq!(engine.mesh_stack_decline(cube)?, None);
        assert!(engine.evaluated_mesh_named("Cube")?.positions.len() > 8);
        // Neither a camera nor mesh data is a mesh object.
        let camera = engine.find(Kind::Object, "Camera")?;
        assert!(engine.mesh_stack_decline(camera).is_err());
        let mesh = engine.find(Kind::Mesh, "Cube")?;
        assert!(engine.mesh_stack_decline(mesh).is_err());
        Ok(())
    }

    #[test]
    fn the_modifier_the_evaluator_stops_at_is_named() -> Result<()> {
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let directory = tempfile::tempdir().unwrap();
        let subdivision = engine.create_modifier(cube, "SUBSURF", "Subdivision")?;
        let paint = paint_with_missing_external_cache(&mut engine, cube, directory.path())?;
        engine.create_modifier(cube, "ARRAY", "Array")?;
        let before = engine.exact_save().to_vec();
        let revision = engine.snapshot().revision();
        // The scene still evaluates Subsurf and Array, but an exact query reports Paint.
        assert!(engine.evaluated_mesh_named("Cube")?.positions.len() > 8);
        assert_eq!(
            engine.mesh_stack_decline(cube)?,
            stopped_at("Paint", "DYNAMIC_PAINT", 1)
        );
        assert_eq!(engine.exact_save(), before);
        assert_eq!(engine.snapshot().revision(), revision);
        // Last in the stack and after a modifier that render evaluation skips.
        engine.move_modifier(cube, 1, 2)?;
        engine.set_json(subdivision, "show_render", json!(false))?;
        assert_eq!(
            engine.mesh_stack_decline(cube)?,
            stopped_at("Paint", "DYNAMIC_PAINT", 2)
        );
        engine.set_json(paint, "show_render", json!(false))?;
        assert_eq!(engine.mesh_stack_decline(cube)?, None);
        assert!(engine.evaluated_mesh_named("Cube")?.positions.len() > 8);
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        paint_with_missing_external_cache(&mut engine, cube, directory.path())?;
        engine.create_modifier(cube, "SUBSURF", "Subdivision")?;
        assert_eq!(
            engine.mesh_stack_decline(cube)?,
            stopped_at("Paint", "DYNAMIC_PAINT", 0)
        );
        Ok(())
    }

    #[test]
    fn a_material_slot_on_the_object_does_not_hide_the_outcome() -> Result<()> {
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let material = engine.create(Kind::Material, "Paint")?;
        engine.append_material(cube, material)?;
        let matbits = engine.value(cube)?.ptr("matbits");
        assert_ne!(matbits, 0);
        engine.edit(|e| {
            e.bytes_mut(Key::data(cube.old(), matbits))?[0] = 1;
            Ok(())
        })?;
        let slots = &engine.document().object(cube.old()).unwrap().material_slots;
        assert!(slots[0].linked_to_object);
        engine.create_modifier(cube, "SUBSURF", "Subdivision")?;
        assert_eq!(engine.mesh_stack_decline(cube)?, None);
        let directory = tempfile::tempdir().unwrap();
        paint_with_missing_external_cache(&mut engine, cube, directory.path())?;
        assert_eq!(
            engine.mesh_stack_decline(cube)?,
            stopped_at("Paint", "DYNAMIC_PAINT", 1)
        );
        Ok(())
    }

    #[test]
    fn a_disabled_object_is_not_evaluated_at_all() -> Result<()> {
        let mut engine = factory()?;
        let cube = engine.find(Kind::Object, "Cube")?;
        engine.create_modifier(cube, "SUBSURF", "Subdivision")?;
        for flag in ["hide_viewport", "hide_render"] {
            engine.set_json(cube, flag, json!(true))?;
        }
        assert_eq!(
            engine.mesh_stack_decline(cube)?,
            Some(StackDecline::Disabled)
        );
        engine.set_json(cube, "hide_viewport", json!(false))?;
        assert_eq!(engine.mesh_stack_decline(cube)?, None);
        Ok(())
    }
}
