//! The compiled units of a VM: finding and making them, running one, and handing back to the interpreter where one left.
#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::Module as _;
use rustc_hash::{FxHashMap, FxHashSet};

use super::work::{self, Inbox, Job, Made};
use super::{Entered, helpers};
use crate::bytecode::FuncProto;
use crate::object::Kind;
use crate::value::{Id, Slot, Value};
use crate::vm::{Frame, FrameKind, Handler, MAX_DEPTH, NO_YIELD, Vm};

/// What code returns instead of a value (none of these is a value's bits: see `Slot::TOMBSTONE`). `LEFT`: it left in
/// the middle, and `Jit::records` says where. `RETRY`: nothing was done.
pub(super) const LEFT: u64 = 0xffff_0000_0000_0002;
pub(super) const RETRY: u64 = 0xffff_0000_0000_0003;
/// `helpers::step_array`'s end.
pub(super) const STEP_DONE: u64 = 0xffff_0000_0000_0004;

pub(super) type Code = unsafe extern "C" fn(*mut Vm, *mut Slot, i64, *mut Cell) -> u64;

/// Free value slots a unit is entered with above what it needs itself, for the units it calls.
const ROOM: usize = 1 << 14;
/// Native stack the code leaves to the helpers it calls, and what compiling asks for.
const NATIVE_ROOM: usize = 96 << 10;
const COMPILE_ROOM: usize = 224 << 10;
/// Times an instruction may leave a unit before the unit is made again without what it assumed there: twice as many
/// after every `REMAKES` times it was.
const PATIENCE: u32 = 8;
const REMAKES: u32 = 6;
/// Units of one function compiled for one closure each; calls of more closures share one unit.
const CLOSURES: u32 = 12;
/// Runs of a unit in a row that leave with next to nothing done before it is given up.
const IDLE: u32 = 400;
/// Instructions that are next to nothing.
const NEAR: u32 = 12;
/// Machine code functions of a VM.
const MAX_UNITS: usize = 4000;
/// Turns until the interpreter asks again for a unit that is being made, or may not be made yet.
const WAIT: u32 = 100;
/// The run spends at most this and one part in `SHARE` of its time on preparing units.
const START: Duration = Duration::from_millis(2);
const SHARE: u32 = 10;

/// A place code is entered: a function, for one closure's upvalues or for any closure's, at an instruction.
#[repr(C)]
pub(super) struct Cell {
    pub code: Code,
    /// Value slots the code writes, from its frame's callee on.
    pub need: u64,
    pub func: Arc<FuncProto>,
    /// The upvalues the code is for; read from the callee when `None`.
    pub upvals: Option<Arc<[u32]>>,
    pub pc: u32,
    /// Operands on the stack at `pc`.
    pub depth: u32,
    /// The frame's exception handlers at `pc`.
    pub handlers: Vec<Handler>,
    state: State,
    /// How often it was wanted while it was being made.
    wanted: Arc<AtomicU32>,
    remakes: u32,
    /// Runs in a row that left having done next to nothing.
    idle: u32,
}

impl Cell {
    /// Whether there never is code for it.
    pub(super) fn dead(&self) -> bool {
        self.state == State::Never
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    New,
    /// Being made (see `work`).
    Coming,
    Ready,
    Never,
}

/// How a slot's value is written back.
#[derive(Clone, Copy, Debug)]
pub(super) enum Back {
    /// Stored as raw double bits, whose NaN may be any.
    Num,
    /// Stored as an `i32`.
    Int,
    /// Stored as a byte.
    Bool,
    /// Not stored: this.
    Is(u64),
}

pub(super) struct FrameAt {
    /// The slot of its callee, counted from the unit's own callee.
    pub at: u32,
    pub pc: u32,
    pub argc: u32,
    pub handlers: Vec<Handler>,
}

/// Where code left, and how the interpreter's state is made from what it stored.
pub(super) struct Exit {
    pub cell: usize,
    pub frames: Vec<FrameAt>,
    pub slots: Vec<(u32, Back)>,
    pub len: u32,
    /// The function and instruction that left, and whether it assumed something there; `None` when leaving there is
    /// how things are (fuel, or a callee that left).
    pub site: Option<(usize, u32)>,
    /// Whether it assumed what the instruction met since its first assumption failed.
    pub again: bool,
    /// The arguments of the call it was in, when the callee left.
    pub argc: u32,
    pub count: u32,
}

/// How an instruction whose assumption kept failing is compiled.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Doubt {
    /// Without assumptions, for now.
    Watched,
    /// For what it met since.
    Again,
    /// Without assumptions.
    Settled,
}

/// Counts what a general instruction meets.
pub(super) struct Site {
    count: u32,
    cell: usize,
    at: (usize, u32),
}

/// After how many runs a general instruction's value is taken for the usual one, and after how many its unit is made
/// again for it.
const SEE: u32 = 30;
const REMAKE: u32 = 120;

pub(crate) struct Jit {
    pub on: bool,
    /// The interpreter runs the next instruction itself.
    pub skip: bool,
    /// Something units assume may have changed: they are all dropped before the next runs.
    pub stale: bool,
    ready: bool,
    /// Whether the run stops for a suspend (see `Vm::run_frames`): code checks for one then.
    pub(super) resumable: bool,
    pub(super) stack_end: *mut Slot,
    pub(super) native_end: usize,
    pub(super) records: Vec<(u32, *mut Slot)>,
    pub(super) exits: Vec<Exit>,
    #[allow(clippy::vec_box)]
    cells: Vec<Box<Cell>>,
    index: FxHashMap<(usize, usize, u32), usize>,
    /// The first closure's upvalues seen for each function, and how many closures got units of their own.
    first: FxHashMap<usize, (usize, u32)>,
    /// Instructions whose assumptions kept failing.
    pub(super) plain: FxHashMap<(usize, u32), Doubt>,
    /// What general instructions met, for those the compiler knew no value for.
    pub(super) seen: FxHashMap<(usize, u32), Slot>,
    #[allow(clippy::vec_box)]
    pub(super) sites: Vec<Box<Site>>,
    /// Objects the code names.
    pub(super) pinned: FxHashSet<Id>,
    /// The code, keeping what it names alive.
    pub(super) kept: Vec<Arc<FuncProto>>,
    pub(super) module: Option<Module>,
    pub(super) units: usize,
    /// Where units being made arrive, and how many still do.
    inbox: Inbox,
    coming: usize,
    /// Whether the run waits for units instead: what runs compiled then depends on the program alone.
    wait: bool,
    /// When the first unit was asked for, and the time spent on preparing them since.
    began: Option<Instant>,
    spent: Duration,
    /// Places nothing is compiled for.
    never: FxHashSet<(usize, u32)>,
    pub(super) infos: FxHashMap<usize, Arc<super::analysis::Info>>,
    base_writes: u64,
    drops: u32,
}

/// The code memory, freed with the VM.
pub(super) struct Module(pub Option<JITModule>);

impl Drop for Module {
    fn drop(&mut self) {
        if let Some(m) = self.0.take() {
            // No code of it is running: units run only below `Vm::jit_enter`.
            unsafe { m.free_memory() }
        }
    }
}

// The raw pointers are into the VM that owns this, used only while it runs.
unsafe impl Send for Jit {}
unsafe impl Sync for Jit {}

impl Default for Jit {
    fn default() -> Jit {
        // Whether there is compiled code, and whether runs wait for it, for tests.
        static MODE: std::sync::LazyLock<(bool, bool)> = std::sync::LazyLock::new(|| {
            let set = std::env::var_os("BAKU_SCRIPT_JIT");
            let is = |v: &str| set.as_ref().is_some_and(|s| s == v);
            (!is("0") && super::compile::layout().is_some(), is("wait"))
        });
        Jit {
            on: MODE.0,
            skip: false,
            stale: false,
            ready: false,
            resumable: false,
            stack_end: std::ptr::null_mut(),
            native_end: 0,
            records: Vec::new(),
            exits: Vec::new(),
            cells: Vec::new(),
            index: FxHashMap::default(),
            first: FxHashMap::default(),
            plain: FxHashMap::default(),
            seen: FxHashMap::default(),
            sites: Vec::new(),
            pinned: FxHashSet::default(),
            kept: Vec::new(),
            module: None,
            units: 0,
            inbox: Inbox::default(),
            coming: 0,
            wait: MODE.1,
            began: None,
            spent: Duration::ZERO,
            never: FxHashSet::default(),
            infos: FxHashMap::default(),
            base_writes: 0,
            drops: 0,
        }
    }
}

impl Jit {
    /// The objects the collector keeps for the code.
    pub(crate) fn pins(&self) -> impl Iterator<Item = Id> + '_ {
        self.pinned.iter().copied()
    }

    /// Drops all code. Nothing of it may be running.
    fn clear(&mut self) {
        self.records.clear();
        self.exits.clear();
        self.cells.clear();
        self.index.clear();
        self.first.clear();
        self.pinned.clear();
        self.plain.clear();
        self.seen.clear();
        self.sites.clear();
        self.kept.clear();
        self.never.clear();
        self.infos.clear();
        self.module = None;
        self.units = 0;
        self.inbox = Inbox::default();
        self.coming = 0;
        self.stale = false;
    }

    fn cell(&mut self, func: &Arc<FuncProto>, upvals: Option<&Arc<[u32]>>, pc: u32) -> usize {
        let key = (
            Arc::as_ptr(func) as usize,
            upvals.map_or(0, |u| u.as_ptr() as usize),
            pc,
        );
        let cells = &mut self.cells;
        *self.index.entry(key).or_insert_with(|| {
            cells.push(Box::new(Cell {
                code: helpers::stub,
                need: 0,
                func: func.clone(),
                upvals: upvals.cloned(),
                pc,
                depth: 0,
                handlers: Vec::new(),
                state: State::New,
                wanted: Arc::default(),
                remakes: 0,
                idle: 0,
            }));
            cells.len() - 1
        })
    }

    /// The cell calls of a known closure go through.
    pub(super) fn call_cell(&mut self, func: &Arc<FuncProto>, upvals: &Arc<[u32]>) -> *mut Cell {
        let key = Arc::as_ptr(func) as usize;
        let at = upvals.as_ptr() as usize;
        let known = self.index.contains_key(&(key, at, 0));
        let seen = self.first.entry(key).or_insert((at, 0));
        let own = known || seen.1 < CLOSURES;
        if own && !known {
            seen.1 += 1;
        }
        let i = self.cell(func, own.then_some(upvals), 0);
        &mut *self.cells[i]
    }

    /// The cell calls of any closure of `func` go through.
    pub(super) fn any_cell(&mut self, func: &Arc<FuncProto>) -> *mut Cell {
        let i = self.cell(func, None, 0);
        &mut *self.cells[i]
    }

    /// Has the unit of a cell made again when it is next entered.
    fn remake(&mut self, ci: usize) {
        let cell = &mut self.cells[ci];
        cell.remakes += 1;
        if cell.state != State::Ready {
            return;
        }
        cell.state = State::New;
        cell.code = helpers::stub;
    }

    /// Where a general instruction at `at` in the unit of `cell` counts what it meets.
    pub(super) fn site(&mut self, cell: usize, at: (usize, u32)) -> *mut Site {
        self.sites.push(Box::new(Site { count: 0, cell, at }));
        &mut **self.sites.last_mut().expect("just pushed")
    }

    /// A general instruction met `s`.
    pub(super) unsafe fn met(&mut self, site: *mut Site, s: Slot) {
        if site.is_null() {
            return;
        }
        // One of `sites`, which live as long as the code.
        let t = unsafe { &mut *site };
        t.count += 1;
        if t.count == SEE {
            if let Some(id) = s.obj() {
                self.pinned.insert(id);
            }
            self.seen.insert(t.at, s);
            if let Some(d @ Doubt::Watched) = self.plain.get_mut(&t.at) {
                *d = Doubt::Again;
            }
        } else if t.count == REMAKE {
            self.remake(t.cell);
        }
    }

    /// Puts the units that arrived in place.
    fn receive(&mut self) {
        for made in self.inbox.take() {
            self.coming -= 1;
            self.place(made);
        }
    }

    /// Puts a unit in place; whether its cell has code now.
    fn place(&mut self, made: Made) -> bool {
        let code = made.code.and_then(|(bytes, align, relocs)| {
            let module = self.module.as_mut()?.0.as_mut()?;
            module
                .define_function_bytes(made.id, align, &bytes, &relocs)
                .ok()?;
            module.finalize_definitions().ok()?;
            let p = module.get_finalized_function(made.id);
            // The code follows `compile::unit_signature`, which is `Code`'s.
            Some(unsafe { std::mem::transmute::<*const u8, Code>(p) })
        });
        let cell = &mut self.cells[made.cell];
        let Some(code) = code else {
            cell.state = State::Never;
            return false;
        };
        cell.code = code;
        cell.need = u64::from(made.need);
        cell.state = State::Ready;
        true
    }

    /// Whether the run may stop for preparing a unit now.
    fn affords(&mut self) -> bool {
        let began = *self.began.get_or_insert_with(Instant::now);
        self.wait || self.spent <= START + began.elapsed() / SHARE
    }

    pub(super) fn module(&mut self) -> Option<&mut JITModule> {
        if self.module.is_none() {
            let isa = super::compile::isa()?;
            let builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
            self.module = Some(Module(Some(JITModule::new(builder))));
        }
        self.module.as_mut().and_then(|m| m.0.as_mut())
    }
}

/// Whether a frame of `func` can be compiled or called by compiled code: a plain call, whose frame needs nothing beyond
/// its slots.
pub(super) fn callable(func: &FuncProto) -> bool {
    func.class == 0 && !func.is_async && !func.is_generator && !func.needs_extra
}

impl Vm {
    /// Drops all compiled code and what it pins.
    pub(crate) fn jit_reset(&mut self) {
        self.jit.clear();
    }

    /// Whether this run may use compiled code at all, asked once.
    fn jit_setup(&mut self) -> bool {
        self.jit.ready = true;
        if self.limits.max_steps.is_some()
            || self.roundtrip_every != 0
            || self.gc.max_array_len > i32::MAX as u32
            || crate::collector::stress()
        {
            self.jit.on = false;
        }
        self.jit.on
    }

    /// Runs the code for the top frame, whose function is `func`, at `pc`, if there is or can be some.
    #[inline(never)]
    pub(crate) fn jit_enter(
        &mut self,
        fi: usize,
        func: &FuncProto,
        pc: usize,
        resumable: bool,
    ) -> Entered {
        if !self.jit.ready && !self.jit_setup() {
            return Entered::Stay;
        }
        if self.jit.stale || self.jit.base_writes != self.heap.base_writes() {
            let wrote = self.jit.units != 0 && self.jit.base_writes != self.heap.base_writes();
            self.jit.clear();
            self.jit.base_writes = self.heap.base_writes();
            if wrote {
                self.jit.drops += 1;
                if self.jit.drops > 40 {
                    self.jit.on = false;
                    return Entered::Stay;
                }
            }
        }
        if self.jit.inbox.any() {
            self.jit.receive();
        }
        if func.is_generator
            || func.needs_extra
            || self.replay_meter.is_some()
            || self
                .jit
                .never
                .contains(&(func as *const FuncProto as usize, pc as u32))
        {
            return Entered::Stay;
        }
        let base = self.frames[fi].base;
        let depth = self.stack.len() - base - func.nlocals as usize;
        let ci = {
            let f = &self.frames[fi];
            let key = Arc::as_ptr(&f.func) as usize;
            let up = f.upvals.as_ptr() as usize;
            let own = self.jit.first.entry(key).or_insert((up, 1)).0 == up;
            // Code for any closure reads the upvalues from the callee's slot.
            if !own
                && !self.stack[base - 2].obj().is_some_and(|id| {
                    matches!(&self.heap[id as usize].kind, Kind::Closure(c)
                        if Arc::ptr_eq(&c.proto, &f.func) && Arc::ptr_eq(&c.upvals, &f.upvals))
                })
            {
                return Entered::Stay;
            }
            let (func, upvals) = (f.func.clone(), f.upvals.clone());
            self.jit.cell(&func, own.then_some(&upvals), pc as u32)
        };
        match self.jit.cells[ci].state {
            State::Never => {
                let at = func as *const FuncProto as usize;
                self.jit.never.insert((at, pc as u32));
                return Entered::Stay;
            }
            State::Coming => {
                self.jit.cells[ci].wanted.fetch_add(1, Ordering::Relaxed);
                func.meta.hot.cool(WAIT);
                return Entered::Stay;
            }
            State::New => {
                self.jit.cells[ci].depth = depth as u32;
                let from = self.frames[fi].hbase as usize;
                self.jit.cells[ci].handlers = self.handlers[from..].to_vec();
                let at = unsafe { self.stack.as_ptr().add(base) };
                if !self.jit_compile(ci, at) {
                    func.meta.hot.cool(WAIT);
                    return Entered::Stay;
                }
            }
            State::Ready => {}
        }
        let cell: *mut Cell = &mut *self.jit.cells[ci];
        if self.jit.cells[ci].depth as usize != depth
            || self.jit.cells[ci].handlers != self.handlers[self.frames[fi].hbase as usize..]
        {
            return Entered::Stay;
        }
        let need = base + self.jit.cells[ci].need as usize + ROOM;
        if self.stack.capacity() < need {
            self.stack.reserve(need + need / 2 - self.stack.len());
        }
        self.jit.resumable = resumable;
        self.jit.records.clear();
        let left = self.stack_remaining();
        if left < NATIVE_ROOM * 2 {
            return Entered::Stay;
        }
        let probe = 0u8;
        self.jit.native_end = (&probe as *const u8 as usize) - (left - NATIVE_ROOM);
        let start = self.stack.as_mut_ptr();
        self.jit.stack_end = unsafe { start.add(self.stack.capacity()) };
        let limit = (MAX_DEPTH as i64) - self.frames.len() as i64;
        let budget = self.budget;
        let vm: *mut Vm = self;
        let r = unsafe { ((*cell).code)(vm, start.add(base), limit, cell) };
        match r {
            RETRY => Entered::Stay,
            LEFT => {
                // Whether it left by itself, a few instructions from where it was entered. A callee that leaves is
                // no reason to give up its caller, nor is one that is not there yet.
                let at_once = self.jit.coming == 0
                    && budget - self.budget <= 3
                    && matches!(self.jit.records[..], [(e, _)] if {
                        let e = &self.jit.exits[e as usize];
                        e.cell == ci
                            && matches!(e.frames[..], [FrameAt { pc: to, .. }]
                                if to.wrapping_sub(pc as u32) < NEAR)
                    });
                let cell = &mut self.jit.cells[ci];
                if !at_once {
                    cell.idle = 0;
                } else {
                    cell.idle += 1;
                    if cell.idle > IDLE {
                        cell.state = State::Never;
                        cell.code = helpers::stub;
                    }
                }
                self.jit_restore(fi);
                self.jit.skip = true;
                Entered::Again
            }
            v => {
                self.jit.cells[ci].idle = 0;
                // `Op::Return` of a plain frame.
                let frame = self.frames.pop().expect("frame");
                self.stack.truncate(frame.base - 2);
                self.handlers.truncate(frame.hbase as usize);
                let is_base = frame.is_base;
                self.retire_frame(frame);
                if is_base {
                    return Entered::Return(Slot(v));
                }
                self.stack.push(Slot(v));
                Entered::Again
            }
        }
    }

    /// Makes the frames and stack the interpreter would have where the code left.
    fn jit_restore(&mut self, fi: usize) {
        let records = std::mem::take(&mut self.jit.records);
        let start = self.stack.as_mut_ptr();
        let at = |base: *mut Slot| unsafe { base.offset_from(start) as usize - 2 };
        for &(e, base) in &records {
            let first = at(base);
            for &(i, back) in &self.jit.exits[e as usize].slots {
                // Within the capacity `jit_enter` or the unit's own entry checked.
                let slot = unsafe { &mut *start.add(first + i as usize) };
                *slot = match back {
                    Back::Num => Slot::num(f64::from_bits(slot.0)),
                    Back::Int => Slot::finite(slot.0 as u32 as i32 as f64),
                    Back::Bool => Slot::bool(slot.0 as u8 != 0),
                    Back::Is(bits) => Slot(bits),
                };
            }
        }
        let (e, base) = records[0];
        let len = at(base) + self.jit.exits[e as usize].len as usize;
        // Every slot below was the interpreter's own or was written by an exit: each unit's exit covers its frames
        // whole, up to the callee of the next.
        unsafe { self.stack.set_len(len) };
        let mut argc = 0;
        for (n, &(e, base)) in records.iter().rev().enumerate() {
            let first = at(base);
            let exits = std::mem::take(&mut self.jit.exits);
            let exit = &exits[e as usize];
            for (i, f) in exit.frames.iter().enumerate() {
                if n == 0 && i == 0 {
                    self.frames[fi].pc = f.pc as usize;
                    self.handlers.truncate(self.frames[fi].hbase as usize);
                } else {
                    let argc = if i == 0 { argc } else { f.argc };
                    self.jit_frame(first + f.at as usize, argc, f.pc as usize);
                }
                self.handlers.extend_from_slice(&f.handlers);
            }
            argc = exit.argc;
            self.jit.exits = exits;
        }
        self.jit_left(records[0].0);
        self.jit.records = records;
        self.jit.records.clear();
    }

    /// Pushes the frame of the closure at `stack[at]`, as `push_closure_frame` would have.
    fn jit_frame(&mut self, at: usize, argc: u32, pc: usize) {
        let Some(id) = self.stack[at].obj() else {
            unreachable!("a frame's callee is a closure");
        };
        let Kind::Closure(c) = &self.heap[id as usize].kind else {
            unreachable!("a frame's callee is a closure");
        };
        let (func, upvals) = (c.proto.clone(), c.upvals.clone());
        let hbase = self.handlers.len() as u32;
        let frame = Frame {
            func,
            pc,
            base: at + 2,
            upvals,
            hbase,
            extra: Box::default(),
            argc,
            kind: FrameKind::Normal,
            is_base: false,
            yield_pc: NO_YIELD,
            depth: 0,
        };
        let frame = match self.spare_frames.pop() {
            Some(mut f) => {
                *f = frame;
                f
            }
            None => Box::new(frame),
        };
        self.push_frame(frame);
    }

    /// Counts an exit; one that keeps happening has its unit made again without what it assumed there.
    fn jit_left(&mut self, e: u32) {
        let exit = &mut self.jit.exits[e as usize];
        let Some(site) = exit.site else { return };
        exit.count += 1;
        let (ci, again, count) = (exit.cell, exit.again, exit.count);
        let doublings = self.jit.cells[ci].remakes / REMAKES;
        if count < PATIENCE << doublings.min(24) {
            return;
        }
        // Where another unit's exits changed it since, this one is only out of date.
        match self.jit.plain.get(&site) {
            None => self.jit.plain.insert(site, Doubt::Watched),
            Some(Doubt::Again) if again => self.jit.plain.insert(site, Doubt::Settled),
            Some(_) => None,
        };
        self.jit.remake(ci);
    }

    /// Compiles `cell` for the frame at `base`, or has it compiled; whether there is code now.
    fn jit_compile(&mut self, ci: usize, base: *const Slot) -> bool {
        if self.stack_remaining() < COMPILE_ROOM
            || self.jit.units >= MAX_UNITS
            || !self.jit.affords()
        {
            return false;
        }
        let start = Instant::now();
        self.heap.settle();
        let cell: *mut Cell = &mut *self.jit.cells[ci];
        // The cell is boxed and stays where it is; compiling adds cells but drops none.
        let made = unsafe { super::compile::compile(self, &*cell, ci, base) };
        self.jit.spent += start.elapsed();
        let jit = &mut self.jit;
        let cell = &mut jit.cells[ci];
        let Some((ctx, id, need)) = made else {
            cell.state = State::Never;
            return false;
        };
        jit.units += 1;
        cell.state = State::Coming;
        cell.wanted = Arc::default();
        let (wanted, to) = (cell.wanted.clone(), jit.inbox.0.clone());
        let job = Job {
            cell: ci,
            need,
            id,
            ctx,
            wanted,
            to,
        };
        if !jit.wait {
            match work::submit(job) {
                Ok(()) => jit.coming += 1,
                // Without a thread to make it there is no code.
                Err(_) => cell.state = State::Never,
            }
            return false;
        }
        jit.place(work::make(job))
    }

    /// `jit_compile` for a call from compiled code, whose arguments are at `base`.
    pub(super) fn jit_compile_call(&mut self, cell: *mut Cell, base: *mut Slot) -> bool {
        if self.jit.inbox.any() {
            self.jit.receive();
        }
        // One of `cells`, which only `clear` drops.
        match unsafe { (*cell).state } {
            State::New => {}
            State::Ready => return true,
            State::Coming => {
                unsafe { (*cell).wanted.fetch_add(1, Ordering::Relaxed) };
                return false;
            }
            State::Never => return false,
        }
        let Some(ci) = self.jit.cells.iter().position(|c| std::ptr::eq(&**c, cell)) else {
            return false;
        };
        self.jit_compile(ci, base)
    }
}

/// Whether the built-in `f` only computes on, or stores into, what it is given, as long as no argument is an object
/// whose conversion could call the program: compiled code may call it.
pub(super) fn pure_native(vm: &Vm, id: Id) -> bool {
    let std = &vm.realm;
    let Kind::Native { name, .. } = vm.heap[id as usize].kind else {
        return false;
    };
    let on = |proto: Id, names: &[&str]| {
        names.iter().any(|n| {
            vm.atoms.lookup(n).is_some_and(|a| {
                a == name
                    && vm.heap[proto as usize]
                    .props
                    .get(a, &vm.shapes)
                    .is_some_and(|v| matches!(v, Value::Obj(o) if o == id))
            })
        })
    };
    crate::builtins::typed::scalar_view_call(vm, id)
        || on(std.map_proto, &["get", "has", "set", "delete"])
        || on(std.set_proto, &["has", "add", "delete"])
        || on(std.array_proto, &["pop"])
        || on(
            std.string_proto,
            &["charCodeAt", "charAt", "slice", "substring", "indexOf"],
        )
}
