//! What the compiler needs to know about a function before it reads its instructions in order: which locals are live
//! where, which jump targets are loop heads and what each loop writes, and which locals count in whole numbers.

use crate::bytecode::{
    Arith, Capture, FuncProto, LOCAL_OP_ADD_I, LOCAL_OP_GET_ELEM, LOCAL_OP_MUL_I, LOCAL_OP_SUB_I,
    LOCAL_OP_SUB_IMM, Op,
};
use crate::vm::Vm;

/// A set of local slots.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Bits(Box<[u64]>);

impl Bits {
    fn new(n: usize) -> Bits {
        Bits(vec![0; n.div_ceil(64)].into_boxed_slice())
    }

    pub(super) fn has(&self, i: usize) -> bool {
        self.0.get(i >> 6).is_some_and(|w| w >> (i & 63) & 1 != 0)
    }

    fn add(&mut self, i: usize) {
        if let Some(w) = self.0.get_mut(i >> 6) {
            *w |= 1 << (i & 63);
        }
    }

    fn remove(&mut self, i: usize) {
        if let Some(w) = self.0.get_mut(i >> 6) {
            *w &= !(1 << (i & 63));
        }
    }

    /// Adds `o`'s members; whether any was new.
    fn union(&mut self, o: &Bits) -> bool {
        let mut new = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            new |= *b & !*a != 0;
            *a |= *b;
        }
        new
    }
}

/// A loop, by the instruction backward jumps go to.
pub(super) struct Head {
    pub pc: u32,
    /// The last instruction that jumps back to it.
    pub end: u32,
    /// The locals the loop writes, and those it reads.
    pub written: Bits,
    pub read: Bits,
}

pub(super) struct Info {
    /// The locals live before each instruction, where what an exception handler reads is always live; `None` when all
    /// are.
    live: Option<Box<[Bits]>>,
    /// The loop heads, ascending.
    pub heads: Vec<Head>,
    /// Locals every write of which gives a whole number, or a value a counter is likely started from.
    pub counter: Bits,
    /// Locals a `+=` may build a string in, whose reads must tell the string it escaped.
    pub builder: Bits,
}

impl Info {
    /// Whether nothing in the function needs its frame whole.
    pub(super) fn simple(&self) -> bool {
        self.live.is_some()
    }
    pub(super) fn is_live(&self, pc: usize, local: usize) -> bool {
        match &self.live {
            Some(l) => l.get(pc).is_none_or(|b| b.has(local)),
            None => true,
        }
    }

    pub(super) fn head(&self, pc: u32) -> Option<&Head> {
        self.heads
            .binary_search_by_key(&pc, |h| h.pc)
            .ok()
            .map(|i| &self.heads[i])
    }
}

/// Calls `r` with each local the instruction reads and `w` with each it writes.
fn locals(vm: &Vm, op: &Op, r: &mut dyn FnMut(u32), w: &mut dyn FnMut(u32)) {
    let pair = |ab: u32| (ab & 0xffff, ab >> 16);
    match *op {
        Op::GetLocal(i)
        | Op::GetLocalChk(i, _)
        | Op::GetCell(i)
        | Op::GetCellChk(i, _)
        | Op::SetCell(i)
        | Op::ArithLocalR(_, i)
        | Op::ArithLocalL(_, i)
        | Op::SuperCall(_, i) => r(i),
        Op::GetLocal2(a, b) | Op::ArithLocals(_, a, b) => {
            r(a);
            r(b);
        }
        Op::SetLocal(i) | Op::NewCell(i) => w(i),
        Op::GetPropLocal(p, _) => r(p & 0xffff),
        Op::GetElemLocalOff(_, a, b)
        | Op::PrepElemLocalOff(_, a, b)
        | Op::SetElemLocalOff(_, a, b) => {
            r(a);
            r(b);
        }
        Op::AddMulLocals(a, b, c)
        | Op::MulAddLocals(a, b, c)
        | Op::SubMulLocals(a, b, c)
        | Op::MulSubLocals(a, b, c) => {
            r(a as u32);
            r(b);
            r(c);
        }
        Op::Dot2Locals(ab, cd) => {
            for x in [ab, cd] {
                let (p, q) = pair(x);
                r(p);
                r(q);
            }
        }
        Op::AddLocal(i)
        | Op::AddLocalI(i, _)
        | Op::SubLocalI(i, _)
        | Op::IncLocal(i)
        | Op::DecLocal(i) => {
            r(i);
            w(i);
        }
        Op::ForLoopLt(ab, _) | Op::ForLoopLe(ab, _) => {
            let (i, lim) = pair(ab);
            r(i);
            r(lim);
            w(i);
        }
        Op::JumpIfFalseLtLocal(ab, _) | Op::JumpIfFalseLeLocal(ab, _) => {
            let (a, b) = pair(ab);
            r(a);
            r(b);
        }
        Op::GetIter(s, _) | Op::GetAsyncIter(s, _) => {
            w(s);
            w(s + 1);
        }
        Op::ForIn(s) => w(s),
        Op::IterNext(s, _)
        | Op::IterStep(s)
        | Op::IterRest(s)
        | Op::IterClose(s)
        | Op::IterCloseQuiet(s)
        | Op::AsyncClose(s, _)
        | Op::DelegateCall(s, _, _) => {
            r(s);
            r(s + 1);
        }
        Op::LocalStore(kind, x, y) => {
            r(x >> 16);
            if kind < LOCAL_OP_GET_ELEM {
                r(y);
            } else if kind == LOCAL_OP_GET_ELEM {
                r(y & 0xffff);
            }
            w(x & 0xff);
        }
        Op::Closure(p) => {
            if let Some(p) = vm.protos.get(p as usize) {
                for c in &p.meta.captures {
                    if let Capture::Cell(i) = c {
                        r(*i);
                    }
                }
            }
        }
        _ => {}
    }
}

/// The instruction's jump target, and whether control may also go on to the next instruction.
pub(super) fn flow(op: &Op) -> (Option<u32>, bool) {
    match *op {
        Op::Jump(t) => (Some(t), false),
        Op::JumpIfFalse(t)
        | Op::JumpIfTrue(t)
        | Op::JumpUnless(_, t)
        | Op::JumpUnlessI(_, _, t)
        | Op::JumpIfFalseLtLocal(_, t)
        | Op::JumpIfFalseLeLocal(_, t)
        | Op::JumpIfFalseKeep(t)
        | Op::JumpIfTrueKeep(t)
        | Op::JumpIfNotNullishKeep(t)
        | Op::JumpIfNotUndef(t)
        | Op::OptChain(t)
        | Op::OptCall(t)
        | Op::ForLoopLt(_, t)
        | Op::ForLoopLe(_, t)
        | Op::IterNext(_, t)
        | Op::DelegateCall(_, _, t)
        | Op::DelegateResult(t, _)
        | Op::AsyncClose(_, t)
        | Op::Yield(t)
        | Op::YieldDrop(t)
        | Op::YieldStar(t)
        | Op::PushCatch(t)
        | Op::PushFinally(t) => (Some(t), true),
        Op::Return
        | Op::Throw
        | Op::ThrowConst(_)
        | Op::ThrowRef(_)
        | Op::ThrowType(_)
        | Op::ThrowUnsupported(_)
        | Op::ThrowSyntax(_)
        | Op::ThrowRange(_)
        | Op::ThrowReference(_) => (None, false),
        _ => (None, true),
    }
}

pub(super) fn analyze(vm: &Vm, f: &FuncProto) -> Info {
    let code = &f.code;
    let n = f.nlocals as usize + 2;
    let whole = code.iter().any(|o| {
        matches!(
            o,
            Op::Arguments | Op::GeneratorStart | Op::Yield(_) | Op::YieldDrop(_) | Op::YieldStar(_)
        )
    });
    let handlers: Vec<usize> = code
        .iter()
        .filter_map(|o| match *o {
            Op::PushCatch(t) | Op::PushFinally(t) => Some(t as usize),
            _ => None,
        })
        .collect();
    let live = (!whole).then(|| {
        let mut live = vec![Bits::new(n); code.len() + 1];
        let mut caught = Bits::new(n);
        loop {
            let mut changed = false;
            for &t in &handlers {
                changed |= caught.union(&live[t]);
            }
            for pc in (0..code.len()).rev() {
                let op = &code[pc];
                let (target, next) = flow(op);
                let mut b = if next {
                    live[pc + 1].clone()
                } else {
                    Bits::new(n)
                };
                if let Some(t) = target {
                    b.union(&live[t as usize]);
                }
                locals(vm, op, &mut |_| {}, &mut |i| b.remove(i as usize));
                locals(vm, op, &mut |i| b.add(i as usize), &mut |_| {});
                b.union(&caught);
                changed |= live[pc].union(&b);
            }
            if !changed {
                break;
            }
        }
        live.into_boxed_slice()
    });

    let mut heads: Vec<Head> = Vec::new();
    for (pc, op) in code.iter().enumerate() {
        let (Some(t), _) = flow(op) else { continue };
        if t as usize > pc {
            continue;
        }
        let (mut written, mut read) = (Bits::new(n), Bits::new(n));
        for op in &code[t as usize..=pc] {
            locals(vm, op, &mut |i| read.add(i as usize), &mut |i| {
                written.add(i as usize)
            });
        }
        let head = Head {
            pc: t,
            end: pc as u32,
            written,
            read,
        };
        // Jumps come in order, so a later one to the same head reaches at least as far.
        match heads.binary_search_by_key(&t, |h| h.pc) {
            Ok(i) => heads[i] = head,
            Err(i) => heads.insert(i, head),
        }
    }

    // A counter steps by whole numbers somewhere, and nothing adds a fraction to it.
    let mut steps = Bits::new(n);
    let mut fraction = Bits::new(n);
    let mut builder = Bits::new(n);
    for (pc, op) in code.iter().enumerate() {
        match *op {
            Op::IncLocal(i) | Op::DecLocal(i) | Op::SubLocalI(i, _) => steps.add(i as usize),
            Op::AddLocalI(i, _) => {
                steps.add(i as usize);
                builder.add(i as usize);
            }
            Op::ForLoopLt(ab, _) | Op::ForLoopLe(ab, _) => steps.add((ab & 0xffff) as usize),
            Op::AddLocal(i) => {
                builder.add(i as usize);
                fraction.add(i as usize);
            }
            Op::LocalStore(kind, x, _) => {
                let dst = (x & 0xff) as usize;
                match kind {
                    LOCAL_OP_ADD_I | LOCAL_OP_SUB_I | LOCAL_OP_SUB_IMM | LOCAL_OP_MUL_I
                        if x >> 16 == dst as u32 =>
                    {
                        steps.add(dst)
                    }
                    LOCAL_OP_ADD_I | LOCAL_OP_SUB_I | LOCAL_OP_SUB_IMM | LOCAL_OP_MUL_I => {}
                    _ => fraction.add(dst),
                }
            }
            Op::SetLocal(i) if pc > 0 => match code[pc - 1] {
                Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::BitNot => {
                    steps.add(i as usize)
                }
                Op::Mul
                | Op::Div
                | Op::Pow
                | Op::DivI(_)
                | Op::Dot2Locals(..)
                | Op::AddMulLocals(..)
                | Op::MulAddLocals(..)
                | Op::SubMulLocals(..)
                | Op::MulSubLocals(..)
                | Op::ArithLocals(Arith::Mul | Arith::Div, ..)
                | Op::ArithLocalR(Arith::Mul | Arith::Div, _)
                | Op::ArithLocalL(Arith::Mul | Arith::Div, _)
                | Op::ArithI(Arith::Div, _) => fraction.add(i as usize),
                _ => {}
            },
            _ => {}
        }
    }
    let mut counter = steps;
    for (a, b) in counter.0.iter_mut().zip(&fraction.0) {
        *a &= !*b;
    }
    Info {
        live,
        heads,
        counter,
        builder,
    }
}
