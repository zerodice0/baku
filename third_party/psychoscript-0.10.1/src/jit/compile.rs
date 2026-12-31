//! Bytecode to machine code, with what each value is known to be carried along every path (`State`).
//!
//! Instructions are read in order from the unit's entry. A value starts as the word on the stack (`Ty::Word`) together
//! with what that word was when compiling, which is what the code guesses it will be; the first instruction that needs a
//! number, an array or a certain closure checks for it once and knows it from there on. Where paths meet, the meeting
//! block gets a version for what is known (`Version`): loops get a few, so that what the first turn checked is known in
//! the turns after it, and anything beyond that is merged into what all paths have in common.
#![allow(unsafe_code)]

use std::collections::BTreeMap;
use std::mem::offset_of;
use std::sync::{Arc, LazyLock};

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::{F64, I8, I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, InstBuilder, MemFlagsData, SigRef, Signature, Type, Value,
};
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Module as _};
use rustc_hash::FxHashMap;

use super::analysis::{self, Info};
use super::helpers;
use super::unit::{Back, Cell, Doubt, Exit, FrameAt, Jit, LEFT, RETRY};
use crate::builtins::bytes::Elem;
use crate::bytecode::FuncProto;
use crate::object::{Kind, Obj};
use crate::value::{Id, Slot};
use crate::vm::Handler;
use crate::vm::Vm;

/// The target compiled for: this machine.
pub(super) fn isa() -> Option<OwnedTargetIsa> {
    static ISA: LazyLock<Option<OwnedTargetIsa>> = LazyLock::new(|| {
        let mut flags = settings::builder();
        for (k, v) in [
            ("use_colocated_libcalls", "false"),
            ("is_pic", "false"),
            ("opt_level", "speed"),
            // This on-demand tier should not keep the backtracking allocator's
            // scratch resident while scripts continue running.
            ("regalloc_algorithm", "single_pass"),
            (
                "enable_verifier",
                if cfg!(debug_assertions) {
                    "true"
                } else {
                    "false"
                },
            ),
        ] {
            flags.set(k, v).ok()?;
        }
        cranelift_native::builder()
            .ok()?
            .finish(settings::Flags::new(flags))
            .ok()
    });
    ISA.clone()
}

/// Where the standard library keeps things in a `Vec` and an `Arc<[u32]>`, which it does not promise: found by looking.
pub(super) struct Layout {
    pub vec_ptr: i32,
    pub vec_len: i32,
    /// The pointer word of an `Arc<[u32]>`, and the elements' offset from it.
    pub arc_ptr: i32,
    pub arc_data: i32,
}

/// The payload of every `Kind` read here starts one word in.
const PAYLOAD: i32 = 8;

pub(super) fn tag(k: &Kind) -> u8 {
    // `Kind` is `repr(u8)`: its tag comes first.
    unsafe { *(k as *const Kind).cast::<u8>() }
}

fn props_tag(p: &crate::object::Props) -> u8 {
    // As `Kind`.
    unsafe { *(p as *const crate::object::Props).cast::<u8>() }
}

pub(super) fn layout() -> Option<&'static Layout> {
    static LAYOUT: LazyLock<Option<Layout>> = LazyLock::new(|| {
        let word = |p: *const u8, i: usize| unsafe { p.cast::<usize>().add(i).read_unaligned() };
        let mut v: Vec<Slot> = Vec::with_capacity(13);
        v.extend([Slot::UNDEF; 5]);
        if size_of::<Vec<Slot>>() != 24 || size_of::<Vec<Vec<Obj>>>() != 24 {
            return None;
        }
        let at = (&raw const v).cast::<u8>();
        let find = |x: usize| (0..3).position(|i| word(at, i) == x).map(|i| i as i32 * 8);
        let (ptr, len) = (find(v.as_ptr() as usize)?, find(5)?);
        let a: Arc<[u32]> = [1, 2, 3].into_iter().collect();
        let at = (&raw const a).cast::<u8>();
        let data = a.as_ptr() as usize;
        let i = (0..2).find(|&i| (8..=64).contains(&data.wrapping_sub(word(at, i))))?;
        let l = Layout {
            vec_ptr: ptr,
            vec_len: len,
            arc_ptr: i as i32 * 8,
            arc_data: (data - word(at, i)) as i32,
        };
        // An array, a buffer's bytes and a typed array's box are where `repr(u8)` says.
        let first = v.as_ptr() as usize;
        let k = Kind::Array(v);
        let p = (&raw const k).cast::<u8>();
        let array = word(p, (PAYLOAD + l.vec_ptr) as usize / 8) == first;
        let b: Vec<u8> = vec![1, 2, 3];
        let first = b.as_ptr() as usize;
        let k = Kind::Storage(b);
        let p = (&raw const k).cast::<u8>();
        let bytes = word(p, (PAYLOAD + l.vec_ptr) as usize / 8) == first
            && word(p, (PAYLOAD + l.vec_len) as usize / 8) == 3;
        (array && bytes).then_some(l)
    });
    LAYOUT.as_ref()
}

/// What is known of a value.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Ty {
    /// Nothing reads it any more.
    Dead,
    /// These bits (`Sv::k`).
    Const,
    /// A whole number: `a` is an `i32`.
    Int,
    /// A number: `a` is an `f64`.
    Num,
    /// `a` is 0 or 1 in an `i8`.
    Bool,
    /// Anything: `a` is the slot's word.
    Word,
    /// An object past the fresh runtime's, of the kind with this tag: `a` is the slot's word, `b` its address.
    Obj(u8),
    /// A typed array: `a` is the slot's word, `b` the address of its first element, `c` its length.
    Typed(Elem),
}

/// Stands where a value has none.
fn none() -> Value {
    Value::from_u32(0)
}

/// A value on the stack.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sv {
    pub ty: Ty,
    pub a: Value,
    pub b: Value,
    pub c: Value,
    /// The constant, or what the value was when compiling, if `seen`.
    pub k: u64,
    pub seen: bool,
    /// It was read from a cell: likely the same each time.
    pub cell: bool,
    /// Its slot in memory holds it.
    pub clean: bool,
}

impl Sv {
    pub(super) fn of(ty: Ty, a: Value) -> Sv {
        Sv {
            ty,
            a,
            b: none(),
            c: none(),
            k: 0,
            seen: false,
            cell: false,
            clean: false,
        }
    }

    pub(super) fn int(a: Value) -> Sv {
        Sv::of(Ty::Int, a)
    }

    pub(super) fn num(a: Value) -> Sv {
        Sv::of(Ty::Num, a)
    }

    pub(super) fn bool(a: Value) -> Sv {
        Sv::of(Ty::Bool, a)
    }

    pub(super) fn word(a: Value) -> Sv {
        Sv::of(Ty::Word, a)
    }

    pub(super) fn constant(s: Slot) -> Sv {
        Sv {
            k: s.0,
            seen: true,
            ..Sv::of(Ty::Const, none())
        }
    }

    pub(super) fn sampled(mut self, s: Option<Slot>) -> Sv {
        if let Some(s) = s {
            self.k = s.0;
            self.seen = true;
        }
        self
    }

    /// What it is, or was when compiling.
    pub(super) fn sample(&self) -> Option<Slot> {
        self.seen.then_some(Slot(self.k))
    }

    pub(super) fn constant_bits(&self) -> Option<Slot> {
        (self.ty == Ty::Const).then_some(Slot(self.k))
    }

    /// The whole number an `i32` holds that this constant is; not -0.
    pub(super) fn const_int(&self) -> Option<i32> {
        whole(self.constant_bits()?)
    }
}

/// The `i32` a number is, if it is one; -0 is not.
pub(super) fn whole(s: Slot) -> Option<i32> {
    if !s.is_num() {
        return None;
    }
    let i = s.f() as i32;
    ((i as f64).to_bits() == s.0).then_some(i)
}

/// A function's frame in the unit: the unit's own, or a call compiled in place.
#[derive(Clone)]
pub(super) struct Fr {
    pub f: usize,
    /// Where its locals start in `State::s`.
    pub base: usize,
    /// Where it goes on after the call it is in.
    pub ret: u32,
    pub argc: u32,
    /// Its upvalues, or those it had when compiling when they are not `fixed`.
    pub up: Arc<[u32]>,
    pub fixed: bool,
    /// Its exception handlers, which only the interpreter runs.
    pub handlers: Vec<Handler>,
}

/// What is known at a point: the stack from the unit's callee on, exactly as the interpreter's would be, and what cells
/// hold.
#[derive(Clone)]
pub(super) struct State {
    pub s: Vec<Sv>,
    pub path: Vec<Fr>,
    pub cells: Vec<(u64, Sv)>,
}

struct Version {
    block: Block,
    st: State,
}

#[derive(Default)]
struct Versions {
    made: usize,
    list: Vec<Version>,
}

/// A way out of the unit.
struct Leave {
    block: Block,
    st: State,
    pc: u32,
    site: Option<(usize, u32)>,
    argc: u32,
}

pub(super) struct Fun {
    pub proto: Arc<FuncProto>,
    pub info: Arc<Info>,
    pub key: usize,
}

/// A point in the unit: the calls it is in, as (instruction, function, upvalues) each, and the instruction. In order, a
/// call's own points come before what follows it.
type Point = Vec<u64>;

/// How compiling an instruction went on.
pub(super) enum Flow {
    Next,
    /// The path goes on elsewhere, or ends.
    Stop,
    /// It goes on at the start of a function just entered.
    Enter,
}

/// How far a unit may grow.
#[derive(Clone, Copy)]
pub(super) struct Size {
    pub ops: usize,
    pub versions: usize,
    pub inline: usize,
}

pub(super) struct Comp<'a> {
    pub vm: &'a mut Vm,
    pub b: FunctionBuilder<'a>,
    pub lay: &'static Layout,
    pub fns: Vec<Fun>,
    pub st: State,
    /// The state before the instruction being compiled, which its exits restore.
    mark: State,
    pub pc: u32,
    exit: Option<Block>,
    free_exit: Option<Block>,
    leaves: Vec<Leave>,
    pending: BTreeMap<Point, Vec<(Block, State)>>,
    versions: FxHashMap<Point, Versions>,
    pub v_vm: Value,
    pub v_base: Value,
    pub v_depth: Value,
    sigs: FxHashMap<(Vec<Type>, Option<Type>), SigRef>,
    conv: CallConv,
    /// The unit's cell.
    ci: usize,
    pub size: Size,
    pub ops: usize,
    pub need: usize,
    /// The instructions a unit entered at a loop of a large function keeps to.
    region: Option<(u32, u32)>,
    pub failed: bool,
}

/// A function longer than this is compiled a loop at a time.
const LARGE: usize = 500;

/// Compiles the unit of `cell`, whose frame's locals are at `base`, up to what `work` does: the function, what it is
/// declared as, and how many slots it writes.
pub(super) unsafe fn compile(
    vm: &mut Vm,
    cell: &Cell,
    ci: usize,
    base: *const Slot,
) -> Option<(Context, FuncId, u32)> {
    let sizes = [
        Size {
            ops: 12_000,
            versions: 3,
            inline: 110,
        },
        Size {
            ops: 24_000,
            versions: 1,
            inline: 24,
        },
    ];
    sizes
        .into_iter()
        .find_map(|size| unsafe { attempt(vm, ci, cell, base, size) })
}

unsafe fn attempt(
    vm: &mut Vm,
    ci: usize,
    cell: &Cell,
    base: *const Slot,
    size: Size,
) -> Option<(Context, FuncId, u32)> {
    let lay = layout()?;
    vm.jit.module()?;
    let mut taken = vm.jit.module.take()?;
    let module = taken.0.as_mut()?;
    let conv = module.target_config().default_call_conv;
    let mut ctx = module.make_context();
    let mut fctx = FunctionBuilderContext::new();
    ctx.func.signature = unit_signature(conv);
    let mut exits = Vec::new();
    let config = module.target_config();
    let need = {
        let b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let empty = State {
            s: Vec::new(),
            path: Vec::new(),
            cells: Vec::new(),
        };
        let mut c = Comp {
            vm,
            b,
            lay,
            fns: Vec::new(),
            st: empty.clone(),
            mark: empty,
            pc: cell.pc,
            exit: None,
            free_exit: None,
            leaves: Vec::new(),
            pending: BTreeMap::new(),
            versions: FxHashMap::default(),
            v_vm: none(),
            v_base: none(),
            v_depth: none(),
            sigs: FxHashMap::default(),
            conv,
            ci,
            size,
            ops: 0,
            need: 0,
            region: None,
            failed: false,
        };
        unsafe { c.start(cell, base) };
        c.run();
        let ok = !c.failed;
        if ok {
            c.finish(ci, &mut exits);
        }
        let need = c.need;
        if ok {
            c.b.seal_all_blocks();
            c.b.finalize(config);
        }
        ok.then_some(need)
    };
    let made = need.and_then(|need| {
        let id = module
            .declare_anonymous_function(&ctx.func.signature)
            .ok()?;
        vm.jit.exits.append(&mut exits);
        Some((ctx, id, need as u32))
    });
    vm.jit.module = Some(taken);
    made
}

fn unit_signature(conv: CallConv) -> Signature {
    let mut sig = Signature::new(conv);
    sig.params.extend([AbiParam::new(I64); 4]);
    sig.returns.push(AbiParam::new(I64));
    sig
}

pub(super) fn flags() -> MemFlagsData {
    MemFlagsData::trusted()
}

const VM_BUDGET: i32 = offset_of!(Vm, budget) as i32;

impl Comp<'_> {
    /// The function's index in `fns`.
    pub(super) fn fun(&mut self, proto: &Arc<FuncProto>) -> usize {
        let key = Arc::as_ptr(proto) as usize;
        if let Some(i) = self.fns.iter().position(|f| f.key == key) {
            return i;
        }
        let info = match self.vm.jit.infos.get(&key) {
            Some(i) => i.clone(),
            None => {
                let i = Arc::new(analysis::analyze(self.vm, proto));
                self.vm.jit.infos.insert(key, i.clone());
                self.vm.jit.kept.push(proto.clone());
                i
            }
        };
        self.fns.push(Fun {
            proto: proto.clone(),
            info,
            key,
        });
        self.fns.len() - 1
    }

    pub(super) fn frame(&self) -> &Fr {
        self.st.path.last().expect("the unit's own frame")
    }

    pub(super) fn cur(&self) -> &Fun {
        &self.fns[self.frame().f]
    }

    /// The flat index of the current frame's local `i`.
    pub(super) fn local(&self, i: u32) -> usize {
        self.frame().base + i as usize
    }

    /// Whether the instruction is to assume nothing: what it assumed kept failing.
    pub(super) fn plain(&self) -> bool {
        let at = (self.cur().key, self.pc);
        matches!(
            self.vm.jit.plain.get(&at),
            Some(Doubt::Watched | Doubt::Settled)
        )
    }

    /// Takes the word in slot `at`, the instruction's object or callee, to be what the instruction met before, where
    /// nothing better is known.
    pub(super) fn recall(&mut self, at: usize) {
        let here = (self.cur().key, self.pc);
        let sv = self.st.s[at];
        let again = match self.vm.jit.plain.get(&here) {
            None => false,
            Some(Doubt::Again) => true,
            Some(_) => return,
        };
        if sv.ty != Ty::Word || sv.seen && !again {
            return;
        }
        if let Some(&s) = self.vm.jit.seen.get(&here) {
            for v in &mut self.st.s {
                if v.ty == Ty::Word && v.a == sv.a {
                    *v = v.sampled(Some(s));
                }
            }
        }
    }

    /// Where the general instruction counts what it meets in `sv`: null when that is of no more use.
    pub(super) fn site(&mut self, sv: &Sv) -> Value {
        let here = (self.cur().key, self.pc);
        let want = match self.vm.jit.plain.get(&here) {
            None => !sv.seen,
            Some(d) => *d == Doubt::Watched,
        };
        let p = if want && !self.vm.jit.seen.contains_key(&here) {
            self.vm.jit.site(self.ci, here)
        } else {
            std::ptr::null_mut()
        };
        self.word_const(p as u64)
    }

    /// The entry: its checks, and what is known of the frame.
    unsafe fn start(&mut self, cell: &Cell, base: *const Slot) {
        let entry = self.b.create_block();
        self.b.append_block_params_for_function_params(entry);
        self.b.switch_to_block(entry);
        let p = self.b.block_params(entry).to_vec();
        (self.v_vm, self.v_base, self.v_depth) = (p[0], p[1], p[2]);
        let func = cell.func.clone();
        let f = self.fun(&func);
        let locals = func.nlocals as usize;

        // Room on the value stack and the native one, and in the call depth.
        let need = self
            .b
            .ins()
            .load(I64, flags(), p[3], offset_of!(Cell, need) as i32);
        let need = self.b.ins().ishl_imm_u(need, 3);
        let top = self.b.ins().iadd(p[1], need);
        let end = self.load_vm(I64, offset_of!(Vm, jit) + offset_of!(Jit, stack_end));
        let low = self.load_vm(I64, offset_of!(Vm, jit) + offset_of!(Jit, native_end));
        let sp = self.b.ins().get_stack_pointer(I64);
        let c1 = self.b.ins().icmp(IntCC::UnsignedGreaterThan, top, end);
        let c2 = self.b.ins().icmp(IntCC::UnsignedLessThan, sp, low);
        let c3 = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, p[2], 10);
        let c = self.b.ins().bor(c1, c2);
        let c = self.b.ins().bor(c, c3);
        let (no, yes) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(no);
        self.b.ins().brif(c, no, &[], yes, &[]);
        self.b.switch_to_block(no);
        let r = self.b.ins().iconst(I64, RETRY as i64);
        self.b.ins().return_(&[r]);
        self.b.switch_to_block(yes);

        let called = cell.pc == 0;
        let known = if called {
            2 + func.nparams.min(func.nlocals) as usize
        } else {
            2 + locals + cell.depth as usize
        };
        for i in 0..2 + locals + cell.depth as usize {
            if i >= known {
                self.st.s.push(Sv::constant(Slot::UNDEF));
                continue;
            }
            let a = self.b.ins().load(I64, flags(), p[1], (i as i32 - 2) * 8);
            // The caller's frame or arguments, which are all there.
            let now = unsafe { *base.offset(i as isize - 2) };
            let mut sv = Sv::word(a).sampled(Some(now));
            sv.clean = true;
            self.st.s.push(sv);
        }
        let up = match &cell.upvals {
            Some(u) => u.clone(),
            None => match self.st.s[0].sample().and_then(|s| s.obj()) {
                Some(id) => match &self.vm.heap[id as usize].kind {
                    Kind::Closure(c) => c.upvals.clone(),
                    _ => self.vm.no_upvals.clone(),
                },
                None => self.vm.no_upvals.clone(),
            },
        };
        self.st.path.push(Fr {
            f,
            base: 2,
            ret: 0,
            argc: 0,
            up,
            fixed: cell.upvals.is_some(),
            handlers: cell.handlers.clone(),
        });
        if func.code.len() > LARGE
            && let Some(h) = self.fns[f].info.head(cell.pc)
        {
            self.region = Some((h.pc, h.end));
        }
        self.go(cell.pc);
    }

    /// Compiles what is pending until nothing is.
    fn run(&mut self) {
        while let Some((at, edges)) = self.pending.pop_first() {
            if self.failed {
                return;
            }
            if self.place(at, edges) {
                self.block();
            }
        }
    }

    /// Compiles from the current state on, to the end of the path.
    fn block(&mut self) {
        loop {
            self.ops += 1;
            if self.ops > self.size.ops {
                self.failed = true;
                return;
            }
            self.exit = None;
            self.free_exit = None;
            self.mark.s.clone_from(&self.st.s);
            self.mark.path.clone_from(&self.st.path);
            self.need = self.need.max(self.st.s.len() + 16);
            let op = self.cur().proto.code[self.pc as usize];
            match self.op(op) {
                Flow::Stop => return,
                Flow::Enter => self.pc = 0,
                Flow::Next => {
                    let next = self.pc + 1;
                    let at = self.point(next);
                    if self.cur().info.head(next).is_some()
                        || self.outside(next)
                        || self.pending.contains_key(&at)
                        || self.versions.contains_key(&at)
                    {
                        self.go(next);
                        return;
                    }
                    self.pc = next;
                }
            }
            if self.failed {
                return;
            }
        }
    }

    fn point(&self, pc: u32) -> Point {
        let mut at = Vec::with_capacity(self.st.path.len() * 3);
        let last = self.st.path.len() - 1;
        for (i, f) in self.st.path.iter().enumerate() {
            if i > 0 {
                at.push(f.f as u64);
                at.push(if f.fixed { f.up.as_ptr() as u64 } else { 0 });
            }
            at.extend(f.handlers.iter().map(|h| (h.pc as u64) << 32 | h.sp as u64));
            at.push(if i == last { pc } else { f.ret - 1 } as u64);
        }
        at
    }

    fn outside(&self, pc: u32) -> bool {
        self.st.path.len() == 1 && self.region.is_some_and(|(a, b)| pc < a || pc > b)
    }

    /// Goes on at `pc` from here, which ends the path.
    pub(super) fn go(&mut self, pc: u32) {
        let e = self.b.create_block();
        self.b.ins().jump(e, &[]);
        let st = self.st.clone();
        self.edge(e, st, pc);
    }

    /// Branches on `c` to either instruction.
    pub(super) fn branch(&mut self, c: Value, then: u32, other: u32) {
        let (x, y) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(c, x, &[], y, &[]);
        let st = self.st.clone();
        self.edge(x, st.clone(), then);
        self.edge(y, st, other);
    }

    /// The empty block `e` goes on at `pc` with `st`.
    pub(super) fn edge(&mut self, e: Block, mut st: State, pc: u32) {
        let (base, info) = {
            let f = st.path.last().expect("a frame");
            (f.base, self.fns[f.f].info.clone())
        };
        let n = self.fns[st.path.last().expect("a frame").f].proto.nlocals as usize;
        for i in 0..n {
            if !info.is_live(pc as usize, i) {
                st.s[base + i] = Sv::of(Ty::Dead, none());
            }
        }
        std::mem::swap(&mut self.st, &mut st);
        let (at, outside) = (self.point(pc), self.outside(pc));
        std::mem::swap(&mut self.st, &mut st);
        if outside {
            self.leaves.push(Leave {
                block: e,
                st,
                pc,
                site: None,
                argc: 0,
            });
            return;
        }
        self.pending.entry(at).or_default().push((e, st));
    }

    /// Gives the edges to `at` a version of it each. Whether there is a new one, which is then current.
    fn place(&mut self, at: Point, edges: Vec<(Block, State)>) -> bool {
        let pc = *at.last().expect("an instruction") as u32;
        let info = self.fns[edges[0].1.path.last().expect("a frame").f]
            .info
            .clone();
        let head = info.head(pc);
        let mut vs = self.versions.remove(&at).unwrap_or_default();
        let mut rest = Vec::new();
        for (e, st) in edges {
            match vs.list.iter().position(|v| same(&st, &v.st)) {
                Some(i) => self.enter(e, &st, &vs.list[i]),
                None => rest.push((e, st)),
            }
        }
        let max = if head.is_some() {
            self.size.versions
        } else {
            self.size.versions.min(2)
        };
        if vs.made >= max {
            rest.retain(
                |(e, st)| match vs.list.iter().position(|v| fits(st, &v.st)) {
                    Some(i) => {
                        self.enter(*e, st, &vs.list[i]);
                        false
                    }
                    None => true,
                },
            );
        }
        if rest.is_empty() {
            self.versions.insert(at, vs);
            return false;
        }
        vs.made += 1;
        self.pc = pc;
        if head.is_none() && rest.len() == 1 && vs.made < max {
            let (e, st) = rest.pop().expect("one");
            self.b.switch_to_block(e);
            self.st = st;
            self.versions.insert(at, vs);
            return true;
        }
        let mut join = rest[0].1.clone();
        for (_, st) in &rest[1..] {
            meet(&mut join, st);
        }
        if vs.made > max {
            // What every version had in common, and so on up: this ends.
            for v in &vs.list {
                meet(&mut join, &v.st);
            }
            if vs.made > max + 4 {
                blur(&mut join);
            }
        }
        if let Some(h) = head {
            if rest.len() > 1 || vs.made > max {
                let v = self.version(&join);
                for (e, st) in &rest {
                    self.enter(*e, st, &v);
                }
                self.b.switch_to_block(v.block);
                self.st = v.st;
            } else {
                self.b.switch_to_block(rest[0].0);
                self.st = join;
            }
            self.settle(h, pc, vs.made > max + 4);
            let v = self.version(&self.st.clone());
            let args = self.args(&self.st.clone(), &v.st);
            self.b.ins().jump(v.block, &args);
            self.b.switch_to_block(v.block);
            self.st = v.st.clone();
            vs.list.push(v);
        } else {
            let v = self.version(&join);
            for (e, st) in &rest {
                self.enter(*e, st, &v);
            }
            self.b.switch_to_block(v.block);
            self.st = v.st.clone();
            vs.list.push(v);
        }
        self.versions.insert(at, vs);
        true
    }

    /// Before a loop: checks once what the loop would check each turn, and gives what the loop writes the form it
    /// likely keeps.
    fn settle(&mut self, head: &analysis::Head, pc: u32, blurred: bool) {
        self.exit = None;
        self.free_exit = None;
        self.mark = self.st.clone();
        self.st.cells.clear();
        let base = self.frame().base;
        let guess = !blurred && !self.plain();
        let counter = |c: &Self, i: usize| c.cur().info.counter.has(i);
        for i in 0..self.cur().proto.nlocals as usize {
            let at = base + i;
            let sv = self.st.s[at];
            if sv.ty == Ty::Dead || !self.cur().info.is_live(pc as usize, i) {
                continue;
            }
            let written = head.written.has(i);
            if guess && sv.ty == Ty::Word && (written || head.read.has(i)) {
                let s = sv.sample();
                if s.is_some_and(|s| s.is_num()) {
                    if written && counter(self, i) && s.and_then(whole).is_some() {
                        let n = self.number(at);
                        if let Some(n) = n
                            && let Some(v) = self.exact_int(n)
                        {
                            self.st.s[at] = Sv::int(v).sampled(s);
                        }
                    } else {
                        self.number(at);
                    }
                } else if !written
                    && let Some(id) = s.and_then(|s| s.obj())
                    && id as usize >= self.vm.heap.base_len()
                {
                    match &self.vm.heap[id as usize].kind {
                        Kind::Bytes(b) if direct(b.elem) => {
                            self.typed(at);
                        }
                        Kind::Array(_) | Kind::Ordinary => {
                            self.object(at);
                        }
                        _ => {}
                    }
                }
            }
            if !written {
                continue;
            }
            let sv = self.st.s[at];
            let next = match sv.ty {
                Ty::Const if Slot(sv.k).is_num() => {
                    if counter(self, i) && whole(Slot(sv.k)).is_some() && !blurred {
                        let v = self.as_int(sv).expect("a whole number");
                        Sv::int(v)
                    } else {
                        let v = self.as_num(sv);
                        Sv::num(v)
                    }
                }
                Ty::Const if Slot(sv.k) == Slot::TRUE || Slot(sv.k) == Slot::FALSE => {
                    let v = self.b.ins().iconst(I8, (Slot(sv.k) == Slot::TRUE) as i64);
                    Sv::bool(v)
                }
                Ty::Int if !counter(self, i) => {
                    let v = self.as_num(sv);
                    Sv::num(v)
                }
                Ty::Int | Ty::Num | Ty::Bool => sv,
                _ => Sv::word(self.boxed(sv)),
            };
            self.st.s[at] = Sv {
                clean: false,
                ..next.sampled(sv.sample())
            };
        }
    }

    /// A block for `st`, whose values come as its parameters.
    fn version(&mut self, st: &State) -> Version {
        let block = self.b.create_block();
        let mut st = st.clone();
        for sv in st.s.iter_mut().chain(st.cells.iter_mut().map(|c| &mut c.1)) {
            let b = &mut self.b;
            let mut p = |t| b.append_block_param(block, t);
            match sv.ty {
                Ty::Dead | Ty::Const => {}
                Ty::Int => sv.a = p(I32),
                Ty::Num => sv.a = p(F64),
                Ty::Bool => sv.a = p(I8),
                Ty::Word => sv.a = p(I64),
                Ty::Obj(_) => (sv.a, sv.b) = (p(I64), p(I64)),
                Ty::Typed(_) => (sv.a, sv.b, sv.c) = (p(I64), p(I64), p(I64)),
            }
        }
        Version { block, st }
    }

    fn enter(&mut self, e: Block, st: &State, v: &Version) {
        self.b.switch_to_block(e);
        let args = self.args(st, &v.st);
        self.b.ins().jump(v.block, &args);
    }

    /// The parameters of a version `to` for `st`, which `fits` it.
    fn args(&mut self, st: &State, to: &State) -> Vec<BlockArg> {
        let mut out = Vec::new();
        let cells = to.cells.iter().map(|(k, v)| {
            let from = st.cells.iter().find(|c| c.0 == *k).expect("a cell it fits");
            (from.1, *v)
        });
        let all: Vec<(Sv, Sv)> =
            st.s.iter()
                .copied()
                .zip(to.s.iter().copied())
                .chain(cells)
                .collect();
        for (sv, to) in all {
            match to.ty {
                Ty::Dead | Ty::Const => {}
                Ty::Int => {
                    let v = self.as_int(sv).expect("a whole number");
                    out.push(BlockArg::Value(v));
                }
                Ty::Num => out.push(BlockArg::Value(self.as_num(sv))),
                Ty::Bool => {
                    let v = match sv.constant_bits() {
                        Some(k) => self.b.ins().iconst(I8, (k == Slot::TRUE) as i64),
                        None => sv.a,
                    };
                    out.push(BlockArg::Value(v));
                }
                Ty::Word => out.push(BlockArg::Value(self.boxed(sv))),
                Ty::Obj(_) => out.extend([sv.a, sv.b].map(BlockArg::Value)),
                Ty::Typed(_) => out.extend([sv.a, sv.b, sv.c].map(BlockArg::Value)),
            }
        }
        out
    }

    // Exits.

    fn leave_to(&mut self, st: State, pc: u32, site: Option<(usize, u32)>, argc: u32) -> Block {
        let block = self.b.create_block();
        self.b.set_cold_block(block);
        self.leaves.push(Leave {
            block,
            st,
            pc,
            site,
            argc,
        });
        block
    }

    /// Where to go when what the instruction assumes does not hold.
    pub(super) fn exit(&mut self) -> Block {
        if self.plain() {
            return self.exit_free();
        }
        if let Some(b) = self.exit {
            return b;
        }
        let site = Some((self.cur().key, self.pc));
        let b = self.leave_to(self.mark.clone(), self.pc, site, 0);
        self.exit = Some(b);
        b
    }

    /// Where to go when the interpreter is to run the instruction, whatever was assumed.
    pub(super) fn exit_free(&mut self) -> Block {
        if let Some(b) = self.free_exit {
            return b;
        }
        let b = self.leave_to(self.mark.clone(), self.pc, None, 0);
        self.free_exit = Some(b);
        b
    }

    /// Where a callee that left leaves its caller, which goes on after the call: `st` is the stack below the callee.
    pub(super) fn exit_below(&mut self, len: usize, argc: u32) -> Block {
        let mut st = self.st.clone();
        st.s.truncate(len);
        self.leave_to(st, self.pc + 1, None, argc)
    }

    /// The interpreter runs the instruction from here: the path ends.
    pub(super) fn leave(&mut self) -> Flow {
        let e = self.exit_free();
        self.b.ins().jump(e, &[]);
        Flow::Stop
    }

    /// Goes on only if `ok`.
    pub(super) fn guard(&mut self, ok: Value) {
        let e = self.exit();
        self.guard_to(ok, e);
    }

    pub(super) fn guard_to(&mut self, ok: Value, exit: Block) {
        let next = self.b.create_block();
        self.b.ins().brif(ok, next, &[], exit, &[]);
        self.b.switch_to_block(next);
    }

    /// Goes on only if not `bad`.
    pub(super) fn guard_not(&mut self, bad: Value) {
        let e = self.exit();
        let next = self.b.create_block();
        self.b.ins().brif(bad, e, &[], next, &[]);
        self.b.switch_to_block(next);
    }

    /// Writes the exits.
    fn finish(&mut self, ci: usize, exits: &mut Vec<Exit>) {
        let first = self.vm.jit.exits.len();
        for l in std::mem::take(&mut self.leaves) {
            self.b.switch_to_block(l.block);
            let mut slots = Vec::new();
            for (i, sv) in l.st.s.iter().enumerate() {
                if sv.clean {
                    continue;
                }
                let back = match sv.ty {
                    Ty::Dead => Some(Back::Is(Slot::UNDEF.0)),
                    Ty::Const => Some(Back::Is(sv.k)),
                    Ty::Int => Some(Back::Int),
                    Ty::Num => Some(Back::Num),
                    Ty::Bool => Some(Back::Bool),
                    Ty::Word | Ty::Obj(_) | Ty::Typed(_) => None,
                };
                if !matches!(back, Some(Back::Is(_))) {
                    self.b
                        .ins()
                        .store(flags(), sv.a, self.v_base, (i as i32 - 2) * 8);
                }
                if let Some(b) = back {
                    slots.push((i as u32, b));
                }
            }
            let n = l.st.path.len();
            let frames =
                l.st.path
                    .iter()
                    .enumerate()
                    .map(|(i, f)| FrameAt {
                        at: f.base as u32 - 2,
                        pc: if i + 1 == n { l.pc } else { f.ret },
                        argc: f.argc,
                        handlers: f.handlers.clone(),
                    })
                    .collect();
            let id = self.b.ins().iconst(I32, (first + exits.len()) as i64);
            let again = l
                .site
                .is_some_and(|s| self.vm.jit.plain.get(&s) == Some(&Doubt::Again));
            exits.push(Exit {
                cell: ci,
                frames,
                slots,
                len: l.st.s.len() as u32,
                site: l.site,
                again,
                argc: l.argc,
                count: 0,
            });
            let (vm, base) = (self.v_vm, self.v_base);
            self.call(
                helpers::record as *const () as usize,
                &[I64, I32, I64],
                None,
                &[vm, id, base],
            );
            let r = self.b.ins().iconst(I64, LEFT as i64);
            self.b.ins().return_(&[r]);
        }
    }

    // Calls.

    fn sig(&mut self, params: &[Type], ret: Option<Type>) -> SigRef {
        if let Some(&s) = self.sigs.get(&(params.to_vec(), ret)) {
            return s;
        }
        let mut sig = Signature::new(self.conv);
        sig.params.extend(params.iter().map(|&t| AbiParam::new(t)));
        sig.returns.extend(ret.map(AbiParam::new));
        let s = self.b.import_signature(sig);
        self.sigs.insert((params.to_vec(), ret), s);
        s
    }

    /// Calls the helper at `f`.
    pub(super) fn call(
        &mut self,
        f: usize,
        params: &[Type],
        ret: Option<Type>,
        args: &[Value],
    ) -> Value {
        let sig = self.sig(params, ret);
        let f = self.b.ins().iconst(I64, f as i64);
        let i = self.b.ins().call_indirect(sig, f, args);
        self.b.inst_results(i).first().copied().unwrap_or(none())
    }

    /// Calls a helper that answers a word, or `RETRY` for the interpreter to run the instruction.
    pub(super) fn ask(&mut self, f: usize, params: &[Type], args: &[Value]) -> Value {
        let r = self.call(f, params, Some(I64), args);
        let ok = self.b.ins().icmp_imm_s(IntCC::NotEqual, r, RETRY as i64);
        let e = self.exit_free();
        self.guard_to(ok, e);
        r
    }

    // Values.

    pub(super) fn load_vm(&mut self, t: Type, at: usize) -> Value {
        self.b.ins().load(t, flags(), self.v_vm, at as i32)
    }

    pub(super) fn word_const(&mut self, bits: u64) -> Value {
        self.b.ins().iconst(I64, bits as i64)
    }

    /// The slot's word.
    pub(super) fn boxed(&mut self, sv: Sv) -> Value {
        match sv.ty {
            Ty::Dead => self.word_const(Slot::UNDEF.0),
            Ty::Const => self.word_const(sv.k),
            Ty::Int => {
                let f = self.b.ins().fcvt_from_sint(F64, sv.a);
                self.b.ins().bitcast(I64, MemFlagsData::new(), f)
            }
            Ty::Num => {
                let bits = self.b.ins().bitcast(I64, MemFlagsData::new(), sv.a);
                let nan = self.b.ins().fcmp(FloatCC::Unordered, sv.a, sv.a);
                let q = self.word_const(Slot::num(f64::NAN).0);
                self.b.ins().select(nan, q, bits)
            }
            Ty::Bool => {
                let x = self.b.ins().uextend(I64, sv.a);
                self.b.ins().bor_imm_u(x, Slot::FALSE.0 as i64)
            }
            Ty::Word | Ty::Obj(_) | Ty::Typed(_) => sv.a,
        }
    }

    /// A number as an `f64`.
    pub(super) fn as_num(&mut self, sv: Sv) -> Value {
        match sv.ty {
            Ty::Int => self.b.ins().fcvt_from_sint(F64, sv.a),
            Ty::Num => sv.a,
            _ => {
                debug_assert!(sv.ty == Ty::Const && Slot(sv.k).is_num());
                self.b.ins().f64const(Slot(sv.k).f())
            }
        }
    }

    /// A number known to be whole as an `i32`.
    pub(super) fn as_int(&mut self, sv: Sv) -> Option<Value> {
        match sv.ty {
            Ty::Int => Some(sv.a),
            Ty::Const => {
                let i = whole(Slot(sv.k))?;
                Some(self.b.ins().iconst(I32, i as i64))
            }
            _ => None,
        }
    }

    /// A number as the `i32` it is guessed to be, checked; -0 passes as 0 where `index`.
    fn to_int(&mut self, sv: Sv, index: bool) -> Option<Value> {
        if let Some(v) = self.as_int(sv) {
            return Some(v);
        }
        if sv.ty != Ty::Num {
            if index && sv.ty == Ty::Const && Slot(sv.k).f() == 0.0 {
                return Some(self.b.ins().iconst(I32, 0));
            }
            return None;
        }
        let i = self.b.ins().fcvt_to_sint_sat(I32, sv.a);
        let back = self.b.ins().fcvt_from_sint(F64, i);
        let ok = if index {
            self.b.ins().fcmp(FloatCC::Equal, back, sv.a)
        } else {
            let x = self.b.ins().bitcast(I64, MemFlagsData::new(), back);
            let y = self.b.ins().bitcast(I64, MemFlagsData::new(), sv.a);
            self.b.ins().icmp(IntCC::Equal, x, y)
        };
        self.guard(ok);
        Some(i)
    }

    pub(super) fn exact_int(&mut self, sv: Sv) -> Option<Value> {
        self.to_int(sv, false)
    }

    pub(super) fn index(&mut self, sv: Sv) -> Option<Value> {
        self.to_int(sv, true)
    }

    /// Every copy of the word in slot `at` is now known to be `new`.
    pub(super) fn learn(&mut self, at: usize, new: Sv) {
        let old = self.st.s[at];
        let same = |v: &Sv| v.ty == Ty::Word && v.a == old.a;
        for v in self
            .st
            .s
            .iter_mut()
            .chain(self.st.cells.iter_mut().map(|c| &mut c.1))
        {
            if same(v) {
                let constant = new.ty == Ty::Const;
                *v = Sv {
                    k: if constant { new.k } else { v.k },
                    seen: constant || v.seen,
                    cell: v.cell,
                    clean: v.clean,
                    ..new
                };
            }
        }
    }

    /// The number in slot `at`; `None` if it is not one, or was not when compiling.
    pub(super) fn number(&mut self, at: usize) -> Option<Sv> {
        let sv = self.st.s[at];
        match sv.ty {
            Ty::Int | Ty::Num => Some(sv),
            Ty::Const => Slot(sv.k).is_num().then_some(sv),
            Ty::Word => {
                if sv.sample().is_some_and(|s| !s.is_num()) {
                    return None;
                }
                let ok = self.is_num(sv.a);
                self.guard(ok);
                let f = self.b.ins().bitcast(F64, MemFlagsData::new(), sv.a);
                self.learn(at, Sv::num(f));
                Some(self.st.s[at])
            }
            _ => None,
        }
    }

    pub(super) fn is_num(&mut self, w: Value) -> Value {
        // Everything else is at or above the first tag, 0xfff7.
        let end = self.word_const(0xfff7 << 48);
        self.b.ins().icmp(IntCC::UnsignedLessThan, w, end)
    }

    /// Takes the word in slot `at` to be what it was when compiling, if that is an object of the program's.
    pub(super) fn same_object(&mut self, at: usize) -> Option<Id> {
        let sv = self.st.s[at];
        let id = sv.sample()?.obj()?;
        if sv.ty == Ty::Const {
            return Some(id);
        }
        if sv.ty != Ty::Word || self.plain() {
            return None;
        }
        let ok = self.b.ins().icmp_imm_s(IntCC::Equal, sv.a, sv.k as i64);
        self.guard(ok);
        self.vm.jit.pinned.insert(id);
        self.learn(at, Sv::constant(Slot(sv.k)));
        Some(id)
    }

    /// The address of a past-the-runtime object whose word is `w`; leaves if it is no such object.
    pub(super) fn address(&mut self, w: Value) -> Value {
        let base = self.vm.heap.base_len() as u64;
        let first = Slot::pack(crate::value::Value::Obj(0)).0 + base;
        let i = self.b.ins().iadd_imm_s(w, (first as i64).wrapping_neg());
        let ok = self
            .b
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, i, (1i64 << 32) - base as i64);
        self.guard(ok);
        self.address_of(i)
    }

    /// The address of object `i`, counted from the first past the runtime's.
    fn address_of(&mut self, i: Value) -> Value {
        let at = offset_of!(Vm, heap) + offset_of!(crate::collector::Heap, chunks);
        let chunks = self.load_vm(I64, at + self.lay.vec_ptr as usize);
        let c = self.b.ins().ushr_imm_u(i, 10);
        let c = self.b.ins().imul_imm_s(c, 24);
        let c = self.b.ins().iadd(chunks, c);
        let objs = self.b.ins().load(I64, flags(), c, self.lay.vec_ptr);
        let i = self.b.ins().band_imm_u(i, 1023);
        let i = self.b.ins().ishl_imm_u(i, 6);
        self.b.ins().iadd(objs, i)
    }

    /// The object in slot `at`, of the kind it had when compiling: its address, its tag and which it was then. Not for
    /// the fresh runtime's objects.
    pub(super) fn object(&mut self, at: usize) -> Option<(Value, u8, Id)> {
        let sv = self.st.s[at];
        let id = sv.sample()?.obj()?;
        if (id as usize) < self.vm.heap.base_len() {
            return None;
        }
        let t = tag(&self.vm.heap[id as usize].kind);
        match sv.ty {
            Ty::Const => {
                let p = &self.vm.heap[id as usize] as *const Obj as u64;
                Some((self.word_const(p), t, id))
            }
            Ty::Obj(known) => (known == t).then_some((sv.b, t, id)),
            Ty::Typed(_) => {
                let p = self.address(sv.a);
                Some((p, t, id))
            }
            Ty::Word => {
                let p = self.address(sv.a);
                let k = self
                    .b
                    .ins()
                    .load(I8, flags(), p, offset_of!(Obj, kind) as i32);
                let ok = self.b.ins().icmp_imm_u(IntCC::Equal, k, t as i64);
                self.guard(ok);
                let mut o = Sv::of(Ty::Obj(t), sv.a);
                o.b = p;
                self.learn(at, o);
                Some((p, t, id))
            }
            _ => None,
        }
    }

    /// The typed array in slot `at`: its element type, first element's address and length.
    pub(super) fn typed(&mut self, at: usize) -> Option<(Elem, Value, Value)> {
        let sv = self.st.s[at];
        if let Ty::Typed(e) = sv.ty {
            return Some((e, sv.b, sv.c));
        }
        let id = sv.sample()?.obj()?;
        let known = 1 << 62 | id as u64;
        if sv.ty == Ty::Const
            && let Some((_, c)) = self.st.cells.iter().find(|c| c.0 == known)
            && let Ty::Typed(e) = c.ty
        {
            return Some((e, c.b, c.c));
        }
        let (p, _, id) = self.object(at)?;
        let Kind::Bytes(b) = &self.vm.heap[id as usize].kind else {
            return None;
        };
        if !direct(b.elem) {
            return None;
        }
        let (elem, now) = (b.elem, **b);
        let (store, start, len) = if sv.ty == Ty::Const {
            // A view's fields never change; what its buffer's bytes are kept in may.
            let store = &self.vm.heap[now.store as usize] as *const Obj as u64;
            if (now.store as usize) < self.vm.heap.base_len() {
                return None;
            }
            (
                self.word_const(store),
                self.word_const(now.start as u64),
                self.word_const(now.len as u64),
            )
        } else {
            use crate::builtins::bytes::Bytes;
            let b = self
                .b
                .ins()
                .load(I64, flags(), p, offset_of!(Obj, kind) as i32 + PAYLOAD);
            let e = self
                .b
                .ins()
                .load(I8, flags(), b, offset_of!(Bytes, elem) as i32);
            let ok = self.b.ins().icmp_imm_u(IntCC::Equal, e, elem as u8 as i64);
            self.guard(ok);
            let s = self
                .b
                .ins()
                .uload32(flags(), b, offset_of!(Bytes, store) as i32);
            let base = self.vm.heap.base_len() as i64;
            let ok = self
                .b
                .ins()
                .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, s, base);
            self.guard(ok);
            let s = self.b.ins().iadd_imm_s(s, -base);
            let store = self.address_of(s);
            let start = self
                .b
                .ins()
                .load(I64, flags(), b, offset_of!(Bytes, start) as i32);
            let len = self
                .b
                .ins()
                .load(I64, flags(), b, offset_of!(Bytes, len) as i32);
            (store, start, len)
        };
        let kind_offset = offset_of!(Obj, kind) as i32;
        // A host borrow may promote inline bytes to movable Vec storage.
        // Guard the representation before interpreting either layout.
        let sampled = &self.vm.heap[now.store as usize].kind;
        let stored_as = i64::from(tag(sampled));
        let inline = match sampled {
            Kind::Storage(_) => None,
            Kind::SmallStorage(data, len) => {
                let base = std::ptr::from_ref(sampled) as usize;
                Some((
                    kind_offset + (std::ptr::from_ref(data) as usize - base) as i32,
                    kind_offset + (std::ptr::from_ref(len) as usize - base) as i32,
                ))
            }
            _ => return None,
        };
        let actual = self.b.ins().load(I8, flags(), store, kind_offset);
        let ok = self.b.ins().icmp_imm_u(IntCC::Equal, actual, stored_as);
        self.guard(ok);
        let (bytes, have) = match inline {
            None => {
                let v = kind_offset + PAYLOAD;
                (
                    self.b.ins().load(I64, flags(), store, v + self.lay.vec_ptr),
                    self.b.ins().load(I64, flags(), store, v + self.lay.vec_len),
                )
            }
            Some((data, len)) => (
                self.b.ins().iadd_imm_s(store, i64::from(data)),
                self.b.ins().uload8(I64, flags(), store, len),
            ),
        };
        let size = elem.size().trailing_zeros() as i64;
        let end = self.b.ins().ishl_imm_u(len, size);
        let end = self.b.ins().iadd(start, end);
        let ok = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, end, have);
        self.guard(ok);
        let mut t = Sv::of(Ty::Typed(elem), sv.a);
        t.b = self.b.ins().iadd(bytes, start);
        t.c = len;
        if sv.ty == Ty::Const {
            t.a = self.word_const(sv.k);
            self.st.cells.push((known, t));
        } else {
            // The slot's word is an object's by now.
            for v in &mut self.st.s {
                if matches!(v.ty, Ty::Obj(_)) && v.a == sv.a {
                    *v = Sv {
                        k: v.k,
                        seen: v.seen,
                        cell: v.cell,
                        clean: v.clean,
                        ..t
                    };
                }
            }
        }
        Some((elem, t.b, t.c))
    }

    /// A backward jump's step: leaves when the run is to be checked on or stopped. Nothing of the instruction may be
    /// done before.
    pub(super) fn tick(&mut self) {
        let e = self.exit_free();
        let b = self.load_vm(I32, VM_BUDGET as usize);
        let b = self.b.ins().iadd_imm_s(b, -1);
        let ok = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, b, 0);
        self.guard_to(ok, e);
        let w = self.load_vm(I8, offset_of!(Vm, suspend_wanted));
        let (ask, on) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(ask);
        self.b.ins().brif(w, ask, &[], on, &[]);
        self.b.switch_to_block(ask);
        let r = self.load_vm(I8, offset_of!(Vm, jit) + offset_of!(Jit, resumable));
        self.b.ins().brif(r, e, &[], on, &[]);
        self.b.switch_to_block(on);
        self.b.ins().store(flags(), b, self.v_vm, VM_BUDGET);
    }

    /// The budget left for a call, which it takes one of; leaves when there is none.
    pub(super) fn spend_call(&mut self) -> Value {
        let b = self.load_vm(I32, VM_BUDGET as usize);
        let ok = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, b, 1);
        let e = self.exit_free();
        self.guard_to(ok, e);
        let less = self.b.ins().iadd_imm_s(b, -1);
        self.b.ins().store(flags(), less, self.v_vm, VM_BUDGET);
        b
    }

    pub(super) fn unspend(&mut self, b: Value) {
        self.b.ins().store(flags(), b, self.v_vm, VM_BUDGET);
    }

    pub(super) fn unit_sig(&mut self) -> SigRef {
        self.sig(&[I64; 4], Some(I64))
    }

    /// The tag of the object's `props` when compiling, and the check that it still has it.
    pub(super) fn props_guard(&mut self, p: Value, id: Id) -> u8 {
        let t = props_tag(&self.vm.heap[id as usize].props);
        let now = self
            .b
            .ins()
            .load(I8, flags(), p, offset_of!(Obj, props) as i32);
        let ok = self.b.ins().icmp_imm_u(IntCC::Equal, now, t as i64);
        self.guard(ok);
        t
    }
}

/// Whether the elements are read and written in place.
pub(super) fn direct(e: Elem) -> bool {
    matches!(
        e,
        Elem::U8
            | Elem::I8
            | Elem::U8C
            | Elem::U16
            | Elem::I16
            | Elem::U32
            | Elem::I32
            | Elem::F32
            | Elem::F64
    )
}

/// Whether `st` is exactly what `v` was compiled for.
fn same(st: &State, v: &State) -> bool {
    let eq =
        |a: &Sv, b: &Sv| a.ty == b.ty && (a.ty != Ty::Const || a.k == b.k) && (a.clean || !b.clean);
    st.s.iter().zip(&v.s).all(|(a, b)| eq(a, b))
        && v.cells
            .iter()
            .all(|(k, b)| st.cells.iter().any(|(j, a)| j == k && eq(a, b)))
}

/// Whether `st` can enter `v`, forgetting some of what it knows.
fn fits(st: &State, v: &State) -> bool {
    let ok = |a: &Sv, b: &Sv| {
        (a.clean || !b.clean)
            && match b.ty {
                Ty::Dead | Ty::Word => true,
                Ty::Const => a.ty == Ty::Const && a.k == b.k,
                Ty::Int => a.ty == Ty::Int || a.const_int().is_some(),
                Ty::Num => {
                    matches!(a.ty, Ty::Int | Ty::Num)
                        || a.constant_bits().is_some_and(|k| k.is_num())
                }
                Ty::Bool => {
                    a.ty == Ty::Bool
                        || a.constant_bits()
                            .is_some_and(|k| k == Slot::TRUE || k == Slot::FALSE)
                }
                Ty::Obj(_) | Ty::Typed(_) => a.ty == b.ty,
            }
    };
    st.s.iter().zip(&v.s).all(|(a, b)| ok(a, b))
        && v.cells
            .iter()
            .all(|(k, b)| st.cells.iter().any(|(j, a)| j == k && ok(a, b)))
}

/// What two values have in common. Only the form counts: the values come later.
fn common(a: &Sv, b: &Sv) -> Sv {
    let num =
        |v: &Sv| matches!(v.ty, Ty::Int | Ty::Num) || v.constant_bits().is_some_and(|k| k.is_num());
    let int = |v: &Sv| v.ty == Ty::Int || v.const_int().is_some();
    let boolean = |v: &Sv| {
        v.ty == Ty::Bool
            || v.constant_bits()
                .is_some_and(|k| k == Slot::TRUE || k == Slot::FALSE)
    };
    let ty = if a.ty == b.ty && (a.ty != Ty::Const || a.k == b.k) {
        a.ty
    } else if a.ty == Ty::Dead || b.ty == Ty::Dead {
        Ty::Dead
    } else if int(a) && int(b) {
        Ty::Int
    } else if num(a) && num(b) {
        Ty::Num
    } else if boolean(a) && boolean(b) {
        Ty::Bool
    } else {
        Ty::Word
    };
    let from = if a.seen { a } else { b };
    Sv {
        ty,
        k: from.k,
        seen: from.seen,
        cell: a.cell && b.cell && a.k == b.k,
        clean: a.clean && b.clean,
        ..*a
    }
}

fn meet(a: &mut State, b: &State) {
    for (x, y) in a.s.iter_mut().zip(&b.s) {
        *x = common(x, y);
    }
    a.cells.retain_mut(|(k, x)| {
        let Some((_, y)) = b.cells.iter().find(|c| c.0 == *k) else {
            return false;
        };
        *x = common(x, y);
        // A typed array's address is only of use whole.
        *k >> 62 == 0 || matches!(x.ty, Ty::Typed(_))
    });
}

/// Forgets everything but what is dead.
fn blur(st: &mut State) {
    for v in &mut st.s {
        if v.ty != Ty::Dead {
            v.ty = Ty::Word;
            v.clean = false;
        }
    }
    st.cells.clear();
}
