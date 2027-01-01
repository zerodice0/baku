//! The run in progress on this thread. The program's host functions are `'static` closures the
//! VM calls back on the thread that runs it, so they reach the engine, the command hook and the
//! run's state through this one slot rather than through anything they capture.

use super::fs::Jail;
use super::origin::Policy;
use super::{CancelCheck, CommandHost};
use ba_core::dom::{Handle, Kind, NativeEngine, RnaRef, ShimError};
use ba_protocol::CommandError;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

#[derive(Default)]
pub struct PythonSession {
    pub(super) child: Option<ba_pybridge::Python>,
    pub(super) refs: Refs,
    pub(super) registered: HashSet<String>,
    pub(super) repeatable: HashSet<String>,
    pub(super) enabled: HashSet<String>,
    pub(super) storm_registered: bool,
    pub(super) panels: Vec<ba_pybridge::Value>,
    pub(super) draw_spaces: HashSet<String>,
    pub(super) gpu: Option<ba_edit::python_draw::Offscreen>,
    pub(super) consoles: HashSet<String>,
    pub(super) bmeshes: Vec<Option<super::rna::mesh_edit::ScriptBMesh>>,
    pub(super) active_text_preset: Option<String>,
}

/// The program's references to the document: one number per data-block, record, collection or
/// root, for the whole run, so one data-block is one JavaScript object.
#[derive(Default)]
pub(super) struct Refs {
    list: Vec<RnaRef>,
    records: rustc_hash::FxHashMap<Handle, (u32, u8)>,
    object_layout: Option<(Arc<ba_blend::dna::Dna>, u16, ObjectLayout)>,
    pub(super) location_x_probe: Option<(f64, u64, usize, f32)>,
    object_columns: Vec<([f32; 3], Option<i16>)>,
    object_column_source: Option<(u64, std::sync::Weak<ba_blend::Blend<'static>>)>,
    ids: HashMap<Kind, u32>,
    children: HashMap<(Handle, String), u32>,
    pub(super) record_names: HashMap<Handle, Cow<'static, str>>,
    pub(super) mesh_float_columns: Vec<(Handle, String)>,
    fixed: [Option<u32>; 3],
}

#[derive(Clone, Copy)]
pub(super) struct ObjectLayout {
    pub(super) location: Option<usize>,
    pub(super) animation: Option<usize>,
    pub(super) object_type: Option<usize>,
}

impl Refs {
    pub(super) fn object_layout(&mut self, value: ba_blend::Value<'_>) -> ObjectLayout {
        let file = value.file();
        let sdna = value.sdna();
        if let Some((dna, cached_sdna, layout)) = &self.object_layout
            && *cached_sdna == sdna && std::ptr::eq(dna.as_ref(), file.dna())
        {
            return *layout;
        }
        let offset = |key, expected_size, expected_pointer| {
            value.path_layout(key).and_then(|(pos, size, pointer)| {
                (size == expected_size && pointer == expected_pointer).then_some(pos)
            })
        };
        let layout = ObjectLayout {
            location: offset("loc", 12, false),
            animation: offset("adt", 8, true),
            object_type: offset("type", 2, false),
        };
        self.object_layout = Some((file.dna_arc(), sdna, layout));
        layout
    }

    pub(super) fn location_stamp(engine: &NativeEngine) -> (u64, usize) {
        (engine.doc_generation(), std::ptr::from_ref(engine.document()) as usize)
    }

    pub(super) fn prepare_object_columns(&mut self, engine: &NativeEngine) {
        if !self.scanned_objects(engine) {
            self.object_columns.clear();
            self.object_column_source = Some((engine.doc_generation(), Arc::downgrade(&engine.document_arc())));
        }
    }

    pub(super) fn set_object_columns(&mut self, id: f64, location: [f32; 3], ty: Option<i16>) {
        let slot = id as usize;
        if self.object_columns.len() <= slot {
            self.object_columns.resize(slot + 1, ([f32::NAN; 3], None));
        }
        self.object_columns[slot] = (location, ty);
    }

    pub(super) fn scanned_objects(&self, engine: &NativeEngine) -> bool {
        let (rev, file) = Self::location_stamp(engine);
        self.object_column_source.as_ref().is_some_and(|(source_rev, source)| {
            *source_rev == rev && source.as_ptr() as usize == file
        })
    }

    pub(super) fn object_columns(&self, engine: &NativeEngine, id: f64) -> Option<([f32; 3], Option<i16>)> {
        if !self.scanned_objects(engine) || id < 0. || id.fract() != 0. {
            return None;
        }
        self.object_columns.get(id as usize).copied()
    }

    pub(super) fn reserve_records(&mut self, count: usize) {
        // A collection often introduces most of these records at once; a
        // second walk over the same records reserves nothing.
        let additional = count.saturating_sub(self.records.len());
        self.records.reserve(additional);
        self.list.reserve(additional);
    }

    pub(super) fn intern(&mut self, reference: RnaRef) -> f64 {
        self.intern_known(reference, "")
    }

    pub(super) fn intern_known(&mut self, reference: RnaRef, label: &str) -> f64 {
        let next = self.list.len() as u32;
        let slot = match &reference {
            RnaRef::Record(handle) => {
                let tag = match label { "Object" => 1, "Mesh" => 2, _ => 0 };
                let pair = self.records.entry(*handle).or_insert((next, 0));
                if tag != 0 { pair.1 = tag; }
                pair.0
            }
            RnaRef::Ids(kind) => *self.ids.entry(*kind).or_insert(next),
            RnaRef::Children(handle, key) => {
                *self.children.entry((*handle, key.clone())).or_insert(next)
            }
            RnaRef::Data => *self.fixed[0].get_or_insert(next),
            RnaRef::Context => *self.fixed[1].get_or_insert(next),
            RnaRef::Selected => *self.fixed[2].get_or_insert(next),
        };
        if slot == next {
            self.list.push(reference);
        }
        f64::from(slot)
    }

    pub(super) fn record_name(&self, handle: Handle) -> Option<&str> {
        self.record_names.get(&handle).map(Cow::as_ref).or_else(|| match self.records.get(&handle)?.1 {
            1 => Some("Object"),
            2 => Some("Mesh"),
            _ => None,
        })
    }

    pub(super) fn get(&self, id: f64) -> Result<RnaRef, ShimError> {
        self.get_ref(id).cloned()
    }

    pub(super) fn len(&self) -> usize {
        self.list.len()
    }

    pub(super) fn get_ref(&self, id: f64) -> Result<&RnaRef, ShimError> {
        if !id.is_finite() || id.fract() != 0. || !(0.0..=f64::from(u32::MAX)).contains(&id) {
            return Err(ShimError::invalid("invalid data handle"));
        }
        self.list
            .get(id as usize)
            .ok_or_else(|| ShimError::removed("unknown data handle"))
    }

    pub(super) fn record(&self, id: f64) -> Result<Handle, ShimError> {
        match self.get_ref(id)? {
            RnaRef::Record(handle) => Ok(*handle),
            _ => Err(ShimError::invalid("expected a data-block or record")),
        }
    }
}

/// What the run's calls cost and how the first failing one failed.
#[derive(Default)]
pub(super) struct Stats {
    pub(super) count: u64,
    pub(super) ms: f64,
    pub(super) commands: BTreeMap<String, (u64, u64, f64)>,
    pub(super) first_error: Option<Value>,
    pub(super) last_error: Option<(String, CommandError)>,
}

impl Stats {
    pub(super) fn record<T>(
        &mut self,
        cmd: &str,
        result: &Result<T, CommandError>,
        location: Option<(u32, u32)>,
        started: Instant,
    ) {
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        self.count += 1;
        self.ms += ms;
        let entry = self.commands.entry(cmd.to_string()).or_default();
        entry.0 += 1;
        entry.2 += ms;
        if let Err(error) = result {
            entry.1 += 1;
            if self.first_error.is_none() {
                let mut first =
                    json!({"command": cmd, "code": error.code.as_str(), "message": error.message});
                if let Some(hint) = &error.fix_hint {
                    first["fix_hint"] = json!(hint);
                }
                if let Some(details) = &error.details {
                    first["details"] = details.clone();
                }
                if let Some((line, column)) = location {
                    first["line"] = json!(line);
                    first["column"] = json!(column);
                }
                self.first_error = Some(first);
            }
            self.last_error = Some((format!("{cmd}: {}", error.message), error.clone()));
        }
    }
}

/// Everything a host function of the running program may reach.
pub(super) struct Run<'a> {
    pub(super) config: &'a ba_protocol::BaConfig,
    pub(super) background: bool,
    pub(super) engine: &'a mut NativeEngine,
    pub(super) commands: &'a mut dyn CommandHost,
    pub(super) cancel: Option<CancelCheck>,
    pub(super) budget: Arc<super::budget::Budget>,
    pub(super) policy: Policy,
    pub(super) jail: Arc<Jail>,
    pub(super) refs: Refs,
    pub(super) apidata_mains: super::rna::apidata::TempMains,
    pub(super) apidata_graphs: super::rna::apidata::ApiGraphs,
    pub(super) mesh_column: Option<super::rna::mesh_edit::BoundMeshColumn>,
    pub(super) scalar_property: Option<super::rna::BoundScalarProperty>,
    pub(super) bmeshes: Vec<Option<super::rna::mesh_edit::ScriptBMesh>>,
    pub(super) shapes: ba_native_script::ShapeArena,
    pub(super) shape_pending_pose: std::collections::HashMap<ba_core::dom::Handle, [f32; 16]>,
    pub(super) shape_pending_presentation: Option<Value>,
    pub(super) shape_bounds: super::shape::BoundsCache,
    pub(super) stats: Stats,
    pub(super) warnings: Vec<String>,
    pub(super) save_problems: Option<Value>,
    pub(super) files: Vec<String>,
    pub(super) previews: Vec<String>,
    /// The run wrote the document, or called something that may have: a failed run puts the
    /// document back.
    pub(super) touched: bool,
    /// A command that writes the scene ran: the result reports what changed, were it nothing.
    pub(super) wrote: bool,
    /// The last document generation reached using only successful imports.
    pub(super) import_generation: Option<u64>,
    /// The .blend files session.save wrote during the run: a rollback does not unsave them.
    pub(super) saved: Vec<String>,
    /// The document as it was before each operator with a script body now running, innermost
    /// last: one that fails is put back to it.
    pub(super) operators: Vec<ba_core::dom::Checkpoint>,
    pub(super) redo_operator: Option<Arc<super::ops::RedoOperator>>,
    pub(super) script_repeat: Option<Arc<super::ops::RedoOperator>>,
    /// The command that last replaced the open document during the run, if one did.
    pub(super) replaced: Option<serde_json::Value>,
    pub(super) max_array_length: u64,
    pub(super) max_heap_bytes: u64,
    /// The assets of each extension operation the run resolved, by its selector: an asset is
    /// read as it was pinned then.
    pub(super) asset_pins: HashMap<String, BTreeMap<String, ba_ext::AssetSpec>>,
    /// The properties (and elements, -1 for all of one) the program wrote since the frame last
    /// changed: each reads back as written, not as animated.
    pub(super) held: HashSet<(Handle, String, i32)>,
    /// Written properties that gained a driver, which sets them from the next update on.
    pub(super) driven_writes: HashSet<(Handle, String)>,
    // Authored Action edits do not change the evaluated curves before the graph consumes their tag.
    pub(super) pending_actions: HashMap<u64, (ba_core::dom::Checkpoint, bool)>,
    /// The document at the last clean baseline (run start or non-copy save/open/reset).
    pub(super) clean: ba_core::dom::Checkpoint,
    /// Per-object mode set via `bpy.ops.object.mode_set` during this run (default `"OBJECT"`).
    pub(super) modes: HashMap<u64, String>,
    /// Written scalar values since the last frame_set/update, and values overwritten by evaluation.
    pub(super) held_values: HashMap<(Handle, String, i32), f64>,
    pub(super) clobbered: HashMap<(Handle, String, i32), f64>,
    pub(super) clobber_events: Vec<(String, String, i32, f64, f64, f64)>,
}

impl Run<'_> {
    pub(super) fn run_file_import<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<T, CommandError>,
    ) -> Result<T, CommandError> {
        let contiguous = self.import_generation == Some(self.engine.doc_generation());
        let result = run(self);
        if result.is_ok() {
            self.import_generation = contiguous.then(|| self.engine.doc_generation());
        }
        result
    }

    pub(super) fn flush_rna_scalars(&mut self) -> ba_core::dom::Result<()> {
        self.flush_mesh_float_column()?;
        self.flush_scalar_property()
    }

    pub(super) fn flush_keyframes(&mut self) -> ba_core::dom::Result<()> {
        self.engine.flush_pending_keyframes()
    }

    pub(super) fn keyframe_value_is_held(&self, handle: Handle, path: &str, index: i32) -> bool {
        if self.held.is_empty() { return false; }
        let key = path.to_owned();
        self.held.contains(&(handle, key.clone(), -1))
            || (index >= 0 && self.held.contains(&(handle, key, index)))
    }

    /// Whether the run was cancelled or used its budget: every host call ends it then.
    pub(super) fn cancelled(&self) -> bool {
        self.budget.spent() || self.cancel.as_ref().is_some_and(|check| check())
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.commands
            .is_dirty(self.engine)
            .unwrap_or_else(|| self.engine.authored_changed_since(&self.clean))
    }

    pub(super) fn object_mode(&self, handle: Handle) -> &str {
        let record = self.engine.value(handle).ok();
        if record.is_some_and(|v| v.ptr("id.lib") != 0) {
            if let Some(mode) = self.modes.get(&handle.old()) {
                return mode.as_str();
            }
        }
        match record.map_or(0, |v| v.int("mode")) {
            1 => "EDIT",
            2 => "SCULPT",
            4 => "VERTEX_PAINT",
            8 => "WEIGHT_PAINT",
            16 => "TEXTURE_PAINT",
            32 => "PARTICLE_EDIT",
            64 => "POSE",
            256 => "PAINT_GREASE_PENCIL",
            512 => "SCULPT_GREASE_PENCIL",
            1024 => "WEIGHT_GREASE_PENCIL",
            2048 => "VERTEX_GREASE_PENCIL",
            4096 => "SCULPT_CURVES",
            _ => "OBJECT",
        }
    }
}

thread_local! {
    static ACTIVE: Cell<*mut Run<'static>> = const { Cell::new(std::ptr::null_mut()) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

thread_local! {
    static JAIL: std::cell::RefCell<Option<Arc<Jail>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn with_jail<T>(jail: Arc<Jail>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<Jail>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            JAIL.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(JAIL.with(|slot| slot.borrow_mut().replace(jail)));
    f()
}

/// The file roots of the program running on this thread: a command the program calls reads and
/// writes its files under them, as the program's own `fs` does. None outside a run.
pub fn active_jail() -> Option<Arc<Jail>> {
    JAIL.with(|slot| slot.borrow().clone())
}

/// Whether a program is running on this thread.
pub fn in_script() -> bool {
    DEPTH.with(Cell::get) > 0
}

pub(super) fn can_run_open_text() -> bool {
    DEPTH.with(Cell::get) == 1 && ACTIVE.with(|active| active.get().is_null())
}

pub(super) fn nested_script() -> bool {
    DEPTH.with(Cell::get) > 1
}

/// Run `f` with `run` as this thread's run: its host functions find it through [`with_run`].
pub(super) fn enter<R>(run: &mut Run<'_>, f: impl FnOnce() -> R) -> R {
    struct Leave(*mut Run<'static>);
    impl Drop for Leave {
        fn drop(&mut self) {
            ACTIVE.with(|active| active.set(self.0));
            DEPTH.with(|depth| depth.set(depth.get() - 1));
        }
    }
    let pointer = std::ptr::from_mut(run).cast::<Run<'static>>();
    let _leave = Leave(ACTIVE.with(|active| active.replace(pointer)));
    DEPTH.with(|depth| depth.set(depth.get() + 1));
    f()
}

/// `f` with the run on this thread, or None when there is none or a host function is already
/// using it (a call made from inside another host call).
pub(super) fn with_run<R>(f: impl FnOnce(&mut Run<'_>) -> R) -> Option<R> {
    struct Restore(*mut Run<'static>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.with(|active| active.set(self.0));
        }
    }
    // Taken, not copied: while `f` holds the reference no other call can make a second one.
    let pointer = ACTIVE.with(|active| active.replace(std::ptr::null_mut()));
    if pointer.is_null() {
        return None;
    }
    let _restore = Restore(pointer);
    // SAFETY: `enter` stored this pointer from an exclusive borrow that it holds until it
    // returns, and clears it on the way out (an unwind included), so the run outlives every
    // use here. The slot is thread-local and was emptied above, so this is the only reference
    // made from it until `_restore` puts it back.
    let run = unsafe { &mut *pointer };
    Some(f(run))
}
